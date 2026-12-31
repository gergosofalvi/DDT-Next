//! Names of the CLIP folder for a control unit opened from `ecu.zip`.
//!
//! Both describe the same modules, one with the names of the engineers, the
//! other with those of the workshop. What they have in common is what goes over
//! the wire: fault numbers, and the place of a value in the reply to a request.
//!
//! Several control units of the folder often have the address of a module, and
//! a wrong one gives wrong names. The right one has nearly all of its faults and
//! values in the file and a diagnostic version the file is made for. Anything
//! less gives no names, and units that fit equally well must agree on a name.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use ddt_core::model::{EcuData, EcuFile, Endian};

use crate::db::{ClipDb, Unit};
use crate::docs::on_threads;
use crate::ecu::{Ecu, Kind};
use crate::hex_bytes;

/// What the folder says about a fault or a value.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Note {
    pub label: String,
    /// English name of a value, whatever the language
    pub original: String,
    /// number in the workshop manuals: "DF021", "PR013"
    pub code: String,
    pub unit: String,
    pub limits: Option<(f64, f64)>,
    /// what the values mean
    pub meanings: Vec<(String, String)>,
    pub help: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Names {
    /// numbers of the control units the names come from, the best first
    pub units: Vec<String>,
    /// by fault number
    pub faults: HashMap<u16, Note>,
    /// by the name of the data in the file
    pub values: HashMap<String, Note>,
}

/// Request, first byte, first bit (from the highest one), bits.
type Field = (Vec<u8>, usize, usize, usize);

/// Place of a value of the file, counted as in the folder.
fn place(d: &EcuData, first: i64, offset: i64, little: bool) -> Option<(usize, usize, usize)> {
    let byte = usize::try_from(first).ok()?.checked_sub(1)?;
    let bits = usize::try_from(d.bitscount).ok().filter(|b| *b > 0)?;
    let offset = usize::try_from(offset).ok()?;
    let bit = match little {
        false => offset,
        // counted from the lowest bit
        true if offset + bits <= 8 => 8 - offset - bits,
        true if offset == 0 && bits % 8 == 0 => 0,
        true => return None,
    };
    Some((byte + bit / 8, bit % 8, bits))
}

fn file_fields(f: &EcuFile) -> HashMap<Field, Vec<String>> {
    let mut out: HashMap<Field, Vec<String>> = HashMap::new();
    for r in f
        .requests
        .iter()
        .filter(|r| r.sendbyte_dataitems.is_empty())
    {
        let Some(q) = hex_bytes(&r.sentbytes).filter(|q| !q.is_empty()) else {
            continue;
        };
        for (name, item) in &r.dataitems {
            let little = match item.endian() {
                Endian::Little => true,
                Endian::Big => false,
                _ => Endian::from_db(&f.endianness) == Endian::Little,
            };
            let at = f
                .data
                .get(name)
                .and_then(|d| place(d, item.firstbyte, item.bitoffset, little));
            if let Some((byte, bit, bits)) = at {
                let e = out.entry((q.clone(), byte, bit, bits)).or_default();
                if !e.contains(name) {
                    e.push(name.clone());
                }
            }
        }
    }
    out
}

fn unit_fields(e: &Ecu) -> Vec<(Field, Note)> {
    let mut out = Vec::new();
    for (item, q) in &e.values {
        // values the folder itself keeps for the maker have only a number for a name
        let private = q
            .label
            .split_whitespace()
            .any(|w| matches!(w, "PRIVE" | "PRIVEE"));
        if q.label.is_empty()
            || private
            || !matches!(item.kind, Kind::Parameter | Kind::State | Kind::Ident)
        {
            continue;
        }
        // a value made of several parts has no single place
        let f = e.fields(item, None);
        let [(request, _, p, m)] = &f[..] else {
            continue;
        };
        out.push((
            (request.clone(), p.byte, p.bit, m.bits),
            Note {
                label: q.label.clone(),
                original: q.original.clone(),
                code: q.code.clone(),
                unit: q.unit.clone(),
                limits: q.limits,
                meanings: q.meanings.clone(),
                help: q.help.clone(),
            },
        ));
    }
    out
}

/// What one control unit has in common with the file.
struct Match {
    id: String,
    faults: HashMap<u16, Note>,
    values: HashMap<String, Note>,
    /// faults and places in common
    score: usize,
    /// its diagnostic version is one of the file
    version: bool,
}

