//! ECU database (port of `ecu_database.py`): `ecu.zip` (db.json + ECU json files)
//! and loose `./json/*.json.targets` files.
//!
//! Zip safety: entries are only read into memory by exact name, never extracted
//! to disk (no path traversal), and every read is size-capped (no zip bombs).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use thiserror::Error;

use crate::ident::{EcuIdent, Protocol};
use crate::layout::Layout;
use crate::model::EcuFile;

/// Largest single entry we will decompress (db.json is ~10 MB today).
pub const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("json in {file}: {err}")]
    Json {
        file: String,
        err: serde_json::Error,
    },
    #[error("entry {0} is larger than the {MAX_ENTRY_BYTES} byte limit")]
    TooLarge(String),
    #[error("ECU file {0} not found")]
    NotFound(String),
}

#[derive(Deserialize)]
struct ZipAutoIdent {
    #[serde(default)]
    diagnostic_version: String,
    #[serde(default)]
    supplier_code: String,
    #[serde(default)]
    soft_version: String,
    #[serde(default)]
    version: String,
}

#[derive(Deserialize)]
struct ZipTarget {
    #[serde(default)]
    group: String,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    projects: Vec<String>,
    #[serde(default, deserialize_with = "de_addr")]
    address: String,
    #[serde(default)]
    ecuname: String,
    #[serde(default)]
    autoidents: Vec<ZipAutoIdent>,
}

#[derive(Deserialize)]
struct JsonTarget {
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    diagnostic_version: Option<String>,
    #[serde(default)]
    diagnotic_version: Option<String>, // typo kept by the original format
    #[serde(default)]
    supplier_code: String,
    #[serde(default)]
    soft_version: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    group: String,
    #[serde(default)]
    projects: Vec<String>,
    #[serde(deserialize_with = "de_addr")]
    address: String,
}

fn de_addr<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

#[derive(Debug, Default)]
pub struct EcuDatabase {
    pub targets: Vec<EcuIdent>,
    pub numecu: usize,
    pub available_addr_kwp: Vec<String>,
    pub available_addr_can: Vec<String>,
    /// address -> group name
    pub addr_group_mapping: BTreeMap<String, String>,
    /// project code -> protocol -> addresses
    pub vehiclemap: BTreeMap<String, Vec<(String, String)>>,
    zip_path: Option<PathBuf>,
    json_dir: Option<PathBuf>,
    /// The archive stays open: re-reading the central directory of a
    /// 10 000-entry ecu.zip for every file would be slow.
    zip: Option<Mutex<zip::ZipArchive<File>>>,
}

fn read_capped<R: Read>(r: R, name: &str) -> Result<Vec<u8>, DatabaseError> {
    let mut buf = Vec::new();
    let n = r.take(MAX_ENTRY_BYTES + 1).read_to_end(&mut buf)?;
    if n as u64 > MAX_ENTRY_BYTES {
        return Err(DatabaseError::TooLarge(name.into()));
    }
    Ok(buf)
}

