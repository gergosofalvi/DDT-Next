//! ECU backup: read every readable parameter of one ECU and save it.
//!
//! Safety: a backup only ever sends requests whose service is in
//! [`BACKUP_SERVICES`] (pure reads) and that need no input value. Each
//! request is checked again with a read-only [`SafetyPolicy`], whatever mode
//! the application is in, so expert mode cannot widen what a backup sends.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ddt_core::{Danger, EcuFile, SafetyPolicy, SafetyVerdict};

/// Services a backup may send: read data, read identification, read DTCs.
/// Session control (10), tester present (3E) and clear DTC (14) are left out
/// on purpose, although the normal read-only mode allows them.
pub const BACKUP_SERVICES: [u8; 6] = [0x17, 0x18, 0x19, 0x1A, 0x21, 0x22];

/// One request to send.
#[derive(Debug, Clone)]
pub struct PlannedRead {
    pub request: String,
    /// spaced hex, as built from the ECU file
    pub sent: String,
}

/// What the backup will send, and what it leaves out (and why).
#[derive(Debug, Default)]
pub struct Plan {
    pub reads: Vec<PlannedRead>,
    pub skipped: Vec<(String, String)>,
}

fn service_of(hex: &str) -> Option<u8> {
    let c: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    c.get(..2).and_then(|s| u8::from_str_radix(s, 16).ok())
}

/// Is this request stream something a backup may send?
pub fn allowed(stream: &str) -> bool {
    matches!(service_of(stream), Some(s) if BACKUP_SERVICES.contains(&s))
        && SafetyPolicy::read_only().check(stream) == SafetyVerdict::Allowed
}

pub fn plan(file: &EcuFile) -> Plan {
    let mut p = Plan::default();
    for r in &file.requests {
        if r.dataitems.is_empty() {
            continue; // nothing to save from its reply
        }
        if !r.sendbyte_dataitems.is_empty() {
            p.skipped
                .push((r.name.clone(), "needs input values (write)".into()));
            continue;
        }
        let stream = match file.build_request_stream(r, &[]) {
            Ok(s) => s.join(" "),
            Err(e) => {
                p.skipped
                    .push((r.name.clone(), format!("cannot build: {e}")));
                continue;
            }
        };
        if SafetyPolicy::danger_hex(&stream) == Some(Danger::ShortRead) {
            p.skipped.push((
                r.name.clone(),
                format!("{stream}: a 22 request shorter than 3 bytes can reset the ECU"),
            ));
            continue;
        }
        if !allowed(&stream) {
            let sid = service_of(&stream)
                .map(|s| format!("{s:02X}"))
                .unwrap_or_else(|| "?".into());
            p.skipped
                .push((r.name.clone(), format!("service {sid} is not a read")));
            continue;
        }
        p.reads.push(PlannedRead {
            request: r.name.clone(),
            sent: stream,
        });
    }
    p
}

/// Outcome of one request.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReadResult {
    pub request: String,
    pub sent: String,
    pub reply: Option<String>,
    pub ok: bool,
    /// "OK", "NRC 31 requestOutOfRange", "timeout", …
    pub status: String,
    pub values: BTreeMap<String, Option<String>>,
}

/// Facts written at the top of the report and into backup.json.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Meta {
    pub vehicle: String,
    pub group: String,
    pub ecu: String,
    pub version: String,
    pub ecu_file: String,
    pub address: String,
    pub protocol: String,
    pub adapter: String,
    /// battery voltage at the adapter (not in backups before 0.5.2)
    pub voltage: Option<f64>,
    /// "vehicle" or "demo"
    pub source: String,
    pub started: String,
    pub finished: String,
    pub application: String,
}

