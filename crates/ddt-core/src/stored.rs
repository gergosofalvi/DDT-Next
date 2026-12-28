//! Writing stored values (services 2E and 3B) without losing the others.
//!
//! One such request carries many parameters. The database template has
//! defaults for all of them, so whatever the user did not change must come
//! from the module itself: bit for bit from its present answer, also for
//! parameters that are not on the screen and for bits without a name.

use thiserror::Error;

use crate::codec::{self, CodecError};
use crate::model::{DataItem, EcuData, EcuFile, EcuRequest, Endian};

/// The request that reads what `write` stores, and the length of the common
/// beginning (service and identifier).
pub fn read_for(write: &[u8]) -> Option<(Vec<u8>, usize)> {
    match write {
        [0x2E, a, b, _, ..] => Some((vec![0x22, *a, *b], 3)),
        [0x3B, a, _, ..] => Some((vec![0x21, *a], 2)),
        _ => None,
    }
}

#[derive(Debug, Error, PartialEq)]
pub enum WriteError {
    #[error(transparent)]
    Codec(#[from] CodecError),
    /// these would be overwritten without anyone knowing their value
    #[error("present value not known: {}", .0.join(", "))]
    Unknown(Vec<String>),
    /// the same for bits that no parameter describes
    #[error("bits without a name would be overwritten")]
    Unnamed,
    /// the file has a parameter in one place for reading, in another for
    /// writing: one of them is wrong, or the bytes mean something else
    #[error("reading and writing do not have the same layout")]
    Layout,
}

fn bytes_of(hex: &str) -> Option<Vec<u8>> {
    let c: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    if c.len() % 2 != 0 || !c.is_ascii() {
        return None;
    }
    (0..c.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&c[i..i + 2], 16).ok())
        .collect()
}

fn hex(b: &[u8]) -> Vec<String> {
    b.iter().map(|b| format!("{b:02X}")).collect()
}

fn little(e: Endian, i: &DataItem) -> bool {
    match i.endian() {
        Endian::Unset => e == Endian::Little,
        e => e == Endian::Little,
    }
}

/// The bits of a frame of `len` bytes that a parameter fills.
pub fn mask(d: &EcuData, item: &DataItem, endian: Endian, len: usize) -> Option<Vec<u8>> {
    let bits = if d.bytesascii {
        d.bytescount.checked_mul(8)?
    } else {
        d.bitscount
    };
    if bits <= 0 || bits > len as i64 * 8 {
        return None;
    }
    let plain = EcuData {
        bitscount: bits,
        ..Default::default()
    };
    let n = bits as usize;
    let ones = format!("{}{}", ["", "1", "3", "7"][n % 4], "F".repeat(n / 4));
    let mut frame = vec!["00".to_string(); len];
    codec::set_value(&plain, &ones, &mut frame, item, endian).ok()?;
    bytes_of(&frame.concat())
}

