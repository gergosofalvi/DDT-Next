//! Update check against the GitHub releases, and installing a new version.
//!
//! A download is only used when its SHA-256 matches `SHA256SUMS.txt` of the
//! same release. On macOS the new app must also carry a valid signature of
//! the same developer team as the running one.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const API: &str = "https://api.github.com/repos/gergosofalvi/DDT-Next/releases?per_page=30";
const SUMS: &str = "SHA256SUMS.txt";
/// Far above any installer; stops a runaway download.
const MAX_DOWNLOAD: u64 = 500 * 1024 * 1024;

/// The version of this build: the release tag in CI (which can be a beta of
/// the Cargo version), else the Cargo version.
pub const VERSION: &str = env!("DDT_NEXT_VERSION");

/// How this copy was installed, so what an update has to replace.
#[derive(Debug, Clone, PartialEq)]
pub enum Install {
    /// DDT-Next.app
    MacApp(PathBuf),
    AppImage(PathBuf),
    Deb,
    /// installed with the Windows setup program
    Nsis,
    /// built from source, or in a place that cannot be changed: the release
    /// page is opened instead
    Manual,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// A newer version.
#[derive(Debug, Clone)]
pub struct Update {
    pub version: Version,
    pub notes: String,
    pub page: String,
    /// the file for this computer and the checksum list
    files: Option<(Asset, Asset)>,
}

impl Update {
    /// Can it be installed from inside the app?
    pub fn installable(&self) -> bool {
        self.files.is_some()
    }
}

impl Install {
    pub fn detect() -> Self {
        let Ok(exe) = std::env::current_exe() else {
            return Install::Manual;
        };
        let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
        Self::from_paths(&exe, appimage.as_deref())
    }

    fn from_paths(exe: &Path, appimage: Option<&Path>) -> Self {
        if cfg!(target_os = "macos") {
            // DDT-Next.app/Contents/MacOS/ddt-next
            let app = exe
                .ancestors()
                .nth(3)
                .filter(|a| a.extension().is_some_and(|e| e == "app"));
            return match app {
                // macOS runs a quarantined app from a read-only copy
                Some(a)
                    if !a.components().any(|c| c.as_os_str() == "AppTranslocation")
                        && a.parent().is_some_and(writable) =>
                {
                    Install::MacApp(a.to_path_buf())
                }
                _ => Install::Manual,
            };
        }
        if cfg!(target_os = "windows") {
            let setup = exe
                .parent()
                .is_some_and(|d| d.join("uninstall.exe").is_file());
            return if setup {
                Install::Nsis
            } else {
                Install::Manual
            };
        }
        match appimage {
            Some(a) if a.is_file() && a.parent().is_some_and(writable) => {
                Install::AppImage(a.to_path_buf())
            }
            Some(_) => Install::Manual,
            None if exe == Path::new("/usr/bin/ddt-next") => Install::Deb,
            None => Install::Manual,
        }
    }

    fn suffix(&self) -> Option<&'static str> {
        Some(match self {
            Install::MacApp(_) => ".app.zip",
            Install::AppImage(_) => ".AppImage",
            Install::Deb => ".deb",
            Install::Nsis => "-setup.exe",
            Install::Manual => return None,
        })
    }
}

/// Can files be created in this folder?
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".ddt-next-{}", std::process::id()));
    let ok = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Names of this processor in the installer file names.
fn arch_names() -> &'static [&'static str] {
    match std::env::consts::ARCH {
        "x86_64" => &["_x86_64", "_amd64", "_x64"],
        "aarch64" => &["_aarch64", "_arm64"],
        _ => &[],
    }
}

fn agent() -> ureq::Agent {
    // the system's certificates: virus scanners and company proxies add theirs
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .user_agent("DDT-Next")
        .tls_config(tls)
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// The newest release above `current`. Pre-releases are offered only to
/// people who run one.
fn pick(releases: Vec<Release>, current: &Version, install: &Install) -> Option<Update> {
    let (version, r) = releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let v = Version::parse(r.tag_name.trim_start_matches('v')).ok()?;
            let beta = r.prerelease || !v.pre.is_empty();
            (v > *current && (!beta || !current.pre.is_empty())).then_some((v, r))
        })
        .max_by(|a, b| a.0.cmp(&b.0))?;
    let own = |a: &&Asset| {
        a.browser_download_url
            .starts_with("https://github.com/gergosofalvi/DDT-Next/releases/download/")
            // the name becomes a local file name
            && !a.name.starts_with('.')
            && a.name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let file = install.suffix().and_then(|s| {
        r.assets
            .iter()
            .filter(own)
            .find(|a| a.name.ends_with(s) && arch_names().iter().any(|n| a.name.contains(n)))
    });
    let sums = r.assets.iter().filter(own).find(|a| a.name == SUMS);
    Some(Update {
        version,
        files: file.cloned().zip(sums.cloned()),
        notes: r.body.unwrap_or_default().trim().to_string(),
        page: r.html_url,
    })
}

