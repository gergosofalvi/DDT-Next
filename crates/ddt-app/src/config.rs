//! Settings kept between runs (~/Library/Application Support/DDT4All/settings.json on macOS).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Settings {
    /// Settings: the folder of ecu.zip, backups and logs (None: Documents/DDT-Next)
    #[serde(default)]
    pub folder: Option<PathBuf>,
    /// where ecu.zip was picked before 0.5.1, still looked at
    #[serde(default)]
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
    /// width of the left side and height of the log, as dragged
    #[serde(default)]
    pub side_width: Option<f32>,
    #[serde(default)]
    pub log_height: Option<f32>,
    /// the vehicle and its ECUs as last used (restored at start)
    #[serde(default)]
    pub last_vehicle: VehicleState,
    /// vehicle and ECUs saved with each connection profile (by profile name)
    #[serde(default)]
    pub profile_vehicles: std::collections::BTreeMap<String, VehicleState>,
    /// where backups went before 0.5.1, still listed
    #[serde(default)]
    pub backup_dir: Option<PathBuf>,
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

/// The folder chosen in Settings, and the backup folder of earlier versions.
static FOLDERS: std::sync::RwLock<(Option<PathBuf>, Option<PathBuf>)> =
    std::sync::RwLock::new((None, None));

pub fn set_folders(data: Option<PathBuf>, old_backups: Option<PathBuf>) {
    if let Ok(mut f) = FOLDERS.write() {
        *f = (data, old_backups);
    }
}

/// The one folder of the app: ecu.zip is expected here, backups and logs go
/// into it. Documents/DDT-Next unless another one is chosen in Settings.
pub fn data_folder() -> PathBuf {
    FOLDERS
        .read()
        .ok()
        .and_then(|f| f.0.clone())
        .unwrap_or_else(|| documents().join(APP_DIR))
}

/// A separate backup folder from before 0.5.1: its backups are still listed.
pub fn old_backup_folder() -> Option<PathBuf> {
    FOLDERS.read().ok().and_then(|f| f.1.clone())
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
        // first start after the rename: take over the old settings and keep
        // the old backups in the list
        match read(old_path()) {
            Some(mut s) => {
                let old_docs = documents().join(OLD_APP_DIR);
                if s.backup_dir.is_none() && old_docs.join("backups").is_dir() {
                    s.backup_dir = Some(old_docs.join("backups"));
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

/// Size and time of the ecu.zip in this folder, once its end is there: a file
/// that is still being copied has no end record.
pub fn zip_stamp(dir: &Path) -> Option<(u64, std::time::SystemTime)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(dir.join("ecu.zip")).ok()?;
    let meta = f.metadata().ok()?;
    // the end record is 22 bytes and a comment of up to 64 KB
    f.seek(SeekFrom::Start(meta.len().saturating_sub(22 + 0xFFFF)))
        .ok()?;
    let mut end = Vec::new();
    f.read_to_end(&mut end).ok()?;
    end.windows(4)
        .any(|w| w == b"PK\x05\x06")
        .then_some((meta.len(), meta.modified().ok()?))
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
    v.push(data_folder());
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

/// The user's lists of vehicle names in these folders, best first, with size
/// and time. File systems on Linux tell "Projects.json" from "projects.json",
/// and Windows hides the second extension of "projects.json.txt".
pub fn name_lists(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<NameList> {
    const FILES: [&str; 8] = [
        "vehicles.json",
        "Vehicles.json",
        "vehicles.json.txt",
        "projects.json",
        "Projects.json",
        "projects.json.txt",
        "vehicles/projects.json",
        "vehicles/projects.json.txt",
    ];
    let mut found: Vec<NameList> = Vec::new();
    for dir in dirs {
        for file in FILES {
            let path = dir.join(file);
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_file() && !found.iter().any(|(p, ..)| *p == path) {
                found.push((path, meta.len(), meta.modified().ok()));
            }
        }
    }
    found
}

/// Path, size and time of a names list.
pub type NameList = (PathBuf, u64, Option<std::time::SystemTime>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_name_lists() {
        let dir = std::env::temp_dir().join(format!("ddt-next-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(name_lists([dir.clone()]).is_empty());
        std::fs::write(dir.join("projects.json.txt"), "{}").unwrap();
        std::fs::write(dir.join("vehicles.json"), "{ }").unwrap();
        let found = name_lists([dir.clone(), dir.clone()]);
        assert_eq!(found[0].0, dir.join("vehicles.json"));
        assert_eq!(found[0].1, 3);
        assert_eq!(found.last().unwrap().0, dir.join("projects.json.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn half_copied_zip_is_not_ready() {
        let dir = std::env::temp_dir().join(format!("ddt-next-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(zip_stamp(&dir).is_none());
        let mut zip = b"PK\x03\x04 some data".to_vec();
        std::fs::write(dir.join("ecu.zip"), &zip).unwrap();
        assert!(zip_stamp(&dir).is_none());
        zip.extend(b"PK\x05\x06");
        zip.extend([0; 18]);
        std::fs::write(dir.join("ecu.zip"), &zip).unwrap();
        assert_eq!(zip_stamp(&dir).unwrap().0, zip.len() as u64);
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
