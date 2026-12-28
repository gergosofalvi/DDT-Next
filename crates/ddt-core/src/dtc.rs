//! Fault codes with the data of an ECU file.
//!
//! The replies themselves are standard: `59 02 mask` and four bytes for each
//! fault, or `57 n` / `58 n` and three bytes for each. What the ECU file adds
//! are the names of the parts and of the failure types, and the meaning of
//! the status bits of older modules.

use crate::codec;
use crate::model::{EcuFile, EcuRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DtcState {
    /// the fault is there now
    Present,
    /// it was there and is stored
    Stored,
    /// reported, but only because its test has not run yet or the like
    Inactive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dtc {
    /// two bytes: the part
    pub code: u16,
    /// failure type of the newer modules
    pub kind: Option<u8>,
    pub status: u8,
    pub state: DtcState,
    /// name of the part, "" when the file does not know it
    pub device: String,
    /// text of the failure type
    pub failure: String,
    /// status bits that are set, by name
    pub flags: Vec<String>,
}

impl Dtc {
    /// "9595" or "9595-93"
    pub fn number(&self) -> String {
        match self.kind {
            Some(k) => format!("{:04X}-{k:02X}", self.code),
            None => format!("{:04X}", self.code),
        }
    }

    /// The code as generic scan tools show it ("P0120").
    pub fn obd(&self) -> String {
        let letter = ["P", "C", "B", "U"][usize::from(self.code >> 14)];
        format!("{letter}{:04X}", self.code & 0x3FFF)
    }
}

fn bytes(req: &EcuRequest) -> Option<Vec<u8>> {
    req.formatted_sentbytes()
        .iter()
        .map(|b| u8::from_str_radix(b, 16).ok())
        .collect()
}

/// The request that reads the fault codes: its name and its bytes.
pub fn read_request(file: &EcuFile) -> Option<(String, Vec<u8>)> {
    const OTHER: [&str; 7] = [
        "snapshot",
        "extended",
        "supported",
        "numberof",
        "faultdetection",
        "identification",
        "suivant", // the second page of a long list
    ];
    let mut best: Option<(i32, &str, Vec<u8>)> = None;
    for r in &file.requests {
        let Some(mut b) = bytes(r) else { continue };
        let name = r.name.to_lowercase();
        if OTHER.iter().any(|x| name.contains(x)) {
            continue;
        }
        let mut score = match b[..] {
            // all status bits, then as many as possible
            [0x19, 0x02, mask] => {
                if mask == 0 {
                    // to be filled in by the user: ask for all of them
                    b[2] = 0xFF;
                    10
                } else {
                    20 + mask.count_ones() as i32
                }
            }
            [0x17, 0xFF, 0x00] => 9,
            [0x17, _, _] => 5,
            [0x18, _, _, _] => 4,
            _ => continue,
        };
        if matches!(
            r.name.as_str(),
            "ReadDTCInformation.ReportDTC" | "ReadDTC" | "ReadStatusOfDTC"
        ) {
            score += 40;
        }
        if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
            best = Some((score, &r.name, b));
        }
    }
    best.map(|(_, n, b)| (n.to_string(), b))
}

/// The request that clears all fault codes. Requests that clear one group
/// only are not offered.
pub fn clear_request(file: &EcuFile) -> Option<(String, Vec<u8>)> {
    let rank = |b: &[u8]| match b {
        [0x14, 0xFF, 0xFF, 0xFF] => 0,
        [0x14, 0xFF, 0x00] => 1,
        [0x14, 0xFF, 0xFF] => 2,
        [0x14, 0x00, 0x00, 0x00] => 3,
        [0x14, 0x00, 0x00] => 4,
        _ => 9,
    };
    file.requests
        .iter()
        .filter_map(|r| Some((r.name.clone(), bytes(r)?)))
        .filter(|(_, b)| rank(b) < 9)
        .min_by_key(|(_, b)| rank(b))
}

const UDS_BITS: [&str; 8] = [
    "testFailed",
    "testFailedThisOperationCycle",
    "pendingDTC",
    "confirmedDTC",
    "testNotCompletedSinceLastClear",
    "testFailedSinceLastClear",
    "testNotCompletedThisOperationCycle",
    "warningIndicatorRequested",
];

/// Faults of a reply to [`read_request`]. `Err` when it is not one: that is
/// not the same as "no faults".
pub fn decode(file: &EcuFile, request: &str, reply: &[u8]) -> Result<Vec<Dtc>, String> {
    let hex = |b: &[u8]| {
        b.iter()
            .map(|x| format!("{x:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (head, size, count) = match reply {
        [0x59, 0x02, _, ..] => (3, 4, usize::MAX),
        [0x57 | 0x58, n, ..] => (2, 3, usize::from(*n)),
        [] => return Err("no answer".into()),
        r => return Err(hex(r)),
    };
    let req = file.request(request);
    let mut out: Vec<Dtc> = Vec::new();
    for rec in reply[head..].chunks_exact(size).take(count) {
        let code = u16::from_be_bytes([rec[0], rec[1]]);
        if code == 0 {
            continue;
        }
        // the data items describe the first fault of the list
        let mut one = reply[..head].to_vec();
        one.extend(rec);
        let one = hex(&one);
        let label = |name: &str| -> Option<String> {
            let item = req?.dataitems.get(name)?;
            let data = file.data.get(name)?;
            let raw = codec::get_hex_value(data, &one, item, file.endian())?;
            let v = i128::from_str_radix(&raw.replace(' ', ""), 16).ok()?;
            Some(data.list_label(v)?.trim().to_string())
        };
        let status = rec[size - 1];
        let kind = (size == 4).then(|| rec[2]);
        let device = file
            .devices
            .iter()
            .find(|d| d.dtc == i64::from(code))
            .map(|d| d.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| {
                ["DTCDeviceIdentifier", "FirstDTC", "DTC1", "DTC 1"]
                    .iter()
                    .find_map(|n| label(n))
            })
            .unwrap_or_default();
        let (state, flags) = if size == 4 {
            let state = if status & 0x01 != 0 {
                DtcState::Present
            } else if status & 0x2C != 0 {
                DtcState::Stored
            } else {
                DtcState::Inactive
            };
            let flags = (0..8)
                .filter(|b| status >> b & 1 == 1)
                .map(|b| UDS_BITS[b].to_string())
                .collect();
            (state, flags)
        } else {
            old_status(file, req, &one)
        };
        let failure = ["DTCFailureType", "Standard Fault", "Type Of Fault"]
            .iter()
            .find_map(|n| label(n))
            .unwrap_or_default();
        let d = Dtc {
            code,
            kind,
            status,
            state,
            device,
            failure,
            flags,
        };
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out.sort_by_key(|d| d.state);
    Ok(out)
}

/// Status of an older module: the bits have names in the ECU file only.
fn old_status(file: &EcuFile, req: Option<&EcuRequest>, one: &str) -> (DtcState, Vec<String>) {
    let mut flags = Vec::new();
    let (mut present, mut stored, mut known) = (false, false, false);
    for (name, item) in req.iter().flat_map(|r| &r.dataitems) {
        let Some(data) = file.data.get(name) else {
            continue;
        };
        // one bit in the status byte of the first fault
        if item.firstbyte != 5 || data.bitscount != 1 {
            continue;
        }
        let n = name.to_lowercase();
        let now = ["current", "présent", "present"]
            .iter()
            .any(|x| n.contains(x));
        let was = ["histor", "mémoris", "memoris", "fugitif", "stored"]
            .iter()
            .any(|x| n.contains(x));
        known |= now || was;
        let set = codec::get_hex_value(data, one, item, file.endian())
            .is_some_and(|v| v.bytes().any(|b| (b'1'..=b'9').contains(&b)));
        if set {
            present |= now;
            stored |= was;
            flags.push(name.clone());
        }
    }
    let state = match (present, stored, known) {
        (true, _, _) => DtcState::Present,
        // a listed fault without a known status is a stored one
        (_, true, _) | (_, _, false) => DtcState::Stored,
        _ => DtcState::Inactive,
    };
    (state, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(json: &str) -> EcuFile {
        EcuFile::from_json(json.as_bytes()).unwrap()
    }

    fn uds() -> EcuFile {
        file(
            r#"{"devices":[{"name":"Lamp","dtc":38293,"dtctype":2}],
            "requests":[
              {"name":"ReadDTCInformation.ReportSnapshot","sentbytes":"1902FF"},
              {"name":"ReadDTCInformation.ReportDTC","sentbytes":"1902AF","shiftbytescount":4,
               "receivebyte_dataitems":{"DTCFailureType":{"firstbyte":6},"StatusOfDTC":{"firstbyte":7},"DTCDeviceIdentifier":{"firstbyte":4}}},
              {"name":"Clear.One","sentbytes":"140001"},
              {"name":"Clear.All","sentbytes":"14FFFFFF"}],
            "data":{"DTCFailureType":{"bitscount":8,"lists":{"147":"open"}},"StatusOfDTC":{"bitscount":8},
              "DTCDeviceIdentifier":{"bitscount":16,"bytescount":2,"lists":{"4660":"Pump"}}}}"#,
        )
    }

    #[test]
    fn newer_modules() {
        let f = uds();
        let (name, sent) = read_request(&f).unwrap();
        assert_eq!(sent, [0x19, 0x02, 0xAF]);
        assert_eq!(clear_request(&f).unwrap().1, [0x14, 0xFF, 0xFF, 0xFF]);
        let r = [
            0x59, 0x02, 0xFF, 0x12, 0x34, 0x01, 0x50, 0x95, 0x95, 0x93, 0x09, 0x95, 0x95, 0x11,
            0x08,
        ];
        let l = decode(&f, &name, &r).unwrap();
        assert_eq!(l.len(), 3);
        assert_eq!(
            (l[0].number().as_str(), l[0].state),
            ("9595-93", DtcState::Present)
        );
        assert_eq!(
            (l[0].device.as_str(), l[0].failure.as_str()),
            ("Lamp", "open")
        );
        assert_eq!(l[0].flags, ["testFailed", "confirmedDTC"]);
        assert_eq!((l[1].state, l[1].failure.as_str()), (DtcState::Stored, ""));
        assert_eq!(
            (l[2].state, l[2].device.as_str()),
            (DtcState::Inactive, "Pump")
        );
        assert_eq!(l[0].obd(), "B1595");
        assert_eq!(decode(&f, &name, &[0x59, 0x02, 0xFF]).unwrap(), []);
        assert!(decode(&f, &name, &[0x7F, 0x19, 0x31]).is_err());
        assert!(decode(&f, &name, &[]).is_err());
    }

    #[test]
    fn older_modules() {
        let f = file(
            r#"{"requests":[{"name":"ReadDTC","sentbytes":"17FF00","receivebyte_dataitems":{
              "FirstDTC":{"firstbyte":3},"Current Failure":{"firstbyte":5,"bitoffset":2},
              "Historical Failure":{"firstbyte":5,"bitoffset":1}}},
              {"name":"c","sentbytes":"140003"}],
             "data":{"FirstDTC":{"bitscount":16,"bytescount":2,"lists":{"37":"Sensor"}},
              "Current Failure":{"bitscount":1},"Historical Failure":{"bitscount":1}}}"#,
        );
        let (name, _) = read_request(&f).unwrap();
        // two faults, the rest is filling
        let r = [0x57, 2, 0, 0x25, 0x20, 0, 0x26, 0x40, 0xAA, 0xAA, 0xAA];
        let l = decode(&f, &name, &r).unwrap();
        let see: Vec<_> = l.iter().map(|d| (d.number(), d.state)).collect();
        assert_eq!(
            see,
            [
                ("0025".to_string(), DtcState::Present),
                ("0026".to_string(), DtcState::Stored)
            ]
        );
        assert_eq!(l[0].device, "Sensor");
        assert_eq!(l[0].flags, ["Current Failure"]);
        // clears one group only: not offered
        assert_eq!(clear_request(&f), None);
    }
}
