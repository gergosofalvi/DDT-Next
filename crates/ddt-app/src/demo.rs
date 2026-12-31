//! Demo ECU: plausible replies for every request, and simulated writes.
//!
//! Nothing here talks to an adapter. Replies are built from the ECU file:
//! every data item of a reply gets a value that fits its definition (a list
//! entry, a number inside its range, ASCII text), stable between reads, so
//! screens, the Data tab and backups can be tried without a car. Values
//! written in demo mode are remembered and read back; now and then a write
//! is refused with a negative response, as a real ECU may do.

use std::collections::HashMap;

use ddt_core::{EcuData, EcuFile, EcuRequest};

/// Battery voltage shown in demo mode: a healthy battery at rest.
pub const VOLTAGE: f32 = 12.6;

/// Stable small hash (FNV-1a), so a value stays the same between reads.
fn hash(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn compact(hex: &str) -> String {
    let c = hex.chars().filter(|c| !c.is_whitespace());
    c.collect::<String>().to_uppercase()
}

/// A value for `data`, in the form `codec::set_value` takes.
fn plausible(ecu: &str, data: &EcuData) -> Option<String> {
    let h = hash(&[ecu, &data.name]);
    if !data.lists.is_empty() {
        let (key, _) = &data.lists[(h % data.lists.len() as u64) as usize];
        if *key < 0 {
            return None;
        }
        return Some(if data.scaled {
            key.to_string()
        } else {
            format!("{key:X}")
        });
    }
    if data.bytesascii {
        let n = data.bytescount.max(0) as usize;
        let up = data.name.to_uppercase();
        let base = if up.contains("VIN") {
            "VF1RFB00X61234567".to_string()
        } else if up.contains("PART") || up.contains("REF") || up.contains("PIECE") {
            format!("28{:08}", h % 100_000_000)
        } else {
            format!("DEMO{:06}", h % 1_000_000)
        };
        return Some(base.chars().take(n).collect());
    }
    let bits = data.bitscount.clamp(1, 64) as u32;
    let max = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    if data.scaled {
        // somewhere in the middle of the range: no alarming extremes
        let frac = 0.2 + 0.6 * ((h >> 8) % 1000) as f64 / 1000.0;
        let raw = (max as f64 * frac).floor();
        if data.step == 0.0 || data.divideby == 0.0 {
            return None;
        }
        let phys = (raw * data.step + data.offset) / data.divideby;
        if phys < 0.0 {
            // set_value cannot encode negative raw values; keep raw small
            return Some(format!("{}", (data.offset / data.divideby).max(0.0)));
        }
        return Some(format!("{phys}"));
    }
    let raw = if bits <= 1 { h & 1 } else { h & max };
    Some(format!("{raw:X}"))
}

/// Demo ECU memory: values written in this session, per ECU file.
#[derive(Default)]
pub struct DemoEcu {
    written: HashMap<(String, String), String>,
    /// whole answers put back by a restore: (ECU, request bytes) -> reply
    restored: HashMap<(String, String), String>,
    rng: u64,
    /// ECUs whose fault codes were cleared
    cleared: std::collections::HashSet<String>,
}

impl DemoEcu {
    fn roll(&mut self) -> u64 {
        if self.rng == 0 {
            self.rng = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0x2545_f491)
                | 1;
        }
        // xorshift64
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    /// Answer a request of a job (fault codes, restore) like a module would.
    pub fn exchange(&mut self, ecu: &str, file: &EcuFile, q: &[u8]) -> Result<Vec<u8>, String> {
        let hex = |b: &[u8]| ddt_transport::hex_spaced(b);
        let head = match q {
            [0x19, 0x04 | 0x06, ..] if q.len() == 6 => return Ok(self.noted(ecu, file, q)),
            [0x17..=0x19, ..] => return Ok(self.faults(ecu, file, q)),
            [0x14, ..] => {
                self.cleared.insert(ecu.into());
                return Ok(vec![0x54]);
            }
            [0x2E, _, _, _, ..] => 3,
            [0x3B, _, _, ..] => 2,
            _ => {
                let same = |r: &&EcuRequest| compact(&r.sentbytes) == compact(&hex(q));
                let r = file.requests.iter().find(same).ok_or("no answer")?;
                return ddt_transport::parse_hex(&self.reply(ecu, file, r))
                    .ok_or_else(|| "no answer".into());
            }
        };
        let mut read = q[..head].to_vec();
        read[0] = if head == 3 { 0x22 } else { 0x21 };
        let mut now = self.exchange(ecu, file, &read)?;
        if now.len() < q.len() {
            return Ok(vec![0x7F, q[0], 0x13]);
        }
        now[head..q.len()].copy_from_slice(&q[head..]);
        self.restored
            .insert((ecu.into(), compact(&hex(&read))), hex(&now));
        let mut ok = q[..head].to_vec();
        ok[0] += 0x40;
        Ok(ok)
    }

    /// Two or three faults the file knows.
    fn faults(&self, ecu: &str, file: &EcuFile, q: &[u8]) -> Vec<u8> {
        let mut codes: Vec<u16> = file
            .devices
            .iter()
            .filter_map(|d| u16::try_from(d.dtc).ok())
            .filter(|c| *c != 0)
            .collect();
        if codes.is_empty() {
            codes = vec![0x0120, 0x9560, 0xC121];
        }
        let h = hash(&[ecu, "faults"]) as usize;
        let picks = (0..3usize).map(|i| codes[(h + i * 7) % codes.len()]);
        let on = !self.cleared.contains(ecu);
        let l = picks.zip([(0x11, 0x09), (0x13, 0x08), (0x00, 0x50)]);
        if q[0] == 0x19 {
            let mut out = vec![0x59, 0x02, 0xFF];
            for (c, (kind, status)) in l.filter(|_| on) {
                out.extend([(c >> 8) as u8, c as u8, kind, status]);
            }
            return out;
        }
        let l: Vec<_> = l.filter(|_| on).take(2).collect();
        let mut out = vec![q[0] + 0x40, l.len() as u8];
        for (c, _) in l {
            out.extend([(c >> 8) as u8, c as u8, 0xC0]);
        }
        out
    }

    /// Counters of a fault, or two of the values the module has as if they
    /// had been noted with it.
    fn noted(&self, ecu: &str, file: &EcuFile, q: &[u8]) -> Vec<u8> {
        let mut out = vec![0x59];
        out.extend(&q[1..5]);
        out.push(0x09);
        if q[1] == 0x06 {
            let h = hash(&[ecu, &format!("{q:?}")]);
            out.push(q[5]);
            // as long as the counter is
            let r = file.requests.iter().find(|r| {
                let b = compact(&r.sentbytes);
                b.starts_with("1906000000") && b.ends_with(&format!("{:02X}", q[5]))
            });
            let of = |r: &EcuRequest| {
                let l = r.dataitems.iter().filter(|(_, i)| i.firstbyte >= 8);
                l.filter_map(|(n, _)| Some(file.data.get(n)?.bitscount))
                    .max()
            };
            let bytes = (r.and_then(of).unwrap_or(8).max(1) + 7) / 8;
            // a small number in the last two bytes
            for left in (0..bytes).rev() {
                out.push(match left {
                    0 => 1 + (h % 40) as u8,
                    1 if bytes > 2 => (h >> 8) as u8,
                    _ => 0,
                });
            }
            return out;
        }
        let reads = file.requests.iter().filter(|r| {
            let b = compact(&r.sentbytes);
            b.len() == 6 && b.starts_with("22") && !b.starts_with("22F1") && !r.dataitems.is_empty()
        });
        let values: Vec<Vec<u8>> = reads
            .take(3)
            .filter_map(|r| ddt_transport::parse_hex(&self.reply(ecu, file, r)))
            .filter(|b| b.len() > 3)
            .collect();
        if !values.is_empty() {
            out.extend([0x01, values.len() as u8]);
            values.iter().for_each(|v| out.extend(&v[1..]));
        }
        out
    }

    /// Reply of a read request, as spaced hex.
    pub fn reply(&self, ecu: &str, file: &EcuFile, req: &EcuRequest) -> String {
        if let Some(r) = self.restored.get(&(ecu.into(), compact(&req.sentbytes))) {
            return r.clone();
        }
        // with or without spaces, as the file has it
        let mut frame: Vec<String> = ddt_transport::parse_hex(&req.replybytes)
            .unwrap_or_default()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        // long enough for every item
        let need = req
            .dataitems
            .iter()
            .filter_map(|(k, it)| {
                let d = file.data.get(k)?;
                let bytes = if d.bytesascii {
                    d.bytescount.max(1)
                } else {
                    (it.bitoffset + d.bitscount.max(1) + 7) / 8
                };
                Some((it.firstbyte - 1 + bytes).max(0) as usize)
            })
            .max()
            .unwrap_or(0);
        while frame.len() < need {
            frame.push("00".into());
        }
        // a positive response to the request's service, echoing its
        // identifier (22 F1 90 -> 62 F1 90 ...); data items may overwrite it
        let sent = req.formatted_sentbytes();
        if let (Some(first), Some(Ok(sid))) = (
            frame.first_mut(),
            sent.first().map(|b| u8::from_str_radix(b, 16)),
        ) {
            *first = format!("{:02X}", sid.wrapping_add(0x40));
            for (i, b) in sent.iter().enumerate().skip(1).take(2) {
                if i < frame.len() {
                    frame[i] = b.to_uppercase();
                }
            }
        }
        let endian = file.endian();
        for (k, item) in &req.dataitems {
            let Some(d) = file.data.get(k) else { continue };
            let value = match self.written.get(&(ecu.to_string(), k.clone())) {
                Some(v) => Some(match d.item_value(v) {
                    Some(n) if !d.scaled => format!("{n:X}"),
                    Some(n) => n.to_string(),
                    None => v.clone(),
                }),
                None => plausible(ecu, d),
            };
            if let Some(v) = value {
                let mut copy = frame.clone();
                if ddt_core::codec::set_value(d, &v, &mut copy, item, endian).is_ok() {
                    frame = copy;
                }
            }
        }
        frame.join(" ")
    }

    /// A write in demo mode: remember the values, or refuse now and then.
    /// Returns the reply (positive or 7F) as spaced hex.
    pub fn write(
        &mut self,
        ecu: &str,
        file: &EcuFile,
        stream: &str,
        inputs: &[(String, String)],
    ) -> Result<String, (u8, String)> {
        let sid = u8::from_str_radix(stream.get(..2).unwrap_or("00"), 16).unwrap_or(0);
        // about one write in eight is refused, like a busy or locked ECU
        let r = self.roll();
        if r % 8 == 0 {
            let code = [0x22u8, 0x31, 0x33, 0x72][((r >> 8) % 4) as usize];
            return Err((code, format!("7F {sid:02X} {code:02X}")));
        }
        let bytes = ddt_transport::parse_hex(stream).unwrap_or_default();
        if ddt_core::stored::read_for(&bytes).is_some() {
            // the whole value, as a real module keeps it
            if let Ok(r) = self.exchange(ecu, file, &bytes) {
                if r.first() == Some(&0x7F) {
                    return Err((r[2], ddt_transport::hex_spaced(&r)));
                }
            }
        } else if !inputs.is_empty() {
            // the values typed now count more than the restored answer
            self.restored.retain(|(e, _), _| e != ecu);
        }
        for (k, v) in inputs {
            self.written.insert((ecu.to_string(), k.clone()), v.clone());
        }
        let n = if sid == 0x2E { 2 } else { 1 };
        let echo: Vec<&str> = stream.split_whitespace().skip(1).take(n).collect();
        let mut out = format!("{:02X}", sid.wrapping_add(0x40));
        for e in echo {
            out.push(' ');
            out.push_str(e);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> EcuFile {
        let p = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ddt-core/tests/fixtures/dummy_ecu_can.json"
        );
        EcuFile::from_json(&std::fs::read(p).unwrap()).unwrap()
    }

    /// share of read data items that decode to a value
    fn coverage(ecu: &str, f: &EcuFile, demo: &DemoEcu) -> (usize, usize) {
        let (mut all, mut ok) = (0, 0);
        for r in &f.requests {
            let reply = demo.reply(ecu, f, r);
            let v = f.decode_reply(r, &reply).unwrap_or_default();
            all += r.dataitems.len();
            ok += v.values().filter(|x| x.is_some()).count();
        }
        (all, ok)
    }

    #[test]
    fn every_read_gets_a_value() {
        let f = fixture();
        let demo = DemoEcu::default();
        let (all, ok) = coverage("x", &f, &demo);
        assert!(all > 0);
        assert!(ok * 10 >= all * 9, "{ok} of {all}");
        // stable between reads
        let r = f.requests.iter().find(|r| !r.dataitems.is_empty()).unwrap();
        assert_eq!(demo.reply("x", &f, r), demo.reply("x", &f, r));
    }

    #[test]
    fn writes_are_remembered_or_refused() {
        let f = fixture();
        let mut demo = DemoEcu::default();
        let (mut ok, mut refused) = (0, 0);
        for _ in 0..200 {
            match demo.write("x", &f, "2E 01 02 03", &[]) {
                Ok(r) => {
                    assert_eq!(r, "6E 01 02");
                    ok += 1
                }
                Err((code, r)) => {
                    assert!(r.starts_with("7F 2E"));
                    assert!([0x22, 0x31, 0x33, 0x72].contains(&code));
                    refused += 1
                }
            }
        }
        assert!(ok > 120 && refused > 5, "{ok} ok, {refused} refused");
        // a written list value is read back
        let w = f.requests.iter().find(|r| {
            r.sendbyte_dataitems.keys().any(|k| {
                f.data.get(k).is_some_and(|d| d.lists.len() > 1)
                    && f.requests
                        .iter()
                        .any(|q| q.sendbyte_dataitems.is_empty() && q.dataitems.contains_key(k))
            })
        });
        if let Some(w) = w {
            let k = w
                .sendbyte_dataitems
                .keys()
                .find(|k| f.data.get(*k).is_some_and(|d| d.lists.len() > 1))
                .unwrap();
            let label = f.data[k].lists[1].1.clone();
            loop {
                if demo
                    .write("x", &f, "2E 00 00", &[(k.clone(), label.clone())])
                    .is_ok()
                {
                    break;
                }
            }
            let rd = f
                .requests
                .iter()
                .find(|q| q.sendbyte_dataitems.is_empty() && q.dataitems.contains_key(k))
                .unwrap();
            let v = f.decode_reply(rd, &demo.reply("x", &f, rd)).unwrap();
            assert_eq!(v[k].as_deref(), Some(label.as_str()));
        }
    }

    /// DDT_NEXT_DATA=<folder with ecu.zip>: coverage over the real database
    #[test]
    fn real_database_coverage() {
        let Ok(dir) = std::env::var("DDT_NEXT_DATA") else {
            return;
        };
        let db = ddt_core::EcuDatabase::load_dir(std::path::Path::new(&dir)).unwrap();
        let demo = DemoEcu::default();
        let (mut all, mut ok) = (0, 0);
        let mut hrefs: Vec<String> = db.targets.iter().map(|t| t.href.clone()).collect();
        hrefs.sort();
        hrefs.dedup();
        for href in hrefs.into_iter().step_by(25) {
            if let Ok(f) = db.open_ecu_file(&href) {
                let (a, o) = coverage(&href, &f, &demo);
                all += a;
                ok += o;
            }
        }
        eprintln!("demo coverage: {ok} of {all}");
        assert!(ok * 100 >= all * 95, "{ok} of {all}");
    }
}
