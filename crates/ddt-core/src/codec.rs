//! Bit-exact encoding and decoding of ECU data items: hex value, display
//! value and the value written back into a request frame.
//!
//! Inputs that cannot be encoded without corrupting the frame are rejected
//! with an error instead of being written.

use thiserror::Error;

use crate::model::{DataItem, EcuData, Endian};
use crate::pyfmt::{py_fixed, py_float_str};

#[derive(Debug, Error, PartialEq)]
pub enum CodecError {
    #[error("data item {0} is not an input of this request")]
    UnknownDataItem(String),
    #[error("data {0} is not defined in the ECU file")]
    UnknownData(String),
    #[error("invalid input value {0:?}")]
    InvalidInput(String),
    #[error("value {value} does not fit in {bits} bits")]
    Overflow { value: String, bits: i64 },
    #[error("negative value {0} cannot be encoded")]
    Negative(String),
    #[error("request frame too short for data item {0}")]
    FrameTooShort(String),
    #[error("invalid byte {0:?} in request frame")]
    InvalidFrameByte(String),
    #[error("data definition {0} is invalid (zero step or bit count)")]
    BadDefinition(String),
}

fn little(ecu_endian: Endian, item: &DataItem) -> bool {
    match item.endian() {
        Endian::Little => true,
        Endian::Big => false,
        Endian::Unset => ecu_endian == Endian::Little,
    }
}

fn hex_to_bits(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() * 4);
    for c in hex.chars() {
        let n = c.to_digit(16).expect("hex digit") as u8;
        for i in (0..4).rev() {
            out.push((n >> i) & 1);
        }
    }
    out
}

fn bits_to_hex_lower(bits: &[u8]) -> String {
    // big-endian bit string -> minimal hex (like Python hex()[2:]), no padding
    let pad = (4 - bits.len() % 4) % 4;
    let mut s = String::new();
    let mut acc = 0u8;
    let mut n = 0;
    for b in std::iter::repeat_n(&0u8, pad).chain(bits.iter()) {
        acc = (acc << 1) | b;
        n += 1;
        if n == 4 {
            s.push(char::from_digit(acc as u32, 16).unwrap());
            acc = 0;
            n = 0;
        }
    }
    let t = s.trim_start_matches('0');
    if t.is_empty() {
        "0".into()
    } else {
        t.into()
    }
}

fn zfill(s: &str, width: usize) -> String {
    if s.len() >= width {
        s.to_string()
    } else {
        format!("{}{}", "0".repeat(width - s.len()), s)
    }
}

/// Python `getHexValue`. Returns lowercase hex, or `None` when the reply is too short.
pub fn get_hex_value(
    data: &EcuData,
    resp: &str,
    item: &DataItem,
    ecu_endian: Endian,
) -> Option<String> {
    let le = little(ecu_endian, item);
    let mut resp: String = resp.trim().replace(' ', "");
    if !resp.chars().all(|c| c.is_ascii_hexdigit()) {
        resp.clear();
    }
    let nbytes = resp.len().div_ceil(2);
    if data.bitscount <= 0 {
        // Python returns None or raises for these; never a value.
        return None;
    }
    let bits = data.bitscount as usize;
    let start_bit = item.bitoffset;
    if start_bit < 0 {
        return None;
    }
    let start_bit = start_bit as usize;
    let databytelen = bits.div_ceil(8);
    let reqlen = (bits + start_bit).div_ceil(8);
    let sb = item.firstbyte - 1;
    if sb < 0 || sb as usize + reqlen > nbytes {
        return None;
    }
    let sb = sb as usize;
    let end = ((sb + reqlen) * 2).min(resp.len());
    let hexval = &resp[sb * 2..end];
    if hexval.is_empty() {
        return None;
    }
    let raw_bits = hex_to_bits(hexval);

    let out = if le {
        // (int(hexval) >> start_bit) & mask, as `databytelen` big-endian bytes, reversed
        let n = raw_bits.len();
        let hi = n.saturating_sub(start_bit);
        let lo = hi.saturating_sub(bits);
        let mut val: Vec<u8> = raw_bits[lo..hi].to_vec();
        // left pad to databytelen*8
        let mut padded = vec![0u8; databytelen * 8 - val.len()];
        padded.append(&mut val);
        let bytes: Vec<String> = padded
            .chunks(8)
            .map(|c| format!("{:02x}", c.iter().fold(0u8, |a, b| (a << 1) | b)))
            .collect();
        bytes.into_iter().rev().collect::<String>()
    } else {
        if bits == 0 {
            // Python raises ValueError here (int("0b", 2)); treat as no value.
            return None;
        }
        let end = (start_bit + bits).min(raw_bits.len());
        let slice = &raw_bits[start_bit.min(end)..end];
        if slice.is_empty() {
            return None;
        }
        bits_to_hex_lower(slice)
    };
    Some(zfill(&out, databytelen * 2))
}

