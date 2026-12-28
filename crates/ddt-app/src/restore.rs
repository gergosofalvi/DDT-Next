//! Writing a backup back into a module: what can be written, what would
//! change, and the run itself.
//!
//! Only whole values that were read for the backup are written, byte for
//! byte, with write requests of the same ECU file. A value is left out
//! whenever it is not certain that reading and writing it use the same
//! layout. After each write the value is read again; the first difference or
//! refusal ends the run.

use ddt_core::stored::{self, read_for};
use ddt_core::{EcuFile, EcuRequest, SafetyPolicy};
use ddt_transport::{hex_spaced, parse_hex};

/// A value of the backup that can be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// name of the write request
    pub name: String,
    /// name of the request it was read with
    pub read_name: String,
    /// request that reads it, such as `22 F1 90`
    pub read: Vec<u8>,
    /// start of the write request, such as `2E F1 90`
    head: Vec<u8>,
    /// the whole answer in the backup
    saved_reply: Vec<u8>,
    /// how many bytes the write request takes
    len: usize,
    /// names of the parameters it writes
    fields: Vec<String>,
    /// identity or theft protection: not chosen by itself
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub now: String,
    pub saved: String,
}

/// A block whose value in the module differs from the backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub block: Block,
    pub now_reply: Vec<u8>,
    /// the exact request that would be sent
    pub write: Vec<u8>,
    pub fields: Vec<Field>,
}

/// Why something of the backup is not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// the backup has no good answer for it
    NotSaved,
    /// reading and writing do not have the same layout
    Layout,
    /// the module does not answer now
    NoAnswer,
    /// the module's answer has another length now
    Length,
}

fn sent(r: &EcuRequest) -> Option<Vec<u8>> {
    parse_hex(&r.sentbytes)
}

/// Bits of the request that its parameters fill, as a mask for each byte.
fn covered(file: &EcuFile, w: &EcuRequest, len: usize) -> Option<Vec<u8>> {
    let mut mask = vec![0u8; len];
    for (name, item) in &w.sendbyte_dataitems {
        let d = file.data.get(name)?;
        let m = stored::mask(d, item, file.endian(), len)?;
        mask.iter_mut().zip(m).for_each(|(a, b)| *a |= b);
    }
    Some(mask)
}

const SENSITIVE: [&str; 14] = [
    "vin",
    "immo",
    "transpond",
    "cryp",
    "secur",
    "secret",
    "key",
    "cle ",
    "clé",
    "isk",
    "password",
    "pin code",
    "mileage",
    "kilom",
];

