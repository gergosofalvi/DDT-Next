//! What a module noted about a fault: mileage, how often it came, and the
//! values at that moment.
//!
//! Newer modules answer `19 06` with counters and `19 04` with values. The ECU
//! file defines both requests with an empty fault number; only that number is
//! filled in here. The values of `19 04` are not described there, but each one
//! comes with the identifier under which the module also gives it on its own,
//! and that one is in the file.

use std::collections::{BTreeMap, HashMap};

use crate::dtc::Dtc;
use crate::model::{EcuFile, EcuRequest};

/// Requests sent for one fault at most.
const MOST: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// name of the request in the file
    pub request: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Noted {
    /// name of the data in the file, "" for bytes it does not describe
    pub data: String,
    pub value: String,
    pub unit: String,
    /// number of the snapshot it belongs to; None: about the fault itself
    pub snapshot: Option<u8>,
}

fn sent(r: &EcuRequest) -> Option<Vec<u8>> {
    r.formatted_sentbytes()
        .iter()
        .map(|b| u8::from_str_radix(b.trim(), 16).ok())
        .collect()
}

fn hex(b: &[u8]) -> String {
    let l: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
    l.join(" ")
}

/// The requests for the notes about a fault, none for older modules.
pub fn requests(file: &EcuFile, fault: &Dtc) -> Vec<Ask> {
    let Some(kind) = fault.kind else {
        return Vec::new();
    };
    // by service and record number, the first of each
    let mut all: BTreeMap<(u8, u8), &str> = BTreeMap::new();
    for r in &file.requests {
        if let Some([0x19, sub @ (0x04 | 0x06), 0, 0, 0, record]) = sent(r).as_deref() {
            all.entry((*sub, *record)).or_insert(&r.name);
        }
    }
    // "all records" (FF) is one answer for the snapshots; the counters share
    // their place in it, so they are asked one by one when that is possible
    let every = all.contains_key(&(4, 0xFF));
    let single = all.keys().any(|k| k.0 == 6 && k.1 != 0xFF);
    let [high, low] = fault.code.to_be_bytes();
    let mut out: Vec<Ask> = all
        .into_iter()
        .filter(|((sub, record), _)| match sub {
            4 => !every || *record == 0xFF,
            _ => !single || *record != 0xFF,
        })
        .map(|((sub, record), name)| Ask {
            request: name.to_string(),
            bytes: vec![0x19, sub, high, low, kind, record],
        })
        .collect();
    // the counters first
    out.sort_by_key(|a| std::cmp::Reverse(a.bytes[1]));
    out.truncate(MOST);
    out
}

/// What an answer says. Empty when the module has noted nothing.
pub fn decode(file: &EcuFile, ask: &Ask, reply: &[u8]) -> Result<Vec<Noted>, String> {
    match reply {
        [] => Err("no answer".into()),
        [0x59, sub, fault @ .., _] if fault.len() >= 3 && *sub == ask.bytes[1] => {
            if reply[2..5] != ask.bytes[2..5] {
                return Err(hex(reply));
            }
            let body = &reply[6..];
            Ok(match (body.len() < 2, sub) {
                (true, _) => Vec::new(),
                (_, 4) => snapshots(file, body),
                _ => counters(file, ask, reply),
            })
        }
        r => Err(hex(r)),
    }
}

fn counters(file: &EcuFile, ask: &Ask, reply: &[u8]) -> Vec<Noted> {
    let text = hex(reply);
    let mut out = Vec::new();
    let mut places = Vec::new();
    for (name, item) in file.request(&ask.request).iter().flat_map(|r| &r.dataitems) {
        // the number of the fault, its status and the record number
        if item.firstbyte < 8 {
            continue;
        }
        let Some(d) = file.data.get(name) else {
            continue;
        };
        if let Some(value) = d.display_value(&text, item, file.endian()) {
            places.push((item.firstbyte, item.bitoffset));
            out.push(Noted {
                data: name.clone(),
                value,
                unit: d.unit.clone(),
                snapshot: None,
            });
        }
    }
    places.sort_unstable();
    let clash = places.windows(2).any(|p| p[0] == p[1]);
    if clash || out.is_empty() {
        // several records in one answer, or nothing said about it
        return vec![Noted {
            data: String::new(),
            value: hex(&reply[6..]),
            unit: String::new(),
            snapshot: None,
        }];
    }
    out
}