/// A part of a folder name: no spaces or dots, only letters, digits and `_`.
pub fn clean(part: &str) -> String {
    let mut out = String::new();
    for c in part.trim().chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

/// `Vehicle_X-Radio-Radio_2_0-2026_12_13-12_32_33`
pub fn folder_name(parts: &[&str], when: &chrono::DateTime<chrono::Local>) -> String {
    let mut v: Vec<String> = parts
        .iter()
        .map(|p| clean(p))
        .filter(|p| !p.is_empty())
        .collect();
    v.dedup();
    v.push(when.format("%Y_%m_%d-%H_%M_%S").to_string());
    v.join("-")
}

pub fn backup_root() -> PathBuf {
    crate::config::data_folder().join("backups")
}

/// Counts for the report.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Summary {
    pub parameters: usize,
    pub readable: usize,
    pub saved: usize,
    pub failed: usize,
    pub not_readable: usize,
    pub requests_planned: usize,
    pub requests_ok: usize,
    pub requests_failed: usize,
    pub requests_skipped: usize,
    pub screens: usize,
    pub screens_failed: usize,
}

#[derive(Default)]
pub struct Report {
    pub summary: Summary,
    /// data name -> why it was not saved
    pub failed: BTreeMap<String, String>,
    pub not_readable: Vec<String>,
}

pub fn summarize(file: &EcuFile, plan: &Plan, results: &[ReadResult]) -> Report {
    let mut readable: BTreeSet<&str> = BTreeSet::new();
    for p in &plan.reads {
        if let Some(r) = file.request(&p.request) {
            readable.extend(r.dataitems.keys().map(|k| k.as_str()));
        }
    }
    let mut saved: BTreeSet<&str> = BTreeSet::new();
    let mut why: BTreeMap<String, String> = BTreeMap::new();
    for r in results {
        for (k, v) in &r.values {
            if r.ok && v.is_some() {
                saved.insert(k.as_str());
            }
        }
        if let Some(req) = file.request(&r.request) {
            for k in req.dataitems.keys() {
                why.entry(k.clone()).or_insert_with(|| {
                    if r.ok {
                        format!("{}: no value in the reply", r.request)
                    } else {
                        format!("{}: {}", r.request, r.status)
                    }
                });
            }
        }
    }
    let failed: BTreeMap<String, String> = readable
        .iter()
        .filter(|k| !saved.contains(*k))
        .map(|k| {
            (
                k.to_string(),
                why.get(*k)
                    .cloned()
                    .unwrap_or_else(|| "not read (stopped)".into()),
            )
        })
        .collect();
    let not_readable: Vec<String> = file
        .data
        .keys()
        .filter(|k| !readable.contains(k.as_str()))
        .cloned()
        .collect();
    let ok = results.iter().filter(|r| r.ok).count();
    Report {
        summary: Summary {
            parameters: file.data.len(),
            readable: readable.len(),
            saved: saved.len(),
            failed: failed.len(),
            not_readable: not_readable.len(),
            requests_planned: plan.reads.len(),
            requests_ok: ok,
            requests_failed: results.len() - ok,
            requests_skipped: plan.skipped.len(),
            screens: 0,
            screens_failed: 0,
        },
        failed,
        not_readable,
    }
}

/// The report as text (report.txt and the dialog).
pub fn report_text(meta: &Meta, rep: &Report, plan: &Plan, folder: &Path) -> String {
    let s = &rep.summary;
    let mut t = String::new();
    let _ = writeln!(t, "DDT-Next ECU backup (read-only)");
    let _ = writeln!(t, "==============================");
    let _ = writeln!(t, "Vehicle     : {}", meta.vehicle);
    let _ = writeln!(t, "ECU         : {} ({})", meta.ecu, meta.group);
    let _ = writeln!(t, "Version     : {}", meta.version);
    let _ = writeln!(t, "ECU file    : {}", meta.ecu_file);
    let _ = writeln!(t, "Address     : {}  {}", meta.address, meta.protocol);
    let _ = writeln!(t, "Adapter     : {}", meta.adapter);
    if let Some(v) = meta.voltage {
        let _ = writeln!(t, "Voltage     : {v:.1} V");
    }
    let _ = writeln!(t, "Source      : {}", meta.source);
    let _ = writeln!(t, "Started     : {}", meta.started);
    let _ = writeln!(t, "Finished    : {}", meta.finished);
    let _ = writeln!(t, "Folder      : {}", folder.display());
    let _ = writeln!(t);
    let _ = writeln!(t, "Parameters in the ECU file : {}", s.parameters);
    let _ = writeln!(t, "  readable                 : {}", s.readable);
    let _ = writeln!(t, "  saved                    : {}", s.saved);
    let _ = writeln!(t, "  could not be saved       : {}", s.failed);
    let _ = writeln!(t, "  not readable (write only): {}", s.not_readable);
    let _ = writeln!(
        t,
        "Requests sent              : {} ({} OK, {} failed), {} left out",
        s.requests_planned, s.requests_ok, s.requests_failed, s.requests_skipped
    );
    let _ = writeln!(
        t,
        "Screen pictures            : {} ({} failed)",
        s.screens, s.screens_failed
    );
    if !rep.failed.is_empty() {
        let _ = writeln!(t, "\nCould not be saved:");
        for (k, why) in &rep.failed {
            let _ = writeln!(t, "  - {k}  [{why}]");
        }
    }
    if !plan.skipped.is_empty() {
        let _ = writeln!(t, "\nRequests left out (not sent):");
        for (k, why) in &plan.skipped {
            let _ = writeln!(t, "  - {k}  [{why}]");
        }
    }
    if !rep.not_readable.is_empty() {
        let _ = writeln!(t, "\nParameters without a read request:");
        for k in &rep.not_readable {
            let _ = writeln!(t, "  - {k}");
        }
    }
    t
}