/// Everything in the backup that can be written back, and what is left out.
pub fn blocks(
    file: &EcuFile,
    raw: &[(String, String, String)],
) -> (Vec<Block>, Vec<(String, Why)>) {
    let mut out: Vec<Block> = Vec::new();
    let mut left = Vec::new();
    for w in &file.requests {
        if w.sendbyte_dataitems.is_empty() {
            continue;
        }
        let Some(template) = sent(w) else { continue };
        let Some((read, head)) = read_for(&template) else {
            continue;
        };
        if SafetyPolicy::danger(&template).is_some() {
            continue;
        }
        let same = |s: &str| parse_hex(s).as_deref() == Some(&read);
        let Some((read_name, _, reply)) = raw.iter().find(|(_, s, _)| same(s)) else {
            left.push((w.name.clone(), Why::NotSaved));
            continue;
        };
        let saved = parse_hex(reply).unwrap_or_default();
        // positive, for this very identifier, and long enough
        let good = saved.first() == Some(&(read[0] + 0x40))
            && saved.get(1..head) == Some(&read[1..])
            && saved.len() >= template.len();
        if !good {
            left.push((w.name.clone(), Why::NotSaved));
            continue;
        }
        let Some(r) = file.request(read_name) else {
            left.push((w.name.clone(), Why::Layout));
            continue;
        };
        // each parameter must sit at the same place in both
        let aligned = w.sendbyte_dataitems.iter().all(|(n, i)| {
            i.firstbyte > head as i64
                && match r.dataitems.get(n) {
                    Some(o) => {
                        (o.firstbyte, o.bitoffset, &o.endian)
                            == (i.firstbyte, i.bitoffset, &i.endian)
                    }
                    // not described in the answer: the same record, if it
                    // is exactly as long
                    None => saved.len() == template.len(),
                }
        });
        // a fixed part of the request must not be changed
        let fixed = covered(file, w, template.len()).is_some_and(|mask| {
            (head..template.len()).all(|i| {
                let rest = template[i] & !mask[i];
                rest == 0 || rest == saved[i] & !mask[i]
            })
        });
        if !aligned || !fixed {
            left.push((w.name.clone(), Why::Layout));
            continue;
        }
        let names = format!(
            "{} {}",
            w.name,
            w.sendbyte_dataitems
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        )
        .to_lowercase();
        let b = Block {
            name: w.name.clone(),
            read_name: read_name.clone(),
            head: template[..head].to_vec(),
            len: template.len() - head,
            fields: w.sendbyte_dataitems.keys().cloned().collect(),
            sensitive: SENSITIVE.iter().any(|s| names.contains(s)),
            read,
            saved_reply: saved,
        };
        // several requests can write the same value: the longest one once
        match out.iter_mut().find(|o| o.head == b.head) {
            Some(o) => {
                let sensitive = o.sensitive || b.sensitive;
                for f in &b.fields {
                    if !o.fields.contains(f) {
                        o.fields.push(f.clone());
                    }
                }
                if b.len > o.len {
                    let fields = std::mem::take(&mut o.fields);
                    *o = Block { fields, ..b };
                }
                o.sensitive = sensitive;
            }
            None => out.push(b),
        }
    }
    left.retain(|(n, _)| !out.iter().any(|b| &b.name == n));
    (out, left)
}

impl Block {
    fn data<'a>(&self, reply: &'a [u8]) -> &'a [u8] {
        &reply[self.head.len()..self.head.len() + self.len]
    }

    /// The change this block would make to the module's present answer; None
    /// when it already has the saved value.
    pub fn compare(&self, file: &EcuFile, now: &[u8]) -> Result<Option<Change>, Why> {
        if now.first() != Some(&(self.read[0] + 0x40))
            || now.get(1..self.head.len()) != Some(&self.read[1..])
        {
            return Err(Why::NoAnswer);
        }
        if now.len() != self.saved_reply.len() {
            return Err(Why::Length);
        }
        let saved = self.data(&self.saved_reply);
        if saved == self.data(now) {
            return Ok(None);
        }
        let mut write = self.head.clone();
        write.extend(saved);
        let mut fields = Vec::new();
        if let Some(r) = file.request(&self.read_name) {
            let (now_hex, saved_hex) = (hex_spaced(now), hex_spaced(&self.saved_reply));
            for n in &self.fields {
                let (Some(item), Some(d)) = (r.dataitems.get(n), file.data.get(n)) else {
                    continue;
                };
                let show = |h: &str| d.display_value(h, item, file.endian()).unwrap_or_default();
                let (a, b) = (show(&now_hex), show(&saved_hex));
                if a != b {
                    fields.push(Field {
                        name: n.clone(),
                        now: a,
                        saved: b,
                    });
                }
            }
        }
        if fields.is_empty() {
            // a part no parameter describes: show the bytes
            fields.push(Field {
                name: self.name.clone(),
                now: hex_spaced(self.data(now)),
                saved: hex_spaced(saved),
            });
        }
        Ok(Some(Change {
            block: self.clone(),
            now_reply: now.to_vec(),
            write,
            fields,
        }))
    }
}

/// Sends one request and gives its answer.
pub type Send<'a> = dyn FnMut(&[u8]) -> Result<Vec<u8>, String> + 'a;

/// How the writing of one change ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Done,
    /// refused, with the answer
    Refused(Vec<u8>),
    /// no answer: it is not known whether it was written
    NoAnswer(String),
    /// accepted, but reading it again gives something else
    Differs,
    /// the value was changed by something else since the preview
    Moved,
    NotSent,
}

