//! Settings kept between runs (~/Library/Application Support/DDT4All/settings.json on macOS).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Settings {
    pub data_dir: Option<PathBuf>,
    pub language: Option<String>,
    #[serde(default)]
    pub dark: bool,
    #[serde(default)]
    pub profiles: Vec<ddt_transport::AdapterProfile>,
    #[serde(default)]
    pub last_profile: Option<usize>,
    /// View > Text size (None: the default, 1.15)
    #[serde(default)]
    pub text_scale: Option<f32>,
    /// the vehicle and its ECUs as last used (restored at start)
    #[serde(default)]
    pub last_vehicle: VehicleState,
    /// vehicle and ECUs saved with each connection profile (by profile name)
    #[serde(default)]
    pub profile_vehicles: std::collections::BTreeMap<String, VehicleState>,
    /// Settings: where backups go (None: Documents/DDT4All/backups)
    #[serde(default)]
    pub backup_dir: Option<PathBuf>,
    /// Settings: where log files go (None: Documents/DDT4All/logs)
    #[serde(default)]
    pub log_dir: Option<PathBuf>,
    /// Settings: do not look for a new version at start
    #[serde(default)]
    pub no_update_check: bool,
    /// BLE adapters: the device that connected last, by adapter kind
    #[serde(default)]
    pub ble_devices: std::collections::BTreeMap<String, BleDevice>,
}

/// A Bluetooth LE adapter that connected before.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BleDevice {
    pub id: String,
    pub name: String,
}

/// The folders chosen in Settings, read by `backup_root()` and `log_dir()`.
static FOLDERS: std::sync::RwLock<(Option<PathBuf>, Option<PathBuf>)> =
    std::sync::RwLock::new((None, None));

pub fn set_folders(backup: Option<PathBuf>, logs: Option<PathBuf>) {
    if let Ok(mut f) = FOLDERS.write() {
        *f = (backup, logs);
    }
}

pub fn backup_folder() -> Option<PathBuf> {
    FOLDERS.read().ok().and_then(|f| f.0.clone())
}

pub fn log_folder() -> Option<PathBuf> {
    FOLDERS.read().ok().and_then(|f| f.1.clone())
}

/// Documents/DDT-Next/<name>: the default place of backups and logs.
pub fn default_folder(name: &str) -> PathBuf {
    documents().join(APP_DIR).join(name)
}

fn documents() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Folder name of the application's settings and documents.
const APP_DIR: &str = "DDT-Next";
/// Folder name used before the rename; its settings and folders are taken over.
const OLD_APP_DIR: &str = "DDT4All";

/// An ECU of the vehicle: found by the scan or added by hand.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VehEcu {
    pub name: String,
    pub group: String,
    pub addr: String,
    pub detail: String,
    /// 0 exact, 1 approximate, 2 by hand, 3 answered but no ECU file
    pub status: i32,
    pub href: Option<String>,
}

/// The chosen vehicle (project code, e.g. "X61") and its ECU list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VehicleState {
    #[serde(default)]
    pub vehicle: Option<String>,
    #[serde(default)]
    pub ecus: Vec<VehEcu>,
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(APP_DIR).join("settings.json"))
}

fn old_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(OLD_APP_DIR).join("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        let read = |p: Option<PathBuf>| {
            p.and_then(|p| std::fs::read(p).ok())
                .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
        };
        if let Some(s) = read(path()) {
            return s;
        }
        // first start after the rename: take over the old settings, and keep
        // backups and logs where they are (Settings can move them later)
        match read(old_path()) {
            Some(mut s) => {
                let old_docs = documents().join(OLD_APP_DIR);
                if s.backup_dir.is_none() && old_docs.join("backups").is_dir() {
                    s.backup_dir = Some(old_docs.join("backups"));
                }
                if s.log_dir.is_none() && old_docs.join("logs").is_dir() {
                    s.log_dir = Some(old_docs.join("logs"));
                }
                s.save();
                s
            }
            None => Settings::default(),
        }
    }

    pub fn save(&self) {
        if let Some(p) = path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(b) = serde_json::to_vec_pretty(self) {
                let _ = std::fs::write(p, b);
            }
        }
    }
}

/// Does this folder hold an ECU database?
pub fn has_database(dir: &Path) -> bool {
    dir.join("ecu.zip").is_file() || dir.join("json").is_dir()
}

/// Folders that belong to the app: next to the program (on macOS also next
/// to DDT-Next.app, on Linux next to the AppImage), and `resources` in there.
fn app_dirs(exe: Option<&Path>, appimage: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let near = appimage
        .and_then(Path::parent)
        .into_iter()
        .chain(exe.into_iter().flat_map(|e| e.ancestors().skip(1).take(4)));
    for dir in near {
        v.push(dir.to_path_buf());
        v.push(dir.join("resources"));
        v.push(dir.join("Resources"));
        // started from a source checkout (target/release)
        v.push(dir.join("crates/ddt-app/resources"));
    }
    v
}

/// Where to look for ecu.zip and projects.json when nothing was chosen yet.
pub fn candidate_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("DDT_NEXT_DATA") {
        v.push(PathBuf::from(d));
    }
    v.extend(app_dirs(
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("APPIMAGE").map(PathBuf::from).as_deref(),
    ));
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd.join("resources"));
        v.push(cwd);
    }
    if let Some(home) = dirs::home_dir() {
        for sub in [
            "DDT-Next",
            "Documents/DDT-Next",
            "ddt4all",
            "DDT4All",
            "Documents/ddt4all",
            "Documents/DDT4All",
        ] {
            v.push(home.join(sub));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_next_to_the_app_and_in_resources() {
        let has = |v: &[PathBuf], p: &str| v.iter().any(|d| d == Path::new(p));
        let v = app_dirs(Some(Path::new("/src/target/release/ddt-next")), None);
        assert_eq!(v[0], Path::new("/src/target/release"));
        assert!(has(&v, "/src/target/release/resources"));
        assert!(has(&v, "/src/resources"));
        assert!(has(&v, "/src/crates/ddt-app/resources"));

        let mac = "/Applications/DDT-Next.app/Contents/MacOS/ddt-next";
        let v = app_dirs(Some(Path::new(mac)), None);
        assert!(has(&v, "/Applications"));
        assert!(has(&v, "/Applications/DDT-Next.app/Contents/Resources"));

        let v = app_dirs(
            Some(Path::new("/tmp/.mount_x/usr/bin/ddt-next")),
            Some(Path::new("/home/me/apps/DDT-Next.AppImage")),
        );
        assert_eq!(v[0], Path::new("/home/me/apps"));
    }
}
