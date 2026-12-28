//! From replies to values. The caller asks which requests an item needs
//! ([`Ecu::requests`]), sends them, and gives the replies back.

use std::collections::HashMap;

use ddt_core::SafetyPolicy;

use crate::ecu::{Ecu, Item, Kind, Mnemonic, Place, Service};
use crate::formula::{Formula, Value};

/// Request -> reply.
pub type Replies = HashMap<Vec<u8>, Vec<u8>>;

/// A decoded value.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reading {
    /// text to show; None when the module did not give the value
    pub text: Option<String>,
    /// the number behind it
    pub number: Option<f64>,
    /// outside of the limits in the data
    pub off_limits: bool,
}

/// Cut a value out of a reply; None when the reply is too short.
pub fn cut(m: &Mnemonic, p: &Place, reply: &[u8]) -> Option<Vec<u8>> {
    if m.bits == 0 {
        return None;
    }
    let first = p.byte * 8 + p.bit;
    if (first + m.bits).div_ceil(8) > reply.len() {
        return None;
    }
    let mut out = vec![0u8; m.bits.div_ceil(8)];
    let pad = out.len() * 8 - m.bits;
    for i in 0..m.bits {
        let from = first + i;
        if reply[from / 8] >> (7 - from % 8) & 1 == 1 {
            let to = pad + i;
            out[to / 8] |= 1 << (7 - to % 8);
        }
    }
    if m.little {
        out.reverse();
    }
    Some(out)
}

/// Put a value into a frame, the reverse of [`cut`]. None when it does not
/// fit; the frame is then unchanged.
pub fn paste(m: &Mnemonic, p: &Place, frame: &mut [u8], value: &[u8]) -> Option<()> {
    let first = p.byte * 8 + p.bit;
    let len = m.bits.div_ceil(8);
    if m.bits == 0 || (first + m.bits).div_ceil(8) > frame.len() {
        return None;
    }
    // to the length of the field, without losing anything
    let extra = value.len().saturating_sub(len);
    if value[..extra].iter().any(|b| *b != 0) {
        return None;
    }
    let mut v = vec![0u8; len - (value.len() - extra)];
    v.extend(&value[extra..]);
    if m.little {
        v.reverse();
    }
    let pad = len * 8 - m.bits;
    if pad > 0 && v[0] >> (8 - pad) != 0 {
        return None;
    }
    for i in 0..m.bits {
        let from = pad + i;
        let bit = v[from / 8] >> (7 - from % 8) & 1;
        let to = first + i;
        let mask = 1 << (7 - to % 8);
        if bit == 1 {
            frame[to / 8] |= mask;
        } else {
            frame[to / 8] &= !mask;
        }
    }
    Some(())
}

fn value(m: &Mnemonic, bytes: Vec<u8>) -> Value {
    if m.signed && m.bits <= 32 {
        let n = bytes.iter().fold(0i64, |a, b| a << 8 | i64::from(*b));
        let n = if n >> (m.bits - 1) & 1 == 1 {
            n - (1 << m.bits)
        } else {
            n
        };
        return Value::Num(n as f64);
    }
    Value::Raw(bytes)
}

impl Service {
    /// The request with the fault number in its place. None when it needs a
    /// parameter that is not known.
    pub fn read_request(&self, dtc: Option<&[u8]>) -> Option<Vec<u8>> {
        let mut r = self.start.request.clone();
        for p in &self.start.params {
            match p.kind.as_str() {
                "DTC" => {
                    let d = dtc?;
                    if p.at > r.len() {
                        return None;
                    }
                    r.splice(p.at..p.at, d.iter().copied());
                }
                // the record number is already in the request
                "Snapshot" => {}
                _ => return None,
            }
        }
        // a value on a screen never sends anything but a read, whatever the
        // data says and whatever the mode is
        SafetyPolicy::is_read_request(&r).then_some(r)
    }

