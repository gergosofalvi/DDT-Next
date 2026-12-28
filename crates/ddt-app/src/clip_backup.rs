//! The backup CLIP mode makes of every control unit it opens: every value
//! the data can read, as shown and as the bytes the module sent.

use std::fmt::Write as _;
use std::path::Path;

use ddt_clip::ecu::{Ecu, Item, Kind};
use ddt_clip::eval::Replies;
use ddt_clip::faults::{Found, Presence};
use ddt_transport::hex_spaced;
use serde_json::json;

/// Facts at the top of the backup.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Meta {
    pub vehicle: String,
    pub unit: String,
    pub name: String,
    pub id: String,
    pub address: String,
    pub can: String,
    /// The module identified itself as this unit. If not, the bytes are
    /// right but the values may be wrong.
    pub identified: bool,
    pub voltage: Option<f32>,
    /// "vehicle" or "demo"
    pub source: String,
    pub started: String,
    pub finished: String,
    pub application: String,
}

/// What came out of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Count {
    pub values: usize,
    pub read: usize,
    pub off_limits: usize,
}

/// Everything the data can read from the module, in a fixed order.
pub fn items(e: &Ecu) -> Vec<Item> {
    let mut v: Vec<_> = e
        .values
        .values()
        .filter(|q| matches!(q.kind, Kind::Ident | Kind::Parameter | Kind::State))
        .map(|q| {
            let i = Item {
                kind: q.kind,
                name: q.name.clone(),
            };
            (q.kind != Kind::Ident, q.code.clone(), i)
        })
        .filter(|(_, _, i)| !e.requests(std::slice::from_ref(i), None).is_empty())
        .collect();
    v.sort_by(|a, b| (a.0, &a.1, &a.2.name).cmp(&(b.0, &b.1, &b.2.name)));
    v.into_iter().map(|(_, _, i)| i).collect()
}

/// Requests for the values stored with the faults.
pub fn fault_details(e: &Ecu, found: &[Found]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (f, d) in with_data(e, found) {
        for q in e.requests(&d.stored, Some(&f.dtc)) {
            if !out.contains(&q) {
                out.push(q);
            }
        }
    }
    out
}

fn with_data<'a>(
    e: &'a Ecu,
    found: &'a [Found],
) -> impl Iterator<Item = (&'a Found, &'a ddt_clip::ecu::Fault)> {
    found
        .iter()
        .filter(|f| matches!(f.presence, Presence::Present | Presence::Stored))
        .filter_map(|f| Some((f, e.faults.get(f.fault.as_ref()?)?)))
}

pub fn count(e: &Ecu, items: &[Item], replies: &Replies) -> Count {
    let mut c = Count {
        values: items.len(),
        ..Count::default()
    };
    for i in items {
        let r = e.reading(i, replies, None);
        c.read += usize::from(r.text.is_some());
        c.off_limits += usize::from(r.off_limits);
    }
    c
}

/// Write clip.json, values.csv and report.txt, and read the bytes back.
pub fn save(
    folder: &Path,
    meta: &Meta,
    e: &Ecu,
    asked: &[Vec<u8>],
    replies: &Replies,
    found: Option<&[Found]>,
) -> Result<(), String> {
    let requests: Vec<_> = asked
        .iter()
        .map(|q| json!({"sent": hex_spaced(q), "reply": replies.get(q).map(|r| hex_spaced(r))}))
        .collect();
    let mut csv = String::from("code;name;value\n");
    let mut text = format!(
        "{} – {}\n{}  {}  @{}  {}\n{} – {}\n",
        meta.vehicle,
        meta.name,
        meta.unit,
        meta.id,
        meta.address,
        meta.can,
        meta.started,
        meta.finished
    );
    if !meta.identified {
        text.push_str("\nThe module identified itself as another version: the values can be wrong, the bytes in clip.json are what it sent.\n");
    }
    let mut faults = Vec::new();
    match found {
        None => text.push_str("\nFault codes: could not be read\n"),
        Some(l) => {
            text.push_str("\nFault codes\n");
            for f in l.iter().filter(|f| f.presence != Presence::Ignored) {
                let d = f.fault.as_ref().and_then(|n| e.faults.get(n));
                let label = d.map(|d| d.label.as_str()).unwrap_or("?");
                let state = match f.presence {
                    Presence::Present => "present",
                    Presence::Stored => "stored",
                    _ => "unknown",
                };
                let _ = writeln!(text, "  {}  {state}  {label}  {}", f.number(), f.character);
                let stored: Vec<_> = d
                    .iter()
                    .flat_map(|d| &d.stored)
                    .filter_map(|i| {
                        let v = e.reading(i, replies, Some(&f.dtc)).text?;
                        let q = e.values.get(i)?;
                        let _ = writeln!(text, "      {}: {v}", q.label);
                        Some(json!({"name": q.label, "value": v}))
                    })
                    .collect();
                faults.push(json!({
                    "code": f.number(), "name": label, "state": state,
                    "kind": f.character, "status": f.status, "stored": stored,
                }));
            }
            if faults.is_empty() {
                text.push_str("  none\n");
            }
        }
    }
    text.push_str("\nValues\n");
    let mut values = Vec::new();
    for i in items(e) {
        let Some(q) = e.values.get(&i) else { continue };
        let v = e.reading(&i, replies, None).text;
        let shown = v.as_deref().unwrap_or("–");
        let _ = writeln!(text, "  {:8} {}: {shown}", q.code, q.label);
        let _ = writeln!(csv, "{};{};{}", cell(&q.code), cell(&q.label), cell(shown));
        values.push(json!({"code": q.code, "name": q.label, "value": v}));
    }
    let all = json!({
        "meta": meta, "requests": requests, "faults": faults,
        "faults_read": found.is_some(), "values": values,
    });
    let err = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(folder).map_err(err)?;
    let file = folder.join("clip.json");
    let bytes = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
    std::fs::write(&file, bytes).map_err(err)?;
    std::fs::write(folder.join("values.csv"), csv).map_err(err)?;
    std::fs::write(folder.join("report.txt"), text).map_err(err)?;
    // trust it only after reading it again
    let back = std::fs::read(&file).map_err(err)?;
    let back: serde_json::Value = serde_json::from_slice(&back).map_err(|e| e.to_string())?;
    if back != all {
        return Err("incomplete".into());
    }
    Ok(())
}

fn cell(s: &str) -> String {
    if s.contains([';', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}
