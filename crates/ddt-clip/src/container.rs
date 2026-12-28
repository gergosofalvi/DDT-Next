//! Packed text files: a table of named texts, stored as 16-bit words that
//! are scrambled with their own position in the file.

use std::collections::HashMap;

use crate::ClipError;

/// Nothing in a real file is longer; a larger number means a broken file.
const MAX_CHARS: usize = 64 * 1024 * 1024;

struct Words(Vec<u16>);

impl Words {
    fn new(raw: &[u8]) -> Self {
        let scrambled = matches!(raw.first(), Some(0x55 | 0xBD));
        Self(
            raw.chunks_exact(2)
                .enumerate()
                .map(|(i, c)| {
                    let w = u16::from_le_bytes([c[0], c[1]]);
                    if scrambled {
                        w ^ ((i * 2) & 0xFFFF) as u16 ^ 0x5555
                    } else {
                        w
                    }
                })
                .collect(),
        )
    }

    /// 32-bit number at a byte offset.
    fn u32(&self, at: usize) -> Option<usize> {
        let i = at / 2;
        Some(*self.0.get(i)? as usize | (*self.0.get(i + 1)? as usize) << 16)
    }

    fn text(&self, at: usize, chars: usize) -> Option<String> {
        if chars > MAX_CHARS {
            return None;
        }
        let i = at / 2;
        Some(
            String::from_utf16_lossy(self.0.get(i..i.checked_add(chars)?)?)
                .trim_matches(|c: char| c.is_whitespace() || c == '\0')
                .to_string(),
        )
    }
}

/// All texts of a packed file by name.
pub fn read(name: &str, raw: &[u8]) -> Result<HashMap<String, String>, ClipError> {
    let bad = |what: &str| ClipError::Format(name.to_string(), what.to_string());
    let w = Words::new(raw);
    let skip = w.u32(0x14).ok_or_else(|| bad("no header"))?;
    let keys = skip
        .checked_mul(2)
        .and_then(|s| w.u32(s.checked_add(0x18)?))
        .ok_or_else(|| bad("no table"))?;
    let end = keys
        .checked_sub(8)
        .and_then(|k| w.u32(k))
        .ok_or_else(|| bad("no table"))?;
    let mut out = HashMap::new();
    let mut i = keys;
    while i < end {
        let entry = (|| {
            let (at, chars, key) = (w.u32(i)?, w.u32(i + 4)?, w.u32(i + 8)?);
            Some((w.text(i + 12, key)?, w.text(at, chars)?, key))
        })();
        let (key, text, len) = entry.ok_or_else(|| bad("the table is cut off"))?;
        out.insert(key, text);
        i += 12 + len * 2;
    }
    Ok(out)
}

/// Build a packed file. For tests and samples only: the application never
/// writes into a CLIP folder.
pub fn write(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut words: Vec<u16> = vec![0; 0x18 / 2 + 2];
    let put = |w: &mut Vec<u16>, i: usize, v: usize| {
        w[i] = v as u16;
        w[i + 1] = (v >> 16) as u16;
    };
    let mut places = Vec::new();
    for (_, text) in entries {
        let at = words.len() * 2;
        let t: Vec<u16> = text.encode_utf16().collect();
        places.push((at, t.len()));
        words.extend(t);
    }
    let end_at = words.len();
    words.extend([0; 4]);
    let keys = words.len() * 2;
    for ((key, _), (at, len)) in entries.iter().zip(places) {
        let k: Vec<u16> = key.encode_utf16().collect();
        for v in [at, len, k.len()] {
            words.extend([v as u16, (v >> 16) as u16]);
        }
        words.extend(k);
    }
    let end = words.len() * 2;
    put(&mut words, end_at, end);
    put(&mut words, 0x18 / 2, keys);
    // the first byte tells readers that the file is scrambled
    words[0] = 0;
    words
        .iter()
        .enumerate()
        .flat_map(|(i, w)| (w ^ ((i * 2) & 0xFFFF) as u16 ^ 0x5555).to_le_bytes())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let long = "ő".repeat(70_000);
        let raw = write(&[("Service\\1", " <a/> "), ("17", "Árvíztűrő"), ("L", &long)]);
        assert_eq!(raw[0], 0x55);
        let m = read("t", &raw).unwrap();
        assert_eq!(m["Service\\1"], "<a/>");
        assert_eq!(m["17"], "Árvíztűrő");
        assert_eq!(m["L"], long);
    }

    #[test]
    fn broken_files_are_errors() {
        let raw = write(&[("a", "b"), ("c", "d")]);
        assert!(read("t", &[]).is_err());
        assert!(read("t", &raw[..20]).is_err());
        assert!(read("t", &raw[..raw.len() - 6]).is_err());
        assert!(read("t", &[0x55; 64]).is_err());
    }
}