    /// The reply belongs to this service and is a positive one.
    pub fn accepts(&self, reply: &[u8]) -> bool {
        let mut good = self.start.answers.iter().filter(|a| !a.busy).peekable();
        if good.peek().is_none() {
            return self.start.request.first().map(|s| s.wrapping_add(0x40))
                == reply.first().copied();
        }
        good.any(|a| !a.bytes.is_empty() && reply.starts_with(&a.bytes))
    }
}

impl Ecu {
    /// Where a value is found: the service that reads it and its place.
    pub(crate) fn source(
        &self,
        name: &str,
        dtc: Option<&[u8]>,
    ) -> Option<(&Service, &Place, &Mnemonic)> {
        let m = self.mnemonics.get(name)?;
        let own = m.services.iter().find_map(|id| {
            let s = self.services.get(id)?;
            Some((s, s.places.get(name)?, m))
        });
        own.or_else(|| {
            // freeze frames of older modules: one service for each fault
            let code = dtc?.get(..2)?;
            let mut ids: Vec<_> = self.services.iter().collect();
            ids.sort_by(|a, b| a.0.cmp(b.0));
            ids.into_iter().find_map(|(_, s)| {
                let r = &s.start.request;
                if r.first() != Some(&0x12) || !r.ends_with(code) {
                    return None;
                }
                Some((s, s.places.get(name)?, m))
            })
        })
    }

    /// Where the parts of an item are: the request and the place in its reply.
    pub fn fields(
        &self,
        item: &Item,
        dtc: Option<&[u8]>,
    ) -> Vec<(Vec<u8>, &str, &Place, &Mnemonic)> {
        let names = self.formula(item).map_or(&[][..], |f| f.names());
        names
            .iter()
            .filter_map(|n| {
                let (s, p, m) = self.source(n, dtc)?;
                Some((s.read_request(dtc)?, n.as_str(), p, m))
            })
            .collect()
    }

    fn formula(&self, item: &Item) -> Option<&Formula> {
        self.values.get(item)?.calc.as_ref()?.as_ref().ok()
    }

    /// Every request that has to be sent for these items, in order and once
    /// each. Only reads.
    pub fn requests(&self, items: &[Item], dtc: Option<&[u8]>) -> Vec<Vec<u8>> {
        let formulas: Vec<&Formula> = items.iter().filter_map(|i| self.formula(i)).collect();
        self.formula_requests(&formulas, dtc)
    }

    pub(crate) fn formula_requests(
        &self,
        formulas: &[&Formula],
        dtc: Option<&[u8]>,
    ) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = Vec::new();
        for name in formulas.iter().flat_map(|f| f.names()) {
            let Some(r) = self
                .source(name, dtc)
                .and_then(|(s, _, _)| s.read_request(dtc))
            else {
                continue;
            };
            if !out.contains(&r) {
                out.push(r);
            }
        }
        out
    }

    pub(crate) fn run(&self, f: &Formula, replies: &Replies, dtc: Option<&[u8]>) -> Option<Value> {
        f.eval(&|name| {
            let (s, p, m) = self.source(name, dtc)?;
            let reply = replies.get(&s.read_request(dtc)?)?;
            if !s.accepts(reply) {
                return None;
            }
            Some(value(m, cut(m, p, reply)?))
        })
    }

    /// Decode an item from the replies.
    pub fn reading(&self, item: &Item, replies: &Replies, dtc: Option<&[u8]>) -> Reading {
        let Some(q) = self.values.get(item) else {
            return Reading::default();
        };
        let Some(v) = self.formula(item).and_then(|f| self.run(f, replies, dtc)) else {
            return Reading::default();
        };
        if item.kind == Kind::Ident {
            return Reading {
                text: Some(v.show(None)),
                ..Reading::default()
            };
        }
        // only identifications show plain bytes
        let v = match (&v, v.num()) {
            (Value::Raw(_), Some(n)) => Value::Num(n),
            _ => v,
        };
        let number = v.num();
        let text = match meaning(&q.meanings, number) {
            Some(t) => t,
            None => {
                let mut t = v.show(q.digits);
                if !q.unit.is_empty() {
                    t = format!("{t} {}", q.unit);
                }
                t
            }
        };
        Reading {
            off_limits: number
                .zip(q.limits)
                .is_some_and(|(n, (lo, hi))| n < lo || n > hi),
            text: Some(text),
            number,
        }
    }
}