fn hex8_tosigned(v: i128) -> i128 {
    -(v & 0x80) | (v & 0x7f)
}
fn hex16_tosigned(v: i128) -> i128 {
    -(v & 0x8000) | (v & 0x7fff)
}

/// Parse hex as integer: exact `i128` when it fits, plus the correctly rounded `f64`.
fn hex_int(hex: &str) -> (Option<i128>, f64) {
    let t = hex.trim_start_matches('0');
    if t.len() <= 31 {
        let v = i128::from_str_radix(if t.is_empty() { "0" } else { t }, 16).unwrap();
        (Some(v), v as f64)
    } else {
        // > 124 bits: only used for float conversion of huge scaled values.
        let mut f = 0f64;
        for c in t.chars() {
            f = f * 16.0 + c.to_digit(16).unwrap() as f64;
        }
        (None, f)
    }
}

/// Python `getDisplayValue`.
pub fn get_display_value(
    data: &EcuData,
    resp: &str,
    item: &DataItem,
    ecu_endian: Endian,
) -> Option<String> {
    let value = get_hex_value(data, resp, item, ecu_endian)?;

    if data.bytesascii {
        let bytes: Vec<u8> = (0..value.len() / 2)
            .map(|i| u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        // bytes.decode('utf-8', errors='ignore')
        let mut s = String::new();
        for chunk in bytes.utf8_chunks() {
            s.push_str(chunk.valid());
        }
        return Some(s);
    }

    let (ival, fval) = hex_int(&value);

    if !data.scaled {
        if let Some(mut v) = ival {
            if data.signed {
                if data.bytescount == 1 {
                    v = hex8_tosigned(v);
                } else if data.bytescount == 2 {
                    v = hex16_tosigned(v);
                }
            }
            if let Some(label) = data.list_label(v) {
                return Some(label.to_string());
            }
        }
        return Some(value);
    }

    let mut fv = fval;
    if data.signed {
        if let Some(v) = ival {
            if data.bytescount == 1 {
                fv = hex8_tosigned(v) as f64;
            } else if data.bytescount == 2 {
                fv = hex16_tosigned(v) as f64;
            }
        }
    }
    if data.divideby == 0.0 {
        return None;
    }
    let res = (fv * data.step + data.offset) / data.divideby;

    if !data.format.is_empty() && data.format.contains('.') {
        let acc = data
            .format
            .split('.')
            .nth(1)
            .map(|s| s.chars().count())
            .unwrap_or(0);
        return Some(py_fixed(res, acc));
    }
    if res.is_finite() && res.trunc() == res {
        // str(int(res))
        if res.abs() < 1.7e38 {
            return Some(format!("{}", res as i128));
        }
        return Some(format!("{:.0}", res));
    }
    Some(py_float_str(res))
}

/// Python `float(str)` for the inputs a user can type in the UI.
fn parse_py_float(s: &str) -> Option<f64> {
    let t = s.trim().replace('_', "");
    t.parse::<f64>().ok()
}

/// Python `setValue` (non test-mode). Writes the value into `frame` (hex byte strings).
pub fn set_value(
    data: &EcuData,
    value: &str,
    frame: &mut [String],
    item: &DataItem,
    ecu_endian: Endian,
) -> Result<(), CodecError> {
    let le = little(ecu_endian, item);
    if data.bitscount <= 0 {
        return Err(CodecError::BadDefinition(data.name.clone()));
    }
    let bits = data.bitscount as usize;
    if item.firstbyte < 1 || item.bitoffset < 0 {
        return Err(CodecError::FrameTooShort(item.name.clone()));
    }
    let start_byte = (item.firstbyte - 1) as usize;
    let start_bit = item.bitoffset as usize;

    let mut hexval: String;
    if data.bytesascii {
        let mut chars: Vec<char> = value.chars().collect();
        let n = data.bytescount.max(0) as usize;
        chars.resize(n.max(chars.len()), ' ');
        chars.truncate(n);
        hexval = String::new();
        for c in chars {
            let o = c as u32;
            // Python hex(ord(c)) gives 2 digits only for 0x10..=0xFF
            if !(0x10..=0xFF).contains(&o) {
                return Err(CodecError::InvalidInput(value.to_string()));
            }
            hexval.push_str(&format!("{:X}", o));
        }
    } else {
        hexval = value.to_string();
    }

    // Integer value as big-endian bit string (minimal, like bin()[2:])
    let value_bits: Vec<u8> = if data.scaled {
        let v = parse_py_float(&hexval).ok_or_else(|| CodecError::InvalidInput(value.into()))?;
        if !v.is_finite() {
            return Err(CodecError::InvalidInput(value.into()));
        }
        if data.step == 0.0 {
            return Err(CodecError::BadDefinition(data.name.clone()));
        }
        let raw = (v * data.divideby - data.offset) / data.step;
        let n = raw.trunc(); // Python int() truncates toward zero
        if !n.is_finite() || n.abs() >= 1.7e38 {
            return Err(CodecError::Overflow {
                value: value.into(),
                bits: data.bitscount,
            });
        }
        let n = n as i128;
        if n < 0 {
            return Err(CodecError::Negative(value.into()));
        }
        let s = format!("{:b}", n);
        hex_to_bits_from_bin(&s)
    } else {
        if hexval.is_empty() || !hexval.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(CodecError::InvalidInput(value.into()));
        }
        let b = hex_to_bits(&hexval);
        let first_one = b
            .iter()
            .position(|&x| x == 1)
            .unwrap_or(b.len().saturating_sub(1));
        b[first_one..].to_vec()
    };

    // bin(value)[2:].zfill(bitscount) must not exceed bitscount (Python would corrupt)
    let mut vbits = value_bits;
    if vbits.len() > bits {
        // allow leading zeros only
        let extra = vbits.len() - bits;
        if vbits[..extra].contains(&1) || bits == 0 {
            return Err(CodecError::Overflow {
                value: value.into(),
                bits: data.bitscount,
            });
        }
        vbits.drain(..extra);
    } else {
        let mut p = vec![0u8; bits - vbits.len()];
        p.extend(vbits);
        vbits = p;
    }

    let numreq = (bits + start_bit).div_ceil(8);
    if start_byte + numreq > frame.len() {
        return Err(CodecError::FrameTooShort(item.name.clone()));
    }
    let mut req_bits = Vec::with_capacity(numreq * 8);
    for b in &frame[start_byte..start_byte + numreq] {
        if b.is_empty() || b.len() > 2 || !b.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(CodecError::InvalidFrameByte(b.clone()));
        }
        let v = u8::from_str_radix(b, 16).unwrap();
        for i in (0..8).rev() {
            req_bits.push((v >> i) & 1);
        }
    }

    let oob = || CodecError::FrameTooShort(item.name.clone());
    if le {
        let mut remaining = bits as i64;
        let lastbit = 8i64 - start_bit as i64;
        let firstbit = (lastbit - bits as i64).max(0);
        let mut count = 0usize;
        let mut i = firstbit;
        while i < lastbit {
            *req_bits.get_mut(i as usize).ok_or_else(oob)? = vbits[count];
            count += 1;
            i += 1;
        }
        remaining -= count as i64;
        let mut cur = 1usize;
        while remaining >= 8 {
            for i in 0..8 {
                *req_bits.get_mut(cur * 8 + i).ok_or_else(oob)? = vbits[count];
                count += 1;
            }
            remaining -= 8;
            cur += 1;
        }
        if remaining > 0 {
            for i in (8 - remaining as usize)..8 {
                *req_bits.get_mut(cur * 8 + i).ok_or_else(oob)? = vbits[count];
                count += 1;
            }
        }
    } else {
        req_bits[start_bit..start_bit + bits].copy_from_slice(&vbits[..bits]);
    }

    for (i, chunk) in req_bits.chunks(8).enumerate() {
        let v = chunk.iter().fold(0u8, |a, b| (a << 1) | b);
        frame[start_byte + i] = format!("{:02X}", v);
    }
    Ok(())
}

