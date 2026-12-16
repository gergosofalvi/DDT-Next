//! ECU scan and identification on CAN (`ecu_scanner.py`: `scan`,
//! `identify_new`, `identify_old`, `check_ecu`).
//!
//! Only read services are used: 10 (session), 22 (read by identifier) and
//! 21 (read by local id); they pass the read-only policy.

use crate::session::{CanSpeed, DiagSession, SessionError};

/// Identification read from one ECU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawIdent {
    pub addr: String,
    /// "CAN" (KWP comes later).
    pub bus: String,
    pub diagversion: String,
    pub supplier: String,
    pub soft: String,
    pub version: String,
}

/// Python `bytes.decode("utf8", "ignore")`.
fn utf8_ignore(b: &[u8]) -> String {
    String::from_utf8_lossy(b).replace('\u{FFFD}', "")
}

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// `check_ecu`: decode a 21 80 answer (old identification).
pub fn parse_2180(addr: &str, r: &[u8]) -> Option<RawIdent> {
    if r.first() == Some(&0x7F) || r.len() < 15 {
        return None;
    }
    let (diag, sup, soft, ver) = if r.len() >= 20 {
        (r[7], &r[8..12], &r[16..18], &r[18..20])
    } else {
        (r[2], &r[3..7], &r[7..11], &r[11..15])
    };
    Some(RawIdent {
        addr: addr.to_string(),
        bus: "CAN".into(),
        diagversion: diag.to_string(),
        supplier: utf8_ignore(sup),
        soft: hex_upper(soft),
        version: hex_upper(ver),
    })
}

/// `identify_new`: UDS identification (extended session, F1A0 F18A F194 F195).
pub fn identify_new(s: &mut DiagSession, addr: &str) -> Result<Option<RawIdent>, SessionError> {
    if !s.start_session("1003") {
        return Ok(None);
    }
    let out = (|| -> Result<Option<RawIdent>, SessionError> {
        let r = s.request_hex("22F1A0")?;
        if r.first() == Some(&0x7F) || r.len() < 4 {
            return Ok(None);
        }
        let diagversion = r[3].to_string();
        let r = s.request_hex("22F18A")?;
        if r.first() == Some(&0x7F) || r.len() < 6 {
            return Ok(None);
        }
        let supplier = utf8_ignore(&r[3..r.len().min(66)]);
        let r = s.request_hex("22F194")?;
        if r.first() == Some(&0x7F) {
            return Ok(None);
        }
        let mut soft_b = r.get(3..).unwrap_or(&[]).to_vec();
        while matches!(soft_b.last(), Some(0x00 | 0xFF | b' ')) {
            soft_b.pop();
        }
        let soft = utf8_ignore(&soft_b);
        let r = s.request_hex("22F195")?;
        if r.first() == Some(&0x7F) {
            return Ok(None);
        }
        let version = utf8_ignore(&r[3.min(r.len())..r.len().min(19)]);
        Ok(Some(RawIdent {
            addr: addr.to_string(),
            bus: "CAN".into(),
            diagversion,
            supplier,
            soft,
            version,
        }))
    })();
    // Back to the default session so the ECU stops broadcasting.
    let _ = s.request_hex("1001");
    match out {
        Err(SessionError::Transport(_)) => Ok(None),
        o => o,
    }
}

/// `identify_old`: 10 C0 then 21 80.
pub fn identify_old(s: &mut DiagSession, addr: &str) -> Result<Option<RawIdent>, SessionError> {
    if !s.start_session("10C0") {
        return Ok(None);
    }
    let r = s.request_hex("2180");
    let _ = s.request_hex("1081");
    match r {
        Ok(r) => Ok(parse_2180(addr, &r)),
        Err(SessionError::Transport(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Progress callback: (session, done, total, address). It gets the session
/// so that the caller can hand over the trace of the previous address.
pub type Progress<'a> = &'a mut dyn FnMut(&mut DiagSession, usize, usize, &str) -> bool;

/// Scan the given diagnostic addresses on CAN. `ids` maps an address to its
/// (tx, rx) CAN ids. Returns every ECU that answered with an identification.
/// The progress callback returns false to stop.
pub fn scan_can(
    s: &mut DiagSession,
    addrs: &[String],
    ids: &dyn Fn(&str) -> Option<(String, String)>,
    progress: Progress<'_>,
) -> Vec<RawIdent> {
    let mut found = Vec::new();
    let total = addrs.len();
    for (i, addr) in addrs.iter().enumerate() {
        if !progress(s, i, total, addr) {
            break;
        }
        if addr == "00" || addr == "FF" {
            continue;
        }
        let Some((tx, rx)) = ids(addr) else {
            continue;
        };
        if s.select_can(addr, &tx, &rx, CanSpeed::K500).is_err() {
            continue;
        }
        let hit = match identify_new(s, addr) {
            Ok(Some(h)) => Some(h),
            _ => identify_old(s, addr).ok().flatten(),
        };
        if let Some(h) = hit {
            found.push(h);
        }
    }
    progress(s, total, total, "");
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_old_identification() {
        // Python simulation answer for address 51.
        let r = crate::parse_hex(
            "61 80 82 00 45 15 05 08 32 31 33 21 11 31 39 09 00 09 06 02 05 01 0D 8D 39 00",
        )
        .unwrap();
        let id = parse_2180("51", &r).unwrap();
        assert_eq!(id.diagversion, "8");
        assert_eq!(id.supplier, "213!");
        assert_eq!(id.soft, "0009");
        assert_eq!(id.version, "0602");
    }
}