fn zip_entry<R: Read + Seek>(
    z: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Vec<u8>, DatabaseError> {
    let f = z.by_name(name)?;
    if f.size() > MAX_ENTRY_BYTES {
        return Err(DatabaseError::TooLarge(name.into()));
    }
    read_capped(f, name)
}

impl EcuDatabase {
    /// Load from a data directory laid out like the Python app's working dir:
    /// `ecu.zip` and/or `json/*.json.targets`.
    pub fn load_dir(dir: &Path) -> Result<Self, DatabaseError> {
        let mut db = EcuDatabase::default();
        let json_dir = dir.join("json");
        if json_dir.is_dir() {
            db.load_json_targets(&json_dir)?;
            db.json_dir = Some(json_dir);
        }
        let zip = dir.join("ecu.zip");
        if zip.is_file() {
            db.load_zip(&zip)?;
        }
        Ok(db)
    }

    fn note_addr(&mut self, protocol: &str, addr: &str, group: &str) {
        if protocol.contains("KWP") {
            if !self.available_addr_kwp.iter().any(|a| a == addr) {
                self.available_addr_kwp.push(addr.to_string());
            }
        } else if protocol.contains("CAN") && !self.available_addr_can.iter().any(|a| a == addr) {
            self.available_addr_can.push(addr.to_string());
        }
        self.addr_group_mapping
            .entry(addr.to_string())
            .or_insert_with(|| group.to_string());
    }

    fn add_vehicle(&mut self, project: &str, protocol: &str, addr: &str) {
        let e = self.vehiclemap.entry(project.to_string()).or_default();
        let item = (protocol.to_string(), addr.to_string());
        if !e.contains(&item) {
            e.push(item);
        }
    }

    pub fn load_zip(&mut self, path: &Path) -> Result<(), DatabaseError> {
        let mut z = zip::ZipArchive::new(File::open(path)?)?;
        let raw = zip_entry(&mut z, "db.json")?;
        let dbdict: BTreeMap<String, ZipTarget> =
            serde_json::from_slice(&raw).map_err(|err| DatabaseError::Json {
                file: "db.json".into(),
                err,
            })?;
        for (href, t) in dbdict {
            self.numecu += 1;
            let proto = t
                .protocol
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "Unknown".into());
            self.note_addr(&proto, &t.address, &t.group);
            let mk = |dv: &str, sup: &str, soft: &str, ver: &str| EcuIdent {
                diagversion: dv.into(),
                supplier: sup.into(),
                soft: soft.into(),
                version: ver.into(),
                name: t.ecuname.clone(),
                group: t.group.clone(),
                href: href.clone(),
                protocol: Protocol::from_db(&proto),
                projects: t.projects.clone(),
                addr: t.address.clone(),
                zipped: true,
            };
            if t.autoidents.is_empty() {
                self.targets.push(mk("", "", "", ""));
            } else {
                for a in &t.autoidents {
                    self.targets.push(mk(
                        &a.diagnostic_version,
                        &a.supplier_code,
                        &a.soft_version,
                        &a.version,
                    ));
                }
            }
            for p in &t.projects {
                self.add_vehicle(p, &proto, &t.address);
            }
        }
        self.zip_path = Some(path.to_path_buf());
        self.zip = Some(Mutex::new(z));
        Ok(())
    }

    fn load_json_targets(&mut self, dir: &Path) -> Result<(), DatabaseError> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_string_lossy().ends_with(".json.targets"))
            .collect();
        files.sort();
        for f in files {
            self.numecu += 1;
            let raw = read_capped(File::open(&f)?, &f.to_string_lossy())?;
            let list: Vec<JsonTarget> =
                serde_json::from_slice(&raw).map_err(|err| DatabaseError::Json {
                    file: f.to_string_lossy().into(),
                    err,
                })?;
            let href = f.to_string_lossy().trim_end_matches(".targets").to_string();
            let name = Path::new(&href)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for t in list {
                let proto = t
                    .protocol
                    .clone()
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "Unknown".into());
                self.note_addr(&proto, &t.address, &t.group);
                for p in &t.projects {
                    self.add_vehicle(p, &proto, &t.address);
                }
                self.targets.push(EcuIdent {
                    diagversion: t
                        .diagnostic_version
                        .or(t.diagnotic_version)
                        .unwrap_or_default(),
                    supplier: t.supplier_code,
                    soft: t.soft_version,
                    version: t.version,
                    name: name.clone(),
                    group: t.group,
                    href: href.clone(),
                    protocol: Protocol::from_db(&proto),
                    projects: t.projects,
                    addr: t.address,
                    zipped: false,
                });
            }
        }
        Ok(())
    }

    /// Raw bytes of a database file: loose `json/` files first (as in Python), then `ecu.zip`.
    fn read_db_file(&self, href: &str) -> Result<Vec<u8>, DatabaseError> {
        let p = Path::new(href);
        if href.ends_with(".json") && p.is_file() {
            return read_capped(File::open(p)?, href);
        }
        if let (Some(dir), Some(base)) = (&self.json_dir, p.file_name()) {
            let cand = dir.join(base);
            if cand.is_file() {
                return read_capped(File::open(&cand)?, href);
            }
        }
        if let Some(z) = &self.zip {
            let mut z = z.lock().expect("zip lock");
            let base = p
                .file_name()
                .map(|b| b.to_string_lossy().into_owned())
                .unwrap_or_default();
            for name in [href, base.as_str()] {
                if z.index_for_name(name).is_some() {
                    return zip_entry(&mut z, name);
                }
            }
        }
        Err(DatabaseError::NotFound(href.into()))
    }

    /// Load an ECU definition referenced by an [`EcuIdent::href`].
    pub fn open_ecu_file(&self, href: &str) -> Result<EcuFile, DatabaseError> {
        let raw = self.read_db_file(href)?;
        EcuFile::from_json(&raw).map_err(|err| DatabaseError::Json {
            file: href.into(),
            err,
        })
    }

    /// Load the screen layout of an ECU (`<href>.layout`).
    pub fn open_layout(&self, href: &str) -> Result<Layout, DatabaseError> {
        let name = format!("{href}.layout");
        let raw = self.read_db_file(&name)?;
        Layout::from_json(&raw).map_err(|err| DatabaseError::Json { file: name, err })
    }

    /// A picture from `graphics/` in ecu.zip (`::pic:` labels). Name without extension.
    pub fn read_graphic(&self, name: &str) -> Option<Vec<u8>> {
        let z = self.zip.as_ref()?;
        let mut z = z.lock().ok()?;
        let base = format!("graphics/{}", name.trim_start_matches('/'));
        for cand in [format!("{base}.gif"), format!("{base}.GIF"), base.clone()] {
            if z.index_for_name(&cand).is_some() {
                return zip_entry(&mut z, &cand).ok();
            }
        }
        // case-insensitive fallback
        let lower = format!("{}.gif", base.to_lowercase());
        let found = z
            .file_names()
            .find(|n| n.to_lowercase() == lower)
            .map(str::to_string)?;
        zip_entry(&mut z, &found).ok()
    }

    /// Database entries used by a vehicle project code (db.json `projects`).
    pub fn targets_for_project<'a>(
        &'a self,
        code: &'a str,
    ) -> impl Iterator<Item = &'a EcuIdent> + 'a {
        self.targets
            .iter()
            .filter(move |t| t.projects.iter().any(|p| p == code))
    }

    /// Identify an ECU from what it reports (port of the matching in
    /// `ecu_scanner.py`): exact match with exact casing, then ignoring case;
    /// otherwise the approximate candidate (same supplier and soft) whose
    /// numeric version is closest. `bus` is "CAN", "KWP" or "DOIP".
    /// Like Python, matching is not restricted to the probed address; the
    /// returned ident carries the address it was found at.
    pub fn identify(
        &self,
        bus: &str,
        addr: &str,
        diagversion: &str,
        supplier: &str,
        soft: &str,
        version: &str,
    ) -> Option<IdentMatch> {
        let bus_u = bus.to_uppercase();
        let proto_ok = |t: &EcuIdent| {
            if bus_u == "DOIP" {
                matches!(t.protocol, Protocol::Can | Protocol::Doip)
            } else {
                !(t.protocol == Protocol::Can && bus != "CAN")
                    && !(t.protocol == Protocol::Kwp2000 && bus != "KWP")
            }
        };
        let mut approx: Vec<&EcuIdent> = Vec::new();
        let mut found_approx = false;
        for ignore_case in [false, true] {
            let collect = !found_approx;
            for t in self.targets.iter().filter(|t| proto_ok(t)) {
                if t.check_with(diagversion, supplier, soft, version, ignore_case) {
                    let mut m = t.clone();
                    m.addr = addr.to_string();
                    return Some(IdentMatch::Exact(m));
                } else if collect && t.check_approximate(supplier, soft, ignore_case) {
                    approx.push(t);
                    found_approx = true;
                }
            }
        }
        let want = u128::from_str_radix(version, 16).ok()?;
        let mut best: Option<(&EcuIdent, u128)> = None;
        for t in approx {
            let tbus = if bus_u == "DOIP" {
                if !matches!(t.protocol, Protocol::Can | Protocol::Doip) {
                    continue;
                }
                bus
            } else if matches!(t.protocol, Protocol::Kwp2000 | Protocol::Iso8) {
                "KWP"
            } else {
                "CAN"
            };
            if tbus != bus {
                continue;
            }
            let Ok(tv) = u128::from_str_radix(&t.version, 16) else {
                continue;
            };
            let delta = tv.abs_diff(want);
            if delta < 0xFFFFFF && best.is_none_or(|(_, d)| delta < d) {
                best = Some((t, delta));
            }
        }
        best.map(|(t, _)| {
            let mut m = t.clone();
            m.addr = addr.to_string();
            IdentMatch::Approximate(m)
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum IdentMatch {
    Exact(EcuIdent),
    /// Closest version with the same supplier and soft ("not perfect match").
    Approximate(EcuIdent),
}