/// Bytes of a 2E or 3B request: `typed` values, and everything else as it is
/// in `now`, the module's answer to [`read_for`] right before. `known` are
/// values read some other way, used only for what `now` does not have.
pub fn build(
    file: &EcuFile,
    w: &EcuRequest,
    typed: &[(String, String)],
    known: &[(String, String)],
    now: Option<&[u8]>,
) -> Result<Vec<u8>, WriteError> {
    let bad = || CodecError::InvalidFrameByte(w.sentbytes.clone());
    let mut frame = bytes_of(&w.sentbytes).ok_or_else(bad)?;
    let len = frame.len();
    let (read, head) = read_for(&frame).ok_or_else(bad)?;
    let endian = file.endian();
    let now =
        now.filter(|n| n.first() == Some(&(read[0] + 0x40)) && n.get(1..head) == Some(&read[1..]));

    // where the answer has a parameter, as the file describes it
    let answers: Vec<&EcuRequest> = file
        .requests
        .iter()
        .filter(|r| bytes_of(&r.sentbytes).as_deref() == Some(&read))
        .collect();
    let place = |n: &str| answers.iter().find_map(|r| r.dataitems.get(n));
    let same = |a: &DataItem, b: &DataItem| {
        (a.firstbyte, a.bitoffset, little(endian, a))
            == (b.firstbyte, b.bitoffset, little(endian, b))
    };
    // the whole value has the same layout in the answer and in the request
    let aligned = w
        .sendbyte_dataitems
        .iter()
        .all(|(n, i)| place(n).is_none_or(|p| same(p, i)));
    if now.is_some() && !aligned {
        return Err(WriteError::Layout);
    }
    let whole = now.filter(|n| n.len() >= len);

    let mut named = vec![0u8; len];
    let mut unknown = Vec::new();
    let mut later = Vec::new();
    for (n, item) in &w.sendbyte_dataitems {
        let d = file
            .data
            .get(n)
            .ok_or_else(|| CodecError::UnknownData(n.clone()))?;
        let m = mask(d, item, endian, len).ok_or_else(|| CodecError::BadDefinition(n.clone()))?;
        for (a, b) in named.iter_mut().zip(&m) {
            *a |= b;
        }
        let set = typed.iter().find(|(k, _)| k == n).map(|(_, v)| v);
        // the present bits; for a parameter the file does not describe in
        // the answer only if both are equally long
        let bits = now.filter(|r| match place(n) {
            Some(p) => same(p, item) && r.len() >= len,
            None => whole.is_some() && r.len() == len,
        });
        if let Some(r) = bits {
            for i in head..len {
                frame[i] = frame[i] & !m[i] | r[i] & m[i];
            }
            // left as it is, or changed back: no need to encode the text
            let shown = d.display_value(&hex(&r[..len]).concat(), item, endian);
            if let Some(v) = set.filter(|v| shown.as_ref() != Some(*v)) {
                later.push((d, item, v));
            }
            continue;
        }
        if let Some(v) = set {
            later.push((d, item, v));
            continue;
        }
        // read some other way: only if encoding it gives the same back
        let other = known.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        let done = other.and_then(|v| {
            let mut f = hex(&frame);
            put(d, item, &v, &mut f, endian).ok()?;
            (d.display_value(&f.concat(), item, endian).as_deref() == Some(v.as_str()))
                .then(|| bytes_of(&f.concat()))
                .flatten()
        });
        match done {
            Some(f) => frame = f,
            None => unknown.push(n.clone()),
        }
    }
    if !unknown.is_empty() {
        return Err(WriteError::Unknown(unknown));
    }
    // without the whole value nobody knows what the other bits are; only a
    // value that cannot be read at all and is filled in completely can go
    let all_typed = w
        .sendbyte_dataitems
        .keys()
        .all(|n| typed.iter().any(|(k, _)| k == n));
    let unnamed = named[head..].iter().any(|m| *m != 0xFF);
    if whole.is_none() && unnamed && (now.is_some() || !all_typed) {
        return Err(WriteError::Unnamed);
    }
    // bits without a name stay too, also where the template has a value:
    // the user did not ask to change them and cannot see them
    if let Some(r) = whole {
        for i in head..len {
            frame[i] = frame[i] & named[i] | r[i] & !named[i];
        }
    }
    // last, so that a parameter over the same bits does not undo them
    let mut f = hex(&frame);
    for (d, item, v) in later {
        put(d, item, v, &mut f, endian)?;
    }
    bytes_of(&f.concat()).ok_or_else(|| bad().into())
}