/// Ask GitHub for a newer version (blocking).
pub fn check() -> Result<Option<Update>, String> {
    let list: Vec<Release> = agent()
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .call()
        .and_then(|mut r| r.body_mut().read_json())
        .map_err(|e| e.to_string())?;
    let current = Version::parse(VERSION).map_err(|e| e.to_string())?;
    Ok(pick(list, &current, &Install::detect()))
}

/// The checksum of `name` in a `sha256sum` list.
fn checksum<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name && hash.len() == 64).then_some(hash)
    })
}

/// Copy `from` to `to`, and return the SHA-256 of what was written.
fn copy_hashed(
    from: &mut dyn Read,
    to: &mut dyn Write,
    total: u64,
    progress: &dyn Fn(f32),
) -> Result<String, String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    let mut done = 0u64;
    loop {
        let n = from.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > MAX_DOWNLOAD {
            return Err("the download is too large".into());
        }
        hash.update(&buf[..n]);
        to.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        if total > 0 {
            progress((done as f32 / total as f32).min(1.0));
        }
    }
    to.flush().map_err(|e| e.to_string())?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Download the file for this computer and check it (blocking).
fn download(u: &Update, progress: &dyn Fn(f32)) -> Result<PathBuf, String> {
    let (file, sums) = u.files.as_ref().ok_or("no installer for this computer")?;
    let web = agent();
    let list = web
        .get(&sums.browser_download_url)
        .call()
        .and_then(|mut r| r.body_mut().read_to_string())
        .map_err(|e| e.to_string())?;
    let want = checksum(&list, &file.name).ok_or("the release has no checksum for this file")?;

    let dir = dirs::cache_dir()
        .ok_or("no cache folder")?
        .join("DDT-Next")
        .join("update");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(&file.name);
    let mut r = web
        .get(&file.browser_download_url)
        .call()
        .map_err(|e| e.to_string())?;
    let total = r.body().content_length().unwrap_or(0);
    let mut out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let mut body = r.body_mut().as_reader();
    let got = copy_hashed(&mut body, &mut out, total, progress)?;
    let listed = file
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"));
    if !got.eq_ignore_ascii_case(want) || listed.is_some_and(|d| !got.eq_ignore_ascii_case(d)) {
        let _ = std::fs::remove_file(&path);
        return Err("the checksum of the download does not match, it was deleted".into());
    }
    Ok(path)
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!(
            "{}: {}",
            cmd.get_program().to_string_lossy(),
            text.trim()
        ))
    }
}

/// Developer team in the signature of a macOS app, None when it has none.
fn team(app: &Path) -> Option<String> {
    run(Command::new("codesign")
        .args(["-dv", "--verbose=2"])
        .arg(app))
    .ok()?
    .lines()
    .find_map(|l| l.strip_prefix("TeamIdentifier="))
    .filter(|t| *t != "not set")
    .map(str::to_string)
}

/// Replace `target` with `new` (same folder's file system): the old one is
/// put back when the new one cannot take its place.
fn swap(new: &Path, target: &Path, old: &Path) -> Result<(), String> {
    std::fs::rename(target, old).map_err(|e| e.to_string())?;
    std::fs::rename(new, target).map_err(|e| {
        let _ = std::fs::rename(old, target);
        e.to_string()
    })
}

/// Download, check and install. Returns the command that starts the new
/// version (on Windows: its setup program); run it, then quit.
pub fn install(u: &Update, progress: &dyn Fn(f32)) -> Result<Command, String> {
    let kind = Install::detect();
    let file = download(u, progress)?;
    match kind {
        Install::Manual => Err("this copy cannot update itself".into()),
        Install::Nsis => {
            let mut c = Command::new(file);
            // passive: shows its progress, asks nothing, starts the app again
            c.args(["/P", "/R"]);
            Ok(c)
        }
        Install::Deb => {
            run(Command::new("pkexec")
                .args(["apt-get", "install", "-y"])
                .arg(&file))?;
            Ok(Command::new("/usr/bin/ddt-next"))
        }
        Install::AppImage(target) => {
            replace_appimage(&file, &target)?;
            Ok(Command::new(target))
        }
        Install::MacApp(target) => {
            let dir = target.parent().ok_or("no folder")?;
            let stage = dir.join(".ddt-next-update");
            let _ = std::fs::remove_dir_all(&stage);
            std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
            let done = replace_mac_app(&file, &target, &stage);
            let _ = std::fs::remove_dir_all(&stage);
            done?;
            let mut c = Command::new("open");
            c.arg("-n").arg(target);
            Ok(c)
        }
    }
}

fn replace_appimage(file: &Path, target: &Path) -> Result<(), String> {
    let new = target.with_extension("new");
    std::fs::copy(file, &new).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    // the running AppImage keeps its open file
    std::fs::rename(&new, target).map_err(|e| e.to_string())
}

