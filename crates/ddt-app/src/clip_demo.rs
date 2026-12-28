//! A made-up car for the demo of CLIP mode: its control units identify
//! themselves, have a few faults and plausible values, and remember writes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::clip::can_id;
use ddt_clip::command::vin_crc;
use ddt_clip::db::{ClipDb, FaultKind, Unit, Vehicle};
use ddt_clip::ecu::{Ecu, Exchange, Item, Kind, Mnemonic, Place};
use ddt_clip::eval::{paste, Replies};
use ddt_clip::faults::Presence;
use ddt_transport::session::{CanSpeed, Transport, TransportError};

/// State of the demo car. It outlives the single jobs.
pub struct Memory {
    vehicle: Arc<Vehicle>,
    db: Arc<ClipDb>,
    fitted: HashMap<String, Arc<Unit>>,
    ecus: HashMap<String, Arc<Ecu>>,
    faults: HashMap<String, Replies>,
    written: HashMap<(String, Vec<u8>), Vec<u8>>,
    cleared: HashSet<String>,
    /// answers made up so far
    answers: HashMap<(String, Vec<u8>), Vec<u8>>,
}

fn hash(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in parts.iter().flat_map(|p| p.iter().chain(&[0xFF])) {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h ^ h >> 29
}

impl Memory {
    pub fn new(db: Arc<ClipDb>, vehicle: Arc<Vehicle>) -> Self {
        let mut at: HashMap<String, Vec<Arc<Unit>>> = HashMap::new();
        for f in &vehicle.units {
            let u = &f.unit;
            if vehicle.ids.contains_key(&u.address)
                && !u.idents.is_empty()
                && u.idents.iter().all(|i| !i.bytes.is_empty())
            {
                at.entry(u.address.clone()).or_default().push(u.clone());
            }
        }
        let fitted = at
            .into_iter()
            // not every car has everything
            .filter(|(a, _)| hash(&[a.as_bytes()]) % 5 != 0)
            .map(|(a, l)| {
                let u = l[hash(&[a.as_bytes(), b"unit"]) as usize % l.len()].clone();
                (a, u)
            })
            .collect();
        Self {
            vehicle,
            db,
            fitted,
            ecus: HashMap::new(),
            faults: HashMap::new(),
            written: HashMap::new(),
            cleared: HashSet::new(),
            answers: HashMap::new(),
        }
    }

    fn ecu(&mut self, addr: &str) -> Option<Arc<Ecu>> {
        if let Some(e) = self.ecus.get(addr) {
            return Some(e.clone());
        }
        let e = Arc::new(self.db.load(self.fitted.get(addr)?).ok()?);
        self.ecus.insert(addr.into(), e.clone());
        Some(e)
    }

    fn answer(&mut self, addr: &str, q: &[u8]) -> Option<Vec<u8>> {
        let unit = self.fitted.get(addr)?.clone();
        let mut echo = q.to_vec();
        echo[0] = echo[0].wrapping_add(0x40);
        if matches!(q[0], 0x10 | 0x3E | 0x20) {
            return Some(echo);
        }
        let ident: Vec<_> = unit.idents.iter().filter(|i| i.request == q).collect();
        if !ident.is_empty() {
            let len = ident.iter().flat_map(|i| &i.bytes).map(|b| b.0 + 1).max()?;
            let mut r = vec![0x20; len.max(q.len())];
            r[..q.len()].copy_from_slice(&echo);
            let fixed: Vec<_> = ident.iter().flat_map(|i| i.bytes.clone()).collect();
            // the rest of the answer has more identifications
            let key = (addr.to_string(), q.to_vec());
            if let Some(done) = self.answers.get(&key) {
                return Some(done.clone());
            }
            r.resize(r.len().max(80), 0x20);
            for (i, mask, v) in &fixed {
                r[*i] = r[*i] & !mask | v & mask;
            }
            if let Some(ecu) = self.ecu(addr) {
                r = plausible(&ecu, addr, q, r, q.len(), &fixed);
            }
            self.answers.insert(key, r.clone());
            return Some(r);
        }
        let ecu = self.ecu(addr)?;
        let key = |r: &[u8]| (addr.to_string(), r.to_vec());
        match q[0] {
            0x14 => {
                self.cleared.insert(addr.into());
                return Some(vec![0x54]);
            }
            0x2E if q.len() > 3 => {
                let mut r = vec![0x62, q[1], q[2]];
                r.extend(&q[3..]);
                self.written.insert(key(&[0x22, q[1], q[2]]), r);
                return Some(vec![0x6E, q[1], q[2]]);
            }
            0x3B if q.len() > 2 => {
                let mut r = vec![0x61, q[1]];
                r.extend(&q[2..]);
                self.written.insert(key(&[0x21, q[1]]), r);
                return Some(vec![0x7B, q[1]]);
            }
            _ => {}
        }
        if ecu.fault_requests().iter().any(|r| r == q) {
            let cleared = self.cleared.contains(addr);
            let all = self
                .faults
                .entry(addr.into())
                .or_insert_with(|| faults(&ecu, addr));
            let mut r = all.get(q)?.clone();
            if cleared && ecu.faults_as != FaultKind::FailFlag {
                r.truncate(if r[0] == 0x59 { 3 } else { 2 });
                if r[0] != 0x59 {
                    r[1] = 0;
                }
            }
            return Some(r);
        }
        // the longest request of the data that fits: what a good answer is
        let exchanges = |s: &ddt_clip::ecu::Service| -> Vec<Exchange> {
            std::iter::once(s.start.clone())
                .chain(s.again.clone())
                .collect()
        };
        let known = ecu
            .services
            .values()
            .flat_map(exchanges)
            .filter(|x| !x.request.is_empty() && q.starts_with(&x.request))
            .max_by_key(|x| (x.request.len(), x.answers.len()))?;
        let good = known
            .answers
            .iter()
            .find(|a| !a.busy && !a.bytes.is_empty());
        let mut r = good.map(|a| a.bytes.clone()).unwrap_or(echo.clone());
        if !ddt_core::SafetyPolicy::is_read_request(q) {
            return Some(r);
        }
        if let Some(w) = self.written.get(&key(q)) {
            r = w.clone();
        } else if r.len() < echo.len() && echo.starts_with(&r) {
            r = echo;
        }
        let known = r.len();
        for i in known..80 {
            let h = hash(&[addr.as_bytes(), q, &[i as u8]]);
            r.push((h % 0x70) as u8);
        }
        if !self.written.contains_key(&key(q)) {
            if let Some(done) = self.answers.get(&key(q)) {
                return Some(done.clone());
            }
            r = plausible(&ecu, addr, q, r, known, &[]);
            self.answers.insert(key(q), r.clone());
        }
        Some(r)
    }
}

const VIN: &[u8; 17] = b"VF1RFB00X61234567";

/// Text for an identification of `n` characters.
fn demo_text(name: &str, n: usize, h: u64) -> Vec<u8> {
    let name = name.to_uppercase();
    let has = |l: &[&str]| l.iter().any(|w| name.contains(w));
    let s = if n == VIN.len() {
        String::from_utf8_lossy(VIN).into_owned()
    } else if has(&["SUPPLIER", "FOURNISSEUR"]) {
        "DEMO".into()
    } else if n == 10 {
        format!("28{:07}R", h % 10_000_000)
    } else if n == 5 {
        // the second half of such a number
        format!("{:04}R", h % 10_000)
    } else {
        format!("{:012}", h % 1_000_000_000_000)
    };
    let mut b = s.into_bytes();
    b.resize(n, b' ');
    b
}

/// What a parked car with its ignition on would show, by unit.
fn usual(unit: &str, h: u64) -> Option<f64> {
    let between = |lo: f64, hi: f64| lo + (hi - lo) * (h % 1000) as f64 / 1000.0;
    Some(match unit.trim().to_lowercase().as_str() {
        "v" => 12.6,
        "%" => between(5.0, 60.0),
        "°c" | "c" | "\u{ba}c" => between(18.0, 24.0),
        "km/h" | "nm" | "g/s" | "kg/h" | "l/h" | "kw" | "w" => 0.0,
        "km" => between(40_000.0, 120_000.0),
        "bar" => between(1.0, 2.5),
        "mbar" | "hpa" => 1013.0,
        "a" => between(0.0, 3.0),
        "l" | "liter" => between(10.0, 40.0),
        u if u.contains("/min") || u.contains("rpm") || u == "ford/perc" => 0.0,
        _ => return None,
    })
}

/// Give the items of an answer values that make sense: a known text for a
/// state, a number inside its limits, readable identifications. The first
/// `known` bytes are fixed, and so are the bits of `fixed` (byte, mask, value).
fn plausible(
    ecu: &Ecu,
    addr: &str,
    q: &[u8],
    frame: Vec<u8>,
    known: usize,
    fixed: &[(usize, u8, u8)],
) -> Vec<u8> {
    // the fault number in a request for stored values
    let codes = [
        None,
        q.get(2..5),
        q.get(2..4),
        q.len().checked_sub(2).map(|i| &q[i..]),
    ];
    let found = codes.into_iter().find_map(|dtc| {
        let l: Vec<_> = ecu
            .values
            .keys()
            .map(|i| (i, ecu.fields(i, dtc)))
            .filter(|(_, f)| !f.is_empty() && f.iter().all(|x| x.0 == q))
            .collect();
        (!l.is_empty()).then_some((dtc, l))
    });
    let Some((dtc, mut items)) = found else {
        return frame;
    };
    let is_text = |i: &Item| i.kind == Kind::Ident;
    items.sort_by_key(|(i, _)| (!is_text(i), i.kind, i.name.clone()));
    let mut used = vec![false; frame.len() * 8];
    used[..known.min(frame.len()) * 8].fill(true);
    for (i, mask, _) in fixed {
        for bit in 0..8 {
            used[i * 8 + bit] |= mask >> (7 - bit) & 1 == 1;
        }
    }
    let mut replies: Replies = HashMap::from([(q.to_vec(), frame)]);
    let set = |replies: &mut Replies, p: &Place, m: &Mnemonic, v: &[u8]| {
        replies
            .get_mut(q)
            .is_some_and(|f| paste(m, p, f, v).is_some())
    };
    for (item, fields) in &items {
        let Some(quantity) = ecu.values.get(item) else {
            continue;
        };
        let h = hash(&[addr.as_bytes(), item.name.as_bytes()]);
        let range = |p: &Place, m: &Mnemonic| {
            let first = p.byte * 8 + p.bit;
            first..first + m.bits
        };
        let mut free = Vec::new();
        for (_, name, p, m) in fields {
            if !used.get(range(p, m)).is_some_and(|b| !b.contains(&true)) {
                continue;
            }
            if is_text(item) && m.bits >= 8 && m.bits % 8 == 0 {
                // readable text when the letters come through
                let n = m.bits / 8;
                set(&mut replies, p, m, &vec![b'K'; n]);
                let shown = ecu.reading(item, &replies, dtc).text.unwrap_or_default();
                if shown.contains(&"K".repeat(n)) {
                    let name = format!(
                        "{name} {}",
                        if q == [0x22, 0xF1, 0x8A] {
                            "SUPPLIER"
                        } else {
                            ""
                        }
                    );
                    set(&mut replies, p, m, &demo_text(&name, n, h));
                    used[range(p, m)].fill(true);
                    continue;
                }
                let any: Vec<u8> = (0..n)
                    .map(|i| (hash(&[&h.to_be_bytes(), &[i as u8]]) % 0x70) as u8)
                    .collect();
                set(&mut replies, p, m, &any);
                if m.bits > 16 {
                    continue;
                }
            }
            if m.bits <= 32 {
                free.push((*p, *m));
            }
        }
        if free.is_empty() || (is_text(item) && fields.len() == 1) {
            continue;
        }
        let usual = usual(&quantity.unit, h);
        let badness = |replies: &Replies| {
            let r = ecu.reading(item, replies, dtc);
            let Some(text) = r.text else {
                return 1e9;
            };
            if is_text(item) {
                return if text.contains("---") || text.contains("N/A") {
                    1.0
                } else {
                    0.0
                };
            }
            let mut bad = if r.off_limits { 1000.0 } else { 0.0 };
            if !quantity.meanings.is_empty() {
                if !quantity.meanings.iter().any(|(_, t)| *t == text) {
                    bad += 500.0;
                }
                return bad + (hash(&[&h.to_be_bytes(), text.as_bytes()]) % 100) as f64 / 100.0;
            }
            let Some(v) = r.number else {
                return bad;
            };
            let goal = usual.unwrap_or_else(|| match quantity.limits {
                Some((lo, hi)) => lo + (hi - lo) * (0.3 + (h % 400) as f64 / 1000.0),
                None => (h % 20) as f64,
            });
            let far = |v: f64, goal: f64| {
                let sign = if (v < 0.0) == (goal < 0.0) { 0.0 } else { 5.0 };
                ((v.abs() + 1.0) / (goal.abs() + 1.0)).ln().abs() + sign
            };
            bad + far(v, goal)
        };
        // raw values to try: all of a short field, else ever larger ones
        let tries = |m: &Mnemonic| -> Vec<u64> {
            if m.bits <= 8 {
                return (0..1 << m.bits).collect();
            }
            let max = (1u64 << m.bits) - 1;
            let mut l: Vec<u64> = (0..64).chain((0..=64).map(|i| max / 64 * i)).collect();
            let mut x = 64.0f64;
            while x < max as f64 {
                l.push(x as u64);
                x *= 1.04;
            }
            l
        };
        for (p, m) in &free {
            let raw = |v: u64| v.to_be_bytes()[8 - m.bits.div_ceil(8)..].to_vec();
            let mut best = (f64::MAX, 0);
            for v in tries(m) {
                if set(&mut replies, p, m, &raw(v)) {
                    let b = badness(&replies);
                    if b < best.0 {
                        best = (b, v);
                    }
                }
            }
            set(&mut replies, p, m, &raw(best.1));
            used[range(p, m)].fill(true);
        }
    }
    let mut r = replies.remove(q).unwrap_or_default();
    // what follows the VIN: its check sum where the module has one
    if let Some(at) = r.windows(VIN.len()).position(|w| w == VIN) {
        let crc = q == [0x21, 0x81]
            || ecu
                .commands
                .values()
                .any(|c| c.vin.as_ref().is_some_and(|v| v.crc));
        let sum = if crc {
            vin_crc(VIN).to_le_bytes()
        } else {
            [0, 0]
        };
        let end = at + VIN.len();
        if q == [0x21, 0x81] || q == [0x22, 0xF1, 0x90] {
            r[end..end + 2].copy_from_slice(&sum);
        }
    }
    r
}

/// An answer with two or three faults of the data.
fn faults(ecu: &Ecu, addr: &str) -> HashMap<Vec<u8>, Vec<u8>> {
    let requests = ecu.fault_requests();
    let real = |r: &Replies| {
        ecu.found_faults(r).map_or(usize::MAX, |l| {
            l.iter()
                .filter(|f| matches!(f.presence, Presence::Present | Presence::Stored))
                .count()
        })
    };
    if ecu.faults_as == FaultKind::FailFlag {
        // the filling that gives the fewest faults
        return [0x00, 0xFF, 0x55]
            .map(|b| {
                requests
                    .iter()
                    .map(|q| {
                        let mut r = q.clone();
                        r[0] = r[0].wrapping_add(0x40);
                        r.resize(80, b);
                        (q.clone(), r)
                    })
                    .collect::<Replies>()
            })
            .into_iter()
            .min_by_key(|r| real(r))
            .unwrap_or_default();
    }
    let Some(q) = requests.first() else {
        return HashMap::new();
    };
    let long = q[0] == 0x19;
    let head = if long {
        vec![0x59, 0x02, 0xFF]
    } else {
        vec![q[0] + 0x40, 0]
    };
    let mut codes: Vec<u16> = ecu.faults.values().filter_map(|f| f.dtc).collect();
    codes.sort_unstable();
    codes.dedup();
    let mut reply = head.clone();
    let mut n = 0;
    let start = hash(&[addr.as_bytes(), b"faults"]) as usize;
    for i in 0..codes.len().min(12) {
        if n == 3 {
            break;
        }
        let c = codes[(start + i * 7) % codes.len()].to_be_bytes();
        // a failure type and a status the data takes as a fault
        let wanted: &[u8] = if n == 0 {
            &[0x09, 0xE0, 0x60, 0x08]
        } else {
            &[0x08, 0x20, 0x40, 0x09]
        };
        let kinds = if long { 0..=0xFFu8 } else { 0..=0 };
        let record = kinds
            .flat_map(|k| wanted.iter().map(move |s| (k, *s)))
            .map(|(k, s)| {
                if long {
                    vec![c[0], c[1], k, s]
                } else {
                    vec![c[0], c[1], s]
                }
            })
            .find(|rec| {
                let mut r = head.clone();
                if !long {
                    r[1] = 1;
                }
                r.extend(rec);
                real(&HashMap::from([(q.clone(), r)])) == 1
            });
        if let Some(rec) = record {
            reply.extend(rec);
            n += 1;
        }
    }
    if !long {
        reply[1] = n;
    }
    HashMap::from([(q.clone(), reply)])
}

/// The bus of the demo car.
pub struct ClipDemo {
    pub memory: Arc<Mutex<Memory>>,
    pub addr: Option<String>,
}

impl Transport for ClipDemo {
    fn describe(&self) -> String {
        "demo".into()
    }
    fn version(&self) -> String {
        "Demo".into()
    }
    fn select_can(&mut self, tx: &str, rx: &str, _: CanSpeed) -> Result<(), TransportError> {
        let m = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        self.addr = m
            .vehicle
            .ids
            .iter()
            .find(|(a, i)| can_id(&i.tx) == tx && can_id(&i.rx) == rx && m.fitted.contains_key(*a))
            .map(|(a, _)| a.clone());
        Ok(())
    }
    fn exchange(&mut self, q: &[u8]) -> Result<Vec<u8>, TransportError> {
        // about as fast as a good adapter
        std::thread::sleep(std::time::Duration::from_millis(6));
        let addr = self.addr.as_deref().ok_or(TransportError::NoAnswer)?;
        let mut m = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return Err(TransportError::NoAnswer);
        }
        // requestOutOfRange for what the data does not have
        Ok(m.answer(addr, q).unwrap_or_else(|| vec![0x7F, q[0], 0x31]))
    }
    fn adapter_command(&mut self, _: &str) -> Result<String, TransportError> {
        Ok("Demo".into())
    }
    fn close(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_look_real() {
        assert_eq!(demo_text("_VIN", 17, 1), VIN);
        assert_eq!(demo_text("_SUPPLIERNUMBER", 3, 1), b"DEM");
        assert_eq!(demo_text("_PARTNUMBER", 10, 1_234_567), b"281234567R");
        assert_eq!(demo_text("_X", 14, 7), b"000000000007  ");
    }

    /// `CLIP_DIR=<folder> cargo test -p ddt-app demo_values -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn demo_values() {
        let dir = std::env::var("CLIP_DIR").expect("CLIP_DIR");
        let db = Arc::new(ClipDb::open(std::path::Path::new(&dir), "HG").unwrap());
        let (mut all, mut bad, mut slow) = (0, 0, 0.0f32);
        for v in &db.vehicles {
            let Ok(vehicle) = db.vehicle(v) else { continue };
            let mut m = Memory::new(db.clone(), Arc::new(vehicle));
            let mut at: Vec<String> = m.fitted.keys().cloned().collect();
            at.sort();
            for addr in at {
                let Some(ecu) = m.ecu(&addr) else { continue };
                let items: Vec<Item> = ecu
                    .screens
                    .iter()
                    .flat_map(|s| &s.groups)
                    .flat_map(|g| g.items.clone())
                    .filter(|i| ecu.values.contains_key(i))
                    .collect();
                let mut replies = Replies::new();
                for q in ecu.requests(&items, None) {
                    let t = std::time::Instant::now();
                    if let Some(r) = m.answer(&addr, &q) {
                        replies.insert(q, r);
                    }
                    slow = slow.max(t.elapsed().as_secs_f32());
                }
                for i in &items {
                    let r = ecu.reading(i, &replies, None);
                    let q = &ecu.values[i];
                    let Some(t) = r.text else { continue };
                    all += 1;
                    let odd = r.off_limits
                        || t.chars().any(|c| c.is_control())
                        || !q.meanings.is_empty() && !q.meanings.iter().any(|(_, m)| *m == t);
                    bad += usize::from(odd);
                    println!(
                        "{}{} {} | {} | {t}",
                        if odd { "ODD " } else { "" },
                        ecu.id,
                        q.code,
                        q.label
                    );
                }
            }
        }
        println!("{all} values, {bad} odd, slowest answer {slow:.3} s");
        assert!(all > 0);
    }
}