/// Lengths a value can have, the most likely one first.
fn lengths(file: &EcuFile, r: &EcuRequest) -> Vec<usize> {
    let of_data = r.dataitems.iter().filter_map(|(name, item)| {
        let d = file.data.get(name)?;
        let bits = if d.bytesascii && d.bytescount > 0 {
            d.bytescount * 8
        } else {
            d.bitscount
        };
        usize::try_from(item.firstbyte - 1 + (item.bitoffset + bits + 7) / 8).ok()
    });
    let mut out = Vec::new();
    for n in [
        of_data.max().unwrap_or(0),
        usize::try_from(r.minbytes).unwrap_or(0),
        r.replybytes.replace(' ', "").len() / 2,
    ] {
        if n > 3 && !out.contains(&(n - 3)) {
            out.push(n - 3);
        }
    }
    out
}

/// One value of a snapshot: where it starts and how long it is.
type Part = (u16, usize, usize);

/// Split `body` from `at` on. `left` values are still to come in this
/// snapshot, 0: the next snapshot starts. Only a split that uses up the whole
/// answer is right.
fn split(
    body: &[u8],
    at: usize,
    left: u8,
    record: u8,
    sizes: &HashMap<u16, (&EcuRequest, Vec<usize>)>,
    out: &mut Vec<(u8, Part)>,
) -> bool {
    if left == 0 {
        return match body.get(at..) {
            Some([]) => true,
            Some([record, n, ..]) if *n > 0 => split(body, at + 2, *n, *record, sizes, out),
            _ => false,
        };
    }
    let Some([a, b, ..]) = body.get(at..) else {
        return false;
    };
    let id = u16::from_be_bytes([*a, *b]);
    let Some((_, lengths)) = sizes.get(&id) else {
        return false;
    };
    for n in lengths {
        if at + 2 + n > body.len() {
            continue;
        }
        out.push((record, (id, at + 2, *n)));
        if split(body, at + 2 + n, left - 1, record, sizes, out) {
            return true;
        }
        out.pop();
    }
    false
}