fn replace_mac_app(zip: &Path, target: &Path, stage: &Path) -> Result<(), String> {
    run(Command::new("ditto").args(["-x", "-k"]).arg(zip).arg(stage))?;
    let new = stage.join("DDT-Next.app");
    if !new.join("Contents/MacOS/ddt-next").is_file() {
        return Err("the download does not contain DDT-Next.app".into());
    }
    if let Some(ours) = team(target) {
        run(Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&new))?;
        if team(&new).as_deref() != Some(ours.as_str()) {
            return Err("the new version is signed by someone else".into());
        }
    }
    swap(&new, target, &stage.join("old.app"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, files: &[&str]) -> Release {
        let assets = files
            .iter()
            .map(|n| {
                serde_json::json!({"name": n, "browser_download_url":
                format!("https://github.com/gergosofalvi/DDT-Next/releases/download/{tag}/{n}")})
            })
            .collect::<Vec<_>>();
        serde_json::from_value(serde_json::json!({
            "tag_name": tag, "prerelease": prerelease, "html_url": "https://x", "assets": assets,
            "body": null
        }))
        .unwrap()
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn offers_the_newest_release_of_the_same_channel() {
        let list = || {
            vec![
                release("v0.5.1", false, &[]),
                release("v0.10.0", false, &[]),
                release("v0.11.0-beta.1", true, &[]),
                release("nightly", false, &[]),
            ]
        };
        let get = |cur: &str| pick(list(), &v(cur), &Install::Manual).map(|u| u.version);
        assert_eq!(get("0.5.0"), Some(v("0.10.0")));
        assert_eq!(get("0.10.0"), None);
        assert_eq!(get("0.10.0-beta.2"), Some(v("0.11.0-beta.1")));
        assert_eq!(get("1.0.0"), None);
    }

    #[test]
    fn picks_the_file_for_this_computer() {
        let arch = arch_names().first().copied().unwrap_or("_none");
        let deb = format!("ddt-next_0.6.0{arch}.deb");
        let img = format!("ddt-next_0.6.0{arch}.AppImage");
        let files = ["ddt-next_0.6.0_sparc.deb", &deb, &img, SUMS];
        let name = |files: &[&str], i: &Install| {
            pick(vec![release("v0.6.0", false, files)], &v("0.5.0"), i)
                .unwrap()
                .files
                .map(|f| f.0.name)
        };
        assert_eq!(name(&files, &Install::Deb), Some(deb.clone()));
        let appimage = Install::AppImage("/x".into());
        assert_eq!(name(&files, &appimage), Some(img.clone()));
        assert_eq!(name(&files, &Install::Manual), None);
        // never without checksums
        assert_eq!(name(&files[..3], &Install::Deb), None);
        // nor from another address, or with a path in its name
        let mut r = release("v0.6.0", false, &files);
        r.assets[1].browser_download_url = "https://example.com/x.deb".into();
        assert!(!pick(vec![r], &v("0.5.0"), &Install::Deb)
            .unwrap()
            .installable());
        let bad = format!("../ddt-next{arch}.deb");
        assert_eq!(name(&[&bad, SUMS], &Install::Deb), None);
    }

    #[test]
    fn checksums() {
        let h = "a".repeat(64);
        let sums = format!("{h}  one.deb\n{h} *two.exe\nshort  three\n");
        assert_eq!(checksum(&sums, "one.deb"), Some(h.as_str()));
        assert_eq!(checksum(&sums, "two.exe"), Some(h.as_str()));
        assert_eq!(checksum(&sums, "three"), None);
        assert_eq!(checksum(&sums, "ne.deb"), None);
        let mut out = Vec::new();
        let got = copy_hashed(&mut &b"abc"[..], &mut out, 3, &|_| {}).unwrap();
        assert_eq!(out, b"abc");
        assert_eq!(
            got,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_failed_swap_puts_the_old_one_back() {
        let d = std::env::temp_dir().join(format!("ddt-next-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (new, target, old) = (d.join("new"), d.join("app"), d.join("old"));
        std::fs::write(&target, "1").unwrap();
        assert!(swap(&new, &target, &old).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "1");
        std::fs::write(&new, "2").unwrap();
        swap(&new, &target, &old).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "2");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn install_kinds() {
        let d = std::env::temp_dir().join(format!("ddt-next-kind-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let img = d.join("DDT-Next.AppImage");
        std::fs::write(&img, "old").unwrap();
        let k = |e: &str, a: Option<&Path>| Install::from_paths(Path::new(e), a);
        assert_eq!(k("/usr/bin/ddt-next", None), Install::Deb);
        assert_eq!(k("/src/target/release/ddt-next", None), Install::Manual);
        assert_eq!(
            k("/tmp/.mount/usr/bin/ddt-next", Some(&img)),
            Install::AppImage(img.clone())
        );
        let new = d.join("download");
        std::fs::write(&new, "new").unwrap();
        replace_appimage(&new, &img).unwrap();
        assert_eq!(std::fs::read_to_string(&img).unwrap(), "new");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&img).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