fn hex_to_bits_from_bin(s: &str) -> Vec<u8> {
    s.bytes().map(|c| c - b'0').collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(json: &str) -> EcuData {
        serde_json::from_str(json).unwrap()
    }
    fn di(fb: i64, bo: i64) -> DataItem {
        DataItem {
            firstbyte: fb,
            bitoffset: bo,
            ..Default::default()
        }
    }

    #[test]
    fn decode_scaled_matches_python_sample() {
        let data = d(
            r#"{"bitscount":12,"scaled":true,"step":0.5,"offset":-40,"divideby":1,"format":".1"}"#,
        );
        assert_eq!(
            get_display_value(&data, "62 F1 AB CD EF", &di(2, 3), Endian::Big).as_deref(),
            Some("1090.5")
        );
    }

    #[test]
    fn encode_scaled_matches_python_sample() {
        let data = d(
            r#"{"bitscount":12,"scaled":true,"step":0.5,"offset":-40,"divideby":1,"format":".1"}"#,
        );
        let mut f: Vec<String> = vec!["00".into(); 5];
        set_value(&data, "10", &mut f, &di(2, 3), Endian::Big).unwrap();
        assert_eq!(f, ["00", "00", "C8", "00", "00"]);
    }

    #[test]
    fn encode_rejects_overflow_and_negative() {
        let data = d(r#"{"bitscount":8,"scaled":true}"#);
        let mut f: Vec<String> = vec!["00".into(); 2];
        assert!(matches!(
            set_value(&data, "256", &mut f, &di(1, 0), Endian::Big),
            Err(CodecError::Overflow { .. })
        ));
        assert!(matches!(
            set_value(&data, "-1", &mut f, &di(1, 0), Endian::Big),
            Err(CodecError::Negative(_))
        ));
        assert_eq!(f, ["00", "00"]);
    }
}