/// Encode a value as shown: a label, a number or hex.
fn put(
    d: &EcuData,
    item: &DataItem,
    v: &str,
    frame: &mut [String],
    endian: Endian,
) -> Result<(), CodecError> {
    match d.item_value(v) {
        Some(n) => codec::set_value(d, &format!("{n:X}"), frame, item, endian),
        None => codec::set_value(d, v, frame, item, endian),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A radio's configuration: one request for the whole record. Volt has a
    /// format that loses digits, Kind has the same label twice, Hidden is in
    /// no read request.
    fn file() -> EcuFile {
        EcuFile::from_json(
            br#"{"requests":[
          {"name":"Read HMI","sentbytes":"220201","receivebyte_dataitems":{
            "Screen":{"firstbyte":4,"bitoffset":0},"Kind":{"firstbyte":4,"bitoffset":4},"Volt":{"firstbyte":5}}},
          {"name":"Write HMI","sentbytes":"2E02010000000000","sendbyte_dataitems":{
            "Screen":{"firstbyte":4,"bitoffset":0},"Kind":{"firstbyte":4,"bitoffset":4},"Volt":{"firstbyte":5},"Hidden":{"firstbyte":6}}},
          {"name":"Write fixed","sentbytes":"2E0201005500","sendbyte_dataitems":{"Screen":{"firstbyte":4}}},
          {"name":"Read moved","sentbytes":"2110","receivebyte_dataitems":{"Hidden":{"firstbyte":4}}},
          {"name":"Write moved","sentbytes":"3B1000","sendbyte_dataitems":{"Hidden":{"firstbyte":3}}}],
          "data":{"Screen":{"bitscount":1,"lists":{"0":"off","1":"on"}},
            "Kind":{"bitscount":4,"lists":{"1":"Reserved","2":"Reserved","3":"Left"}},
            "Volt":{"scaled":true,"step":1,"divideby":3,"format":"0.0"},
            "Hidden":{}}}"#,
        )
        .unwrap()
    }

    fn go(
        name: &str,
        typed: &[(&str, &str)],
        known: &[(&str, &str)],
        now: &str,
    ) -> Result<String, WriteError> {
        let f = file();
        let own = |l: &[(&str, &str)]| -> Vec<(String, String)> {
            l.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        let now = bytes_of(now).filter(|n| !n.is_empty());
        build(
            &f,
            f.request(name).unwrap(),
            &own(typed),
            &own(known),
            now.as_deref(),
        )
        .map(|b| hex(&b).concat())
    }

    #[test]
    fn everything_else_stays() {
        let now = "620201 F1 1D A7 5C 33";
        // nothing typed: exactly the present value, whatever it looks like
        assert_eq!(go("Write HMI", &[], &[], now).unwrap(), "2E0201F11DA75C33");
        // one bit changes, also the parameters and bits nobody sees stay
        assert_eq!(
            go("Write HMI", &[("Screen", "off")], &[], now).unwrap(),
            "2E0201711DA75C33"
        );
        // typed again what is there: the same label twice is no change
        assert_eq!(
            go("Write HMI", &[("Kind", "Reserved")], &[], now).unwrap(),
            "2E0201F11DA75C33"
        );
        assert_eq!(
            go("Write HMI", &[("Kind", "Left")], &[], now).unwrap(),
            "2E0201F31DA75C33"
        );
        // a value in the template of the request does not replace the present one
        assert_eq!(
            go("Write fixed", &[("Screen", "off")], &[], now).unwrap(),
            "2E0201711DA7"
        );
    }

    #[test]
    fn stops_when_not_known() {
        let all = ["Hidden", "Kind", "Volt"].map(String::from).to_vec();
        for now in ["", "7F2231", "620209F11DA75C33"] {
            assert_eq!(
                go("Write HMI", &[("Screen", "on")], &[], now),
                Err(WriteError::Unknown(all.clone())),
                "{now}"
            );
        }
        // longer than the request, and nobody says where Hidden is
        assert_eq!(
            go("Write HMI", &[], &[], "620201F11DA75C3344"),
            Err(WriteError::Unknown(vec!["Hidden".into()]))
        );
        // read elsewhere on the screen, but bits without a name are not
        let known = [("Hidden", "a7"), ("Kind", "Left"), ("Volt", "1.0")];
        assert_eq!(
            go("Write HMI", &[("Screen", "on")], &known, ""),
            Err(WriteError::Unnamed)
        );
        // a value that cannot be read, filled in completely
        let all = [&known[..], &[("Screen", "on")]].concat();
        assert_eq!(go("Write HMI", &all, &[], "").unwrap(), "2E02018303A70000");
        // the answer has it in another place: one of the two is wrong
        for typed in [&[][..], &[("Hidden", "1")]] {
            assert_eq!(
                go("Write moved", typed, &[], "6110FF42"),
                Err(WriteError::Layout)
            );
        }
        // a text that does not lead back to the same value is not used
        let known = [("Hidden", "a7"), ("Kind", "?"), ("Volt", "9.7")];
        assert_eq!(
            go("Write HMI", &[("Screen", "on")], &known, ""),
            Err(WriteError::Unknown(vec!["Kind".into()]))
        );
    }

    #[test]
    fn little_endian_bits() {
        let i = |s| DataItem {
            firstbyte: 1,
            bitoffset: 2,
            endian: s,
            ..Default::default()
        };
        let d = EcuData {
            bitscount: 1,
            ..Default::default()
        };
        let m = |s: &str| mask(&d, &i(s.into()), Endian::Unset, 1).unwrap();
        assert_eq!((m("Big"), m("Little")), (vec![0x20], vec![0x04]));
    }
}