fn csv(s: &str) -> String {
    if s.contains([';', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Write backup.json, values.csv and report.txt.
pub fn write_files(
    folder: &Path,
    meta: &Meta,
    rep: &Report,
    plan: &Plan,
    results: &[ReadResult],
) -> std::io::Result<String> {
    std::fs::create_dir_all(folder)?;
    let json = serde_json::json!({
        "meta": meta,
        "summary": rep.summary,
        "requests": results,
        "failed": rep.failed,
        "skipped": plan.skipped,
        "not_readable": rep.not_readable,
    });
    std::fs::write(
        folder.join("backup.json"),
        serde_json::to_vec_pretty(&json).unwrap_or_default(),
    )?;
    let mut c = String::from("request;parameter;value;sent;reply;status\n");
    for r in results {
        if r.values.is_empty() {
            let _ = writeln!(
                c,
                "{};;;{};{};{}",
                csv(&r.request),
                r.sent,
                r.reply.clone().unwrap_or_default(),
                csv(&r.status)
            );
        }
        for (k, v) in &r.values {
            let _ = writeln!(
                c,
                "{};{};{};{};{};{}",
                csv(&r.request),
                csv(k),
                csv(v.as_deref().unwrap_or("")),
                r.sent,
                r.reply.clone().unwrap_or_default(),
                csv(&r.status)
            );
        }
    }
    std::fs::write(folder.join("values.csv"), c)?;
    let text = report_text(meta, rep, plan, folder);
    std::fs::write(folder.join("report.txt"), &text)?;
    Ok(text)
}

// ---------- reading backups back (Backup browser) ----------

/// A backup found on disk.
#[derive(Debug, Clone)]
pub struct Saved {
    pub folder: PathBuf,
    pub meta: Meta,
    pub summary: Summary,
}

#[derive(serde::Deserialize)]
struct SavedFile {
    #[serde(default)]
    meta: Meta,
    #[serde(default)]
    summary: Summary,
    #[serde(default)]
    requests: Vec<ReadResult>,
}

fn read_saved(folder: &Path) -> Option<SavedFile> {
    let b = std::fs::read(folder.join("backup.json")).ok()?;
    serde_json::from_slice(&b).ok()
}

/// The backups in `root` (each a folder with backup.json), newest first.
pub fn list(root: &Path) -> Vec<Saved> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<Saved> = rd
        .flatten()
        .filter(|e| e.path().join("backup.json").is_file())
        .filter_map(|e| {
            let f = read_saved(&e.path())?;
            Some(Saved {
                folder: e.path(),
                meta: f.meta,
                summary: f.summary,
            })
        })
        .collect();
    v.sort_by(|a, b| b.meta.started.cmp(&a.meta.started));
    v
}

/// The backups of the app's folder and of the separate backup folder of
/// earlier versions, newest first.
pub fn list_all() -> Vec<Saved> {
    let root = backup_root();
    let mut v = list(&root);
    if let Some(old) = crate::config::old_backup_folder().filter(|d| *d != root) {
        v.extend(list(&old));
        v.sort_by(|a, b| b.meta.started.cmp(&a.meta.started));
    }
    v
}

/// Does `root` hold a backup with values of this ECU file, made from the same
/// source ("vehicle" or "demo")? Backups of another vehicle do not count.
pub fn covers(list: &[Saved], ecu_file: &str, source: &str, vehicle: &str) -> bool {
    list.iter().any(|b| {
        b.summary.saved > 0
            && b.meta.ecu_file == ecu_file
            // "demo" has a remark after it
            && b.meta.source.split(' ').next() == Some(source)
            && (b.meta.vehicle == vehicle || b.meta.vehicle.is_empty() || vehicle.is_empty())
    })
}

/// Is there at least one backup in `root`?
pub fn any(root: &Path) -> bool {
    std::fs::read_dir(root)
        .map(|rd| rd.flatten().any(|e| e.path().join("backup.json").is_file()))
        .unwrap_or(false)
}

/// A backup opened for viewing: the values per request, and the requests
/// that got no answer when it was made.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub folder: PathBuf,
    pub meta: Meta,
    pub values: std::collections::HashMap<String, BTreeMap<String, Option<String>>>,
    pub failed: std::collections::HashSet<String>,
    /// good answers as they came: request name, request, reply
    pub raw: Vec<(String, String, String)>,
}

/// Parameters with the voltage of the 12 V battery, best first; compared
/// without case, spaces and punctuation.
const BATTERY_VOLTAGE: [&str; 5] = [
    "batteryvoltage",
    "referencebatteryvoltage",
    "electricalenergymanagementbatteryvoltage",
    "noloadbatteryvoltage",
    "tensionbatterie",
];

impl Loaded {
    /// The battery voltage when the backup was made: what the adapter
    /// measured, else what the module itself reported.
    pub fn voltage(&self) -> Option<f64> {
        self.meta.voltage.or_else(|| {
            BATTERY_VOLTAGE.iter().find_map(|wanted| {
                self.values.values().flatten().find_map(|(name, value)| {
                    let plain: String = name
                        .chars()
                        .filter(|c| c.is_alphanumeric())
                        .flat_map(char::to_lowercase)
                        .collect();
                    if plain != *wanted {
                        return None;
                    }
                    let v = value.as_ref()?.split_whitespace().next()?.replace(',', ".");
                    // anything else is an "invalid" code of the module
                    v.parse().ok().filter(|v| (6.0..=16.5).contains(v))
                })
            })
        })
    }
}

pub fn load(folder: &Path) -> Result<Loaded, String> {
    let f = read_saved(folder).ok_or_else(|| "no readable backup.json".to_string())?;
    let mut l = Loaded {
        folder: folder.to_path_buf(),
        meta: f.meta,
        ..Default::default()
    };
    for r in f.requests {
        if r.ok {
            if let Some(reply) = r.reply {
                l.raw.push((r.request.clone(), r.sent, reply));
            }
            l.values.insert(r.request, r.values);
        } else {
            l.failed.insert(r.request);
        }
    }
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voltage_of_a_backup() {
        let with = |name: &str, value: &str| {
            let mut l = Loaded::default();
            l.values.insert(
                "Read".into(),
                BTreeMap::from([(name.to_string(), Some(value.to_string()))]),
            );
            l
        };
        assert_eq!(with("Battery voltage", "12.4").voltage(), Some(12.4));
        assert_eq!(with("BatteryVoltage", "12,4 V").voltage(), Some(12.4));
        assert_eq!(with("Battery voltage", "25.5").voltage(), None);
        assert_eq!(with("Battery voltage set-point", "14.2").voltage(), None);
        // the adapter's own reading comes first
        let mut l = with("Battery voltage", "12.4");
        l.meta.voltage = Some(12.7);
        assert_eq!(l.voltage(), Some(12.7));
    }

    #[test]
    fn a_written_backup_can_be_opened_again() {
        let root = std::env::temp_dir().join(format!("ddt4all-bk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("Car-Radio-X-2026_01_01-10_00_00");
        let meta = Meta {
            ecu: "Multimedia".into(),
            ecu_file: "ecus/Multimedia.json".into(),
            started: "2026-01-01 10:00:00".into(),
            source: "vehicle".into(),
            ..Default::default()
        };
        let rep = Report {
            summary: Summary {
                saved: 2,
                readable: 3,
                ..Default::default()
            },
            ..Report::default()
        };
        let mut v = BTreeMap::new();
        v.insert("Country".to_string(), Some("Hungary".to_string()));
        let results = vec![
            ReadResult {
                request: "Read country".into(),
                sent: "22 01 00".into(),
                reply: Some("62 01 00 05".into()),
                ok: true,
                status: "OK".into(),
                values: v,
            },
            ReadResult {
                request: "Read VIN".into(),
                sent: "22 F1 90".into(),
                reply: None,
                ok: false,
                status: "NRC 31".into(),
                values: BTreeMap::new(),
            },
        ];
        write_files(&folder, &meta, &rep, &Plan::default(), &results).unwrap();
        assert!(any(&root));
        let l = list(&root);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].meta.ecu, "Multimedia");
        assert_eq!(l[0].summary.saved, 2);
        let file = "ecus/Multimedia.json";
        assert!(covers(&l, file, "vehicle", "Car"));
        assert!(!covers(&l, file, "demo", "Car"));
        assert!(!covers(&l, "ecus/Other.json", "vehicle", "Car"));
        let mut other = l.clone();
        other[0].meta.vehicle = "Bus".into();
        assert!(!covers(&other, file, "vehicle", "Car"));
        other[0].meta.vehicle = "Car".into();
        assert!(covers(&other, file, "vehicle", "Car"));
        other[0].summary.saved = 0;
        assert!(!covers(&other, file, "vehicle", "Car"));
        let b = load(&folder).unwrap();
        assert_eq!(b.meta.ecu_file, "ecus/Multimedia.json");
        assert_eq!(
            b.values["Read country"]["Country"].as_deref(),
            Some("Hungary")
        );
        assert!(b.failed.contains("Read VIN"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn short_22_requests_are_left_out() {
        for ok in ["22 F1 90", "21 80", "1A 80", "19 02 FF"] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in ["22", "22 01", "22 F1", "11 40", "2E F1 90 00"] {
            assert!(!allowed(bad), "{bad}");
        }
        let json = br#"{"ecuname":"BCM","data":{"A":{"bitscount":8}},"requests":[
            {"name":"Reset","sentbytes":"2201","receivebyte_dataitems":{"A":{"firstbyte":1}}},
            {"name":"Read","sentbytes":"220100","receivebyte_dataitems":{"A":{"firstbyte":4}}}]}"#;
        let p = plan(&EcuFile::from_json(json).unwrap());
        assert_eq!(p.reads.len(), 1);
        assert_eq!(p.reads[0].request, "Read");
        assert_eq!(p.skipped.len(), 1);
        assert!(p.skipped[0].1.contains("shorter than 3 bytes"));
    }

    #[test]
    fn folder_names_have_no_dots_or_spaces() {
        let when =
            chrono::TimeZone::with_ymd_and_hms(&chrono::Local, 2026, 12, 13, 12, 32, 33).unwrap();
        assert_eq!(
            folder_name(&["Vehicle X", "Radio", "Radio 2.0 2.x"], &when),
            "Vehicle_X-Radio-Radio_2_0_2_x-2026_12_13-12_32_33"
        );
        assert_eq!(clean("  ÉCU / v1.2 "), "ÉCU_v1_2");
    }

    #[test]
    fn only_reads_are_allowed() {
        assert!(allowed("22 F1 90"));
        assert!(allowed("21 80"));
        assert!(allowed("19 02 FF"));
        for w in [
            "2E F1 90 00",
            "3B 80 00",
            "10 C0",
            "14 FF 00",
            "31 01",
            "11 01",
            "27 01",
        ] {
            assert!(!allowed(w), "{w} must not be sent by a backup");
        }
    }
}
