//! Simulated bus for demo mode. Answers the scan like DDT4All's simulation
//! mode (`ecu_scanner.py`), and every other read with a plain positive reply.
//! Write services never get here in read-only mode: the session blocks them.

use std::collections::BTreeMap;

use crate::parse_hex;
use crate::session::{CanSpeed, Transport, TransportError};

pub struct SimTransport {
    /// (tx, rx) CAN ids -> diagnostic address
    by_ids: BTreeMap<(String, String), String>,
    addr: String,
}

impl SimTransport {
    pub fn new(dnat: &BTreeMap<String, String>, snat: &BTreeMap<String, String>) -> Self {
        Self {
            by_ids: dnat
                .iter()
                .filter_map(|(a, tx)| {
                    let rx = snat.get(a)?;
                    Some(((tx.to_uppercase(), rx.to_uppercase()), a.clone()))
                })
                .collect(),
            addr: String::new(),
        }
    }

    fn answer(&self, req: &[u8]) -> Option<&'static str> {
        let a = self.addr.as_str();
        let hex: String = req.iter().map(|b| format!("{b:02X}")).collect();
        Some(match (hex.as_str(), a) {
            ("1003", "26" | "13" | "62" | "01" | "04") => "50 03",
            ("22F1A0", "26") => "62 F1 A0 08",
            ("22F1A0", "13") => "62 F1 A0 0D",
            ("22F1A0", "62" | "01" | "04") => "62 F1 A0 04",
            ("22F18A", "26") => "62 F1 8A 43 4F 4E 54 49 4E 45 4E 54 41 4C 20 41 55 54 4F 4D 4F 54 49 56 45 20 20 20 20",
            ("22F18A", "13") => "62 F1 8A 43 41 50",
            ("22F18A", "62") => "62 F1 8A 41 46 4B",
            ("22F18A", "01") => "62 F1 8A 43 41 53",
            ("22F18A", "04") => "62 F1 8A 56 69 73 74 65 6F 6E 5F 4E 61 6D 65 73 74 6F 76 6F 5F 30 39 36 20 20 20 20",
            ("22F194", "26") => "62 F1 94 31 34 32 36 20 20 20 20",
            ("22F194", "13") => "62 F1 94 32 32",
            ("22F194", "62") => "62 F1 94 31 30 30 30 30 30 30 20 20 FF FF",
            ("22F194", "01") => "62 F1 94 4E 33 32 52 41 46 30 30 30 31 31 00 00 00 00 00 00",
            ("22F194", "04") => "62 F1 94 56 30 36 30 32 F1 94 56 30 36",
            ("22F195", "26") => "62 F1 95 31 30 30 30 20 20 20 20 20 20 20 20 20 20 20 20 20",
            ("22F195", "13") => "62 F1 95 31 38 35 39 30 FF FF FF FF FF",
            ("22F195", "62") => "62 F1 95 30 35 30 31 30 30 30 32 31 37 30 30 FF FF FF FF FF",
            ("22F195", "01" | "04") => "62 F1 95 46 30 37 2F 34 6F 00 00 00 03",
            ("1003", _) => "7F 10 11",
            ("2180", "51") => "61 80 82 00 45 15 05 08 32 31 33 21 11 31 39 09 00 09 06 02 05 01 0D 8D 39 00",
            ("2180", "7A") => "61 80 82 00 44 66 27 44 32 31 33 82 00 38 71 38 00 A7 75 00 56 05 02 01 00 00",
            ("2180", _) => "7F 21 11",
            _ => return None,
        })
    }
}

impl Transport for SimTransport {
    fn describe(&self) -> String {
        "demo".into()
    }
    fn version(&self) -> String {
        "Demo (simulated ECUs)".into()
    }
    fn select_can(&mut self, tx: &str, rx: &str, _s: CanSpeed) -> Result<(), TransportError> {
        self.addr = self
            .by_ids
            .get(&(tx.to_uppercase(), rx.to_uppercase()))
            .cloned()
            .unwrap_or_default();
        Ok(())
    }
    fn exchange(&mut self, req: &[u8]) -> Result<Vec<u8>, TransportError> {
        if let Some(a) = self.answer(req) {
            return Ok(parse_hex(a).expect("static hex"));
        }
        // Generic positive answer: SID + 0x40 and the request parameters.
        let mut r = req.to_vec();
        r[0] = r[0].wrapping_add(0x40);
        Ok(r)
    }
    fn adapter_command(&mut self, _cmd: &str) -> Result<String, TransportError> {
        Ok("Demo".into())
    }
    fn close(&mut self) {}
}