/// Text of a number in a list of meanings.
pub(crate) fn meaning(list: &[(String, String)], n: Option<f64>) -> Option<String> {
    let n = n?;
    list.iter()
        .find(|(v, _)| v.trim().parse::<f64>() == Ok(n))
        .map(|(_, t)| t.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(bits: usize, little: bool, signed: bool) -> Mnemonic {
        Mnemonic {
            little,
            signed,
            bits,
            services: vec![],
        }
    }

    #[test]
    fn cutting_values() {
        let r = [0x61, 0x5D, 0b1010_0110, 0x12, 0x34];
        let at = |byte, bit| Place { byte, bit };
        assert_eq!(cut(&m(1, false, false), &at(2, 0), &r), Some(vec![1]));
        assert_eq!(cut(&m(1, false, false), &at(2, 1), &r), Some(vec![0]));
        assert_eq!(cut(&m(3, false, false), &at(2, 5), &r), Some(vec![0b110]));
        assert_eq!(
            cut(&m(16, false, false), &at(3, 0), &r),
            Some(vec![0x12, 0x34])
        );
        assert_eq!(
            cut(&m(16, true, false), &at(3, 0), &r),
            Some(vec![0x34, 0x12])
        );
        assert_eq!(
            cut(&m(12, false, false), &at(3, 4), &r),
            Some(vec![0x02, 0x34])
        );
        // too short: no value, not zero
        assert_eq!(cut(&m(16, false, false), &at(4, 0), &r), None);
        assert_eq!(value(&m(8, false, true), vec![0xFE]), Value::Num(-2.0));
        assert_eq!(value(&m(4, false, true), vec![0x07]), Value::Num(7.0));
    }

    #[test]
    fn pasting_is_the_reverse() {
        for (bits, bit, little, v) in [
            (3, 2, false, vec![0b101]),
            (16, 0, true, vec![0x12, 0x34]),
            (12, 4, false, vec![0x0A, 0xBC]),
            (1, 7, false, vec![1]),
        ] {
            let (f, p) = (m(bits, little, false), Place { byte: 1, bit });
            let mut frame = vec![0xFF, 0x5A, 0xA5, 0xFF];
            let before = frame.clone();
            let old = cut(&f, &p, &frame).unwrap();
            paste(&f, &p, &mut frame, &v).unwrap();
            assert_eq!(cut(&f, &p, &frame), Some(v));
            assert_eq!((frame[0], frame[3]), (0xFF, 0xFF));
            paste(&f, &p, &mut frame, &old).unwrap();
            assert_eq!(frame, before);
        }
        let mut frame = vec![0u8; 2];
        let p = Place { byte: 0, bit: 0 };
        assert_eq!(paste(&m(3, false, false), &p, &mut frame, &[8]), None);
        assert_eq!(paste(&m(8, false, false), &p, &mut frame, &[1, 0]), None);
        assert_eq!(paste(&m(24, false, false), &p, &mut frame, &[1]), None);
        assert_eq!(frame, [0, 0]);
        assert!(paste(&m(8, false, false), &p, &mut frame, &[0, 7]).is_some());
    }

    #[test]
    fn a_screen_value_never_writes() {
        let s = |r: &[u8]| Service {
            start: crate::ecu::Exchange {
                request: r.to_vec(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(s(&[0x22, 0xF1, 0x90]).read_request(None).is_some());
        for bad in [
            &[0x30, 1, 0][..],
            &[0x2E, 1, 2, 3],
            &[0x31, 1],
            &[0x14, 0xFF, 0],
            &[0x22, 1],
            &[0x10, 0x85],
        ] {
            assert_eq!(s(bad).read_request(None), None);
        }
    }
}