/// Diagnostic version a control unit answers with.
fn version(u: &Unit) -> Option<u8> {
    u.idents.iter().find_map(|i| {
        let at = match i.request[..] {
            [0x21, 0x80] => 7,
            [0x22, 0xf1, 0xa0] => 3,
            _ => return None,
        };
        let b = i.bytes.iter().find(|b| b.0 == at && b.1 == 0xff);
        b.map(|b| b.2)
    })
}

/// Four of five in common, and not just a handful.
fn fits(common: usize, of: usize) -> bool {
    common >= 5 && common * 5 >= of * 4
}

fn compare(e: &Ecu, faults: &BTreeSet<u16>, fields: &HashMap<Field, Vec<String>>) -> Match {
    let all: BTreeSet<u16> = e.faults.values().filter_map(|f| f.dtc).collect();
    let mut found: HashMap<u16, Vec<Note>> = HashMap::new();
    for f in e.faults.values().filter(|f| !f.label.is_empty()) {
        if let Some(d) = f.dtc.filter(|d| faults.contains(d)) {
            found.entry(d).or_default().push(Note {
                label: f.label.clone(),
                code: f.code.clone(),
                help: f.help.clone(),
                ..Default::default()
            });
        }
    }
    let mut values: HashMap<String, Vec<Note>> = HashMap::new();
    let of_unit = unit_fields(e);
    let mut hits = 0;
    for (field, note) in &of_unit {
        if let Some(names) = fields.get(field) {
            hits += 1;
            for n in names {
                values.entry(n.clone()).or_default().push(note.clone());
            }
        }
    }
    let common = found.len();
    // other versions of a module use the same numbers and places for something else
    let faults_fit = fits(common, all.len().min(faults.len()));
    let values_fit = fits(hits, of_unit.len());
    Match {
        id: e.id.clone(),
        faults: agreed(if faults_fit { found } else { HashMap::new() }),
        values: agreed(if values_fit { values } else { HashMap::new() }),
        score: if faults_fit || values_fit {
            common + hits
        } else {
            0
        },
        version: false,
    }
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Only what has one name.
fn agreed<K: std::hash::Hash + Eq>(m: HashMap<K, Vec<Note>>) -> HashMap<K, Note> {
    m.into_iter()
        .filter_map(|(k, v)| {
            let one = v.iter().all(|n| same(&n.label, &v[0].label));
            v.into_iter().next().filter(|_| one).map(|n| (k, n))
        })
        .collect()
}

impl Names {
    /// Names for a file, from the control units at an address. None when it
    /// was stopped.
    pub fn find(db: &ClipDb, file: &EcuFile, address: &str, stop: &AtomicBool) -> Option<Self> {
        let units: Vec<&Arc<Unit>> = db
            .units()
            .filter(|u| u.address.eq_ignore_ascii_case(address.trim()) && db.complete(u))
            .collect();
        let faults: BTreeSet<u16> = file
            .devices
            .iter()
            .filter_map(|d| u16::try_from(d.dtc).ok())
            .filter(|d| *d != 0)
            .collect();
        let fields = file_fields(file);
        let versions: BTreeSet<u8> = file
            .autoidents
            .iter()
            .filter_map(|a| a.diagversion.trim().parse().ok())
            .collect();
        let found: Vec<OnceLock<Match>> = units.iter().map(|_| OnceLock::new()).collect();
        let whole = on_threads(units.len(), stop, |i| {
            if let Ok(e) = db.data(units[i]) {
                let mut m = compare(&e, &faults, &fields);
                m.version = version(units[i]).is_some_and(|v| versions.contains(&v));
                let _ = found[i].set(m);
            }
        });
        if !whole {
            return None;
        }
        let mut all: Vec<Match> = found
            .into_iter()
            .filter_map(OnceLock::into_inner)
            .filter(|m| m.score > 0)
            .collect();
        if all.iter().any(|m| m.version) {
            all.retain(|m| m.version);
        }
        all.sort_by(|a, b| b.score.cmp(&a.score).then(a.id.cmp(&b.id)));
        let best = all.first().map_or(0, |m| m.score);
        all.retain(|m| m.score * 10 >= best * 9);
        let mut out = Self {
            units: all.iter().map(|m| m.id.clone()).collect(),
            ..Self::default()
        };
        let (mut f, mut v) = (HashMap::new(), HashMap::new());
        for m in all {
            for (k, n) in m.faults {
                f.entry(k).or_insert_with(Vec::new).push(n);
            }
            for (k, n) in m.values {
                v.entry(k).or_insert_with(Vec::new).push(n);
            }
        }
        out.faults = agreed(f);
        out.values = agreed(v);
        Some(out)
    }

    pub fn is_empty(&self) -> bool {
        self.faults.is_empty() && self.values.is_empty()
    }
}