fn snapshots(file: &EcuFile, body: &[u8]) -> Vec<Noted> {
    let mut sizes = HashMap::new();
    for r in &file.requests {
        if let Some([0x22, a, b]) = sent(r).as_deref() {
            let n = lengths(file, r);
            if !n.is_empty() {
                sizes.entry(u16::from_be_bytes([*a, *b])).or_insert((r, n));
            }
        }
    }
    let mut parts = Vec::new();
    if !split(body, 0, 0, 0, &sizes, &mut parts) {
        return vec![Noted {
            data: String::new(),
            value: hex(body),
            unit: String::new(),
            snapshot: Some(body[0]),
        }];
    }
    let mut out = Vec::new();
    for (record, (id, from, n)) in parts {
        let mut one = vec![0x62, (id >> 8) as u8, id as u8];
        one.extend(&body[from..from + n]);
        let one = hex(&one);
        let before = out.len();
        for (name, item) in &sizes[&id].0.dataitems {
            let Some(d) = file.data.get(name) else {
                continue;
            };
            if let Some(value) = d.display_value(&one, item, file.endian()) {
                out.push(Noted {
                    data: name.clone(),
                    value,
                    unit: d.unit.clone(),
                    snapshot: Some(record),
                });
            }
        }
        if out.len() == before {
            out.push(Noted {
                data: String::new(),
                value: format!("{id:04X}: {}", hex(&body[from..from + n])),
                unit: String::new(),
                snapshot: Some(record),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dtc::DtcState;

    fn file() -> EcuFile {
        EcuFile::from_json(
            br#"{"requests":[
              {"name":"Ext.All","sentbytes":"1906000000FF","receivebyte_dataitems":{"Km":{"firstbyte":8},"Times":{"firstbyte":8}}},
              {"name":"Ext.Km","sentbytes":"190600000080","receivebyte_dataitems":{"Km":{"firstbyte":8},"DTC":{"firstbyte":3}}},
              {"name":"Ext.Times","sentbytes":"190600000082","receivebyte_dataitems":{"Times":{"firstbyte":8}}},
              {"name":"Ext.Fixed","sentbytes":"190612340081"},
              {"name":"Snap","sentbytes":"1904000000FF"},
              {"name":"Speed","sentbytes":"222001","receivebyte_dataitems":{"Speed":{"firstbyte":4}}},
              {"name":"Mode","sentbytes":"222002","minbytes":5,"receivebyte_dataitems":{"Mode":{"firstbyte":4}}},
              {"name":"Write","sentbytes":"2E200200"}],
             "data":{"Km":{"bitscount":24,"bytescount":3,"scaled":true,"step":1,"divideby":1,"unit":"km"},
              "DTC":{"bitscount":24,"bytescount":3},"Times":{"bitscount":8,"bytescount":1,"scaled":true,"step":1,"divideby":1},
              "Speed":{"bitscount":16,"bytescount":2,"scaled":true,"step":1,"divideby":10,"unit":"km/h"},
              "Mode":{"bitscount":8,"bytescount":1,"lists":{"2":"driving"}}}}"#,
        )
        .unwrap()
    }

    fn fault(kind: Option<u8>) -> Dtc {
        Dtc {
            code: 0x9595,
            kind,
            status: 9,
            state: DtcState::Present,
            device: String::new(),
            failure: String::new(),
            flags: Vec::new(),
        }
    }

    fn see(l: &[Noted]) -> Vec<(&str, &str, Option<u8>)> {
        l.iter()
            .map(|n| (n.data.as_str(), n.value.as_str(), n.snapshot))
            .collect()
    }

    #[test]
    fn only_reads_with_the_number_of_the_fault() {
        let l = requests(&file(), &fault(Some(0x13)));
        let sent: Vec<_> = l.iter().map(|a| a.bytes.clone()).collect();
        assert_eq!(
            sent,
            [
                vec![0x19, 0x06, 0x95, 0x95, 0x13, 0x80],
                vec![0x19, 0x06, 0x95, 0x95, 0x13, 0x82],
                vec![0x19, 0x04, 0x95, 0x95, 0x13, 0xFF],
            ]
        );
        assert!(requests(&file(), &fault(None)).is_empty());
    }

    #[test]
    fn mileage_and_counters() {
        let f = file();
        let l = requests(&f, &fault(Some(0x13)));
        let r = [0x59, 0x06, 0x95, 0x95, 0x13, 0x09, 0x80, 0x01, 0x00, 0x00];
        let n = decode(&f, &l[0], &r).unwrap();
        assert_eq!(see(&n), [("Km", "65536", None)]);
        assert_eq!(n[0].unit, "km");
        // nothing noted, another fault, a refusal
        assert_eq!(decode(&f, &l[0], &r[..6]).unwrap(), []);
        let mut other = r;
        other[3] = 0;
        assert!(decode(&f, &l[0], &other).is_err());
        assert!(decode(&f, &l[0], &[0x7F, 0x19, 0x31]).is_err());
        assert!(decode(&f, &l[0], &[]).is_err());
        // two counters in one place: the bytes, not a guess
        let all = Ask {
            request: "Ext.All".into(),
            bytes: vec![0x19, 0x06, 0x95, 0x95, 0x13, 0xFF],
        };
        let n = decode(&f, &all, &r).unwrap();
        assert_eq!(see(&n), [("", "80 01 00 00", None)]);
    }

    #[test]
    fn values_at_that_moment() {
        let f = file();
        let ask = requests(&f, &fault(Some(0x13))).pop().unwrap();
        let head = [0x59, 0x04, 0x95, 0x95, 0x13, 0x09];
        // "Mode" has two bytes here, one more than its data needs
        let body = [
            1, 2, 0x20, 0x01, 0x01, 0xF4, 0x20, 0x02, 0x02, 0x00, 2, 1, 0x20, 0x01, 0x00, 0x0A,
        ];
        let n = decode(&f, &ask, &[&head[..], &body].concat()).unwrap();
        assert_eq!(
            see(&n),
            [
                ("Speed", "50", Some(1)),
                ("Mode", "driving", Some(1)),
                ("Speed", "1", Some(2))
            ]
        );
        // an identifier the file does not have
        let n = decode(&f, &ask, &[&head[..], &[1, 1, 0x30, 0x00, 5]].concat()).unwrap();
        assert_eq!(see(&n), [("", "01 01 30 00 05", Some(1))]);
        assert_eq!(decode(&f, &ask, &head).unwrap(), []);
    }
}