/// Write the changes in order. Stops at the first problem; what comes after
/// it is `NotSent`. `go_on` is asked before each one.
pub fn run(
    changes: &[Change],
    send: &mut Send,
    go_on: &mut dyn FnMut(usize) -> bool,
) -> Vec<Written> {
    let mut out = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        if !go_on(i) {
            break;
        }
        let r = one(c, send);
        let stop = r != Written::Done;
        out.push(r);
        if stop {
            break;
        }
    }
    out.resize(changes.len(), Written::NotSent);
    out
}

fn one(c: &Change, send: &mut Send) -> Written {
    let b = &c.block;
    // exactly what the user saw and accepted
    match send(&b.read) {
        Ok(now) if now == c.now_reply => {}
        Ok(_) => return Written::Moved,
        Err(e) => return Written::NoAnswer(e),
    }
    match send(&c.write) {
        Ok(r) if r.first() == Some(&(c.write[0] + 0x40)) => {}
        Ok(r) => return Written::Refused(r),
        Err(e) => return Written::NoAnswer(e),
    }
    match send(&b.read) {
        Ok(now)
            if now.len() == b.saved_reply.len()
                && now.first() == b.saved_reply.first()
                && b.data(&now) == b.data(&b.saved_reply) =>
        {
            Written::Done
        }
        Ok(_) => Written::Differs,
        Err(e) => Written::NoAnswer(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn file() -> EcuFile {
        EcuFile::from_json(
            br#"{"requests":[
          {"name":"Read.A","sentbytes":"220101","receivebyte_dataitems":{"Lamp":{"firstbyte":4,"bitoffset":7},"Level":{"firstbyte":5}}},
          {"name":"Write.A","sentbytes":"2E01010000","sendbyte_dataitems":{"Lamp":{"firstbyte":4,"bitoffset":7},"Level":{"firstbyte":5}}},
          {"name":"Write.A.short","sentbytes":"2E010100","sendbyte_dataitems":{"Lamp":{"firstbyte":4,"bitoffset":7}}},
          {"name":"Read.VIN","sentbytes":"2181","receivebyte_dataitems":{"VIN":{"firstbyte":3}}},
          {"name":"Write.VIN","sentbytes":"3B8100","sendbyte_dataitems":{"VIN":{"firstbyte":3}}},
          {"name":"Read.B","sentbytes":"220102","receivebyte_dataitems":{"Level":{"firstbyte":4}}},
          {"name":"Write.B.moved","sentbytes":"2E01020000","sendbyte_dataitems":{"Level":{"firstbyte":5}}},
          {"name":"Write.B.fixed","sentbytes":"2E01020055","sendbyte_dataitems":{"Level":{"firstbyte":4}}},
          {"name":"Read.D","sentbytes":"220104","receivebyte_dataitems":{"Level":{"firstbyte":4}}},
          {"name":"Write.D","sentbytes":"2E01040000","sendbyte_dataitems":{"Level":{"firstbyte":4},"Hidden":{"firstbyte":5}}},
          {"name":"Write.C","sentbytes":"2E010300","sendbyte_dataitems":{"Level":{"firstbyte":4}}},
          {"name":"Routine","sentbytes":"31010203","sendbyte_dataitems":{"Level":{"firstbyte":4}}}],
          "data":{"Lamp":{"bitscount":1,"lists":{"0":"off","1":"on"}},"Level":{"bitscount":8,"scaled":true},
            "VIN":{"bitscount":8},"Hidden":{"bitscount":8}}}"#,
        )
        .unwrap()
    }

    fn raw(l: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
        l.iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect()
    }

    fn saved() -> Vec<(String, String, String)> {
        raw(&[
            ("Read.A", "22 01 01", "62 01 01 81 20"),
            ("Read.VIN", "21 81", "61 81 07"),
            ("Read.B", "22 01 02", "62 01 02 03 04"),
        ])
    }

    #[test]
    fn only_what_is_certain() {
        let (b, left) = blocks(&file(), &saved());
        let names: Vec<_> = b.iter().map(|b| (b.name.as_str(), b.sensitive)).collect();
        assert_eq!(names, [("Write.A", false), ("Write.VIN", true)]);
        assert_eq!(
            left,
            [
                ("Write.B.moved".to_string(), Why::Layout),
                ("Write.B.fixed".to_string(), Why::Layout),
                ("Write.D".to_string(), Why::NotSaved),
                ("Write.C".to_string(), Why::NotSaved)
            ]
        );
        // a parameter the answer does not name is written too, if the record
        // is exactly as long
        for (answer, n) in [("62 01 04 07 A7", 1), ("62 01 04 07 A7 00", 0)] {
            let (b, _) = blocks(&file(), &raw(&[("Read.D", "220104", answer)]));
            assert_eq!(b.iter().filter(|b| b.name == "Write.D").count(), n);
        }
        // an answer for something else, or a short one, is no value
        for bad in ["7F 22 31", "62 01 09 81 20", "62 01 01 81"] {
            let (b, _) = blocks(&file(), &raw(&[("Read.A", "220101", bad)]));
            assert!(b.iter().all(|b| b.name != "Write.A"), "{bad}");
        }
    }

    #[test]
    fn preview() {
        let f = file();
        let (b, _) = blocks(&f, &saved());
        let hex = |s| parse_hex(s).unwrap();
        assert_eq!(b[0].compare(&f, &hex("6201018120")), Ok(None));
        let c = b[0].compare(&f, &hex("6201018020")).unwrap().unwrap();
        assert_eq!(c.write, hex("2E01018120"));
        assert_eq!(
            c.fields,
            [Field {
                name: "Lamp".into(),
                now: "off".into(),
                saved: "on".into()
            }]
        );
        // bits without a name are part of the value too
        let c = b[0].compare(&f, &hex("6201010120")).unwrap().unwrap();
        assert_eq!(
            (c.fields[0].now.as_str(), c.fields[0].saved.as_str()),
            ("01 20", "81 20")
        );
        assert_eq!(b[0].compare(&f, &hex("7F2231")), Err(Why::NoAnswer));
        assert_eq!(b[0].compare(&f, &[]), Err(Why::NoAnswer));
        assert_eq!(b[0].compare(&f, &hex("620101802000")), Err(Why::Length));
    }

    /// A module with two values; `refuse`: the write it does not accept.
    fn go(refuse: &str, forget: bool, moved: bool, stop_at: usize) -> (Vec<Written>, usize) {
        let f = file();
        let (b, _) = blocks(&f, &saved());
        let hex = |s: &str| parse_hex(s).unwrap();
        let mut mem = HashMap::from([
            (hex("220101"), hex("6201010000")),
            (hex("2181"), hex("618100")),
        ]);
        let changes: Vec<Change> = b
            .iter()
            .map(|b| b.compare(&f, &mem[&b.read]).unwrap().unwrap())
            .collect();
        if moved {
            mem.insert(hex("220101"), hex("6201010001"));
        }
        let mut writes = 0;
        let r = run(
            &changes,
            &mut |q| {
                if let Some(a) = mem.get(q) {
                    return Ok(a.clone());
                }
                writes += 1;
                if hex_spaced(q).starts_with(refuse) && !refuse.is_empty() {
                    return Ok(vec![0x7F, q[0], 0x31]);
                }
                let (read, n) = read_for(q).unwrap();
                let mut a = vec![read[0] + 0x40];
                a.extend(&q[1..]);
                if !forget {
                    mem.insert(read, a);
                }
                let mut ok = vec![q[0] + 0x40];
                ok.extend(&q[1..n]);
                Ok(ok)
            },
            &mut |i| i < stop_at,
        );
        (r, writes)
    }

    #[test]
    fn running() {
        use Written::*;
        assert_eq!(go("", false, false, 9), (vec![Done, Done], 2));
        let refused = Refused(vec![0x7F, 0x2E, 0x31]);
        assert_eq!(go("2E", false, false, 9), (vec![refused, NotSent], 1));
        // it said yes but did not keep the value
        assert_eq!(go("", true, false, 9), (vec![Differs, NotSent], 1));
        // not what the user saw in the preview: nothing is written
        assert_eq!(go("", false, true, 9), (vec![Moved, NotSent], 0));
        assert_eq!(go("", false, false, 1), (vec![Done, NotSent], 1));
    }
}
