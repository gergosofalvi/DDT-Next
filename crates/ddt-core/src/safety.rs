//! Request safety policy.
//!
//! In the Python app the read-only filter lives in the UI (`param_widget.py`),
//! so a new screen or plugin could bypass it. Here every outgoing request goes
//! through [`SafetyPolicy::check`] in the core, and the transport layer refuses
//! anything that is not [`SafetyVerdict::Allowed`].

use serde::{Deserialize, Serialize};

/// Service IDs that only read (stricter than Python `options.safe_commands`,
/// which also let through 0x14 ClearDiagnosticInformation and 0x33):
/// 0x10 session (only the sessions in [`SAFE_SESSIONS`]), 0x12 freeze frame,
/// 0x17/0x18/0x19 read DTCs, 0x1A/0x21/0x22 read identification and data,
/// 0x23 read memory, 0x3E tester present.
pub const SAFE_SERVICES: [u8; 10] = [0x10, 0x12, 0x17, 0x18, 0x19, 0x1A, 0x21, 0x22, 0x23, 0x3E];

/// The diagnostic sessions read-only mode may open: default (0x01, KWP 0x81),
/// extended (0x03) and the KWP diagnostic session (0xC0) that the scan
/// uses. Programming (0x02, 0x85) and any other session are refused.
pub const SAFE_SESSIONS: [u8; 5] = [0x01, 0x03, 0x81, 0x83, 0xC0];

/// Shortest real ReadDataByIdentifier request: 22 and a two-byte identifier.
/// Some body control modules take a two-byte `22 xx` as "back to the factory
/// state" and lose their configuration, so it never counts as a read.
pub const MIN_READ_BY_ID_LEN: usize = 3;

/// Requests that can seriously damage a module. Even expert mode sends them only after
/// the user confirmed that single request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Danger {
    /// `22` with less than a two-byte identifier.
    ShortRead,
    /// `11` with a manufacturer-specific reset type (0x40 and up), such as
    /// `11 40`, which clears the configuration of some modules.
    /// The standard resets (01, 02, 03) are not in here.
    VendorReset,
    /// `10 02`, `10 85`: the module stops working normally and waits for new
    /// software.
    Programming,
    /// `34`, `36`, `37`: software download; `3D`: write to memory.
    MemoryWrite,
    /// `31 01 FF 00`: the standard "erase memory" routine.
    Erase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SafetyMode {
    /// Default. Only read services leave the application.
    #[default]
    ReadOnly,
    /// "Expert mode" (Python `promode`): every request is sent. The user must opt in.
    Expert,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyVerdict {
    Allowed,
    /// Blocked in read-only mode; carries the service id.
    Blocked {
        service: u8,
    },
    /// Not a well-formed hex request.
    Malformed,
}

#[derive(Debug, Clone, Default)]
pub struct SafetyPolicy {
    pub mode: SafetyMode,
}

impl SafetyPolicy {
    pub fn read_only() -> Self {
        Self {
            mode: SafetyMode::ReadOnly,
        }
    }

    pub fn is_safe_service(sid: u8) -> bool {
        SAFE_SERVICES.contains(&sid)
    }

    /// Check a request given as hex text ("2E F1 90 ..." or "2EF190...").
    pub fn check(&self, request_hex: &str) -> SafetyVerdict {
        let compact: String = request_hex.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.len() < 2
            || compact.len() % 2 != 0
            || !compact.chars().all(|c| c.is_ascii_hexdigit())
        {
            return SafetyVerdict::Malformed;
        }
        let bytes = hex_bytes(&compact);
        match self.mode {
            SafetyMode::Expert => SafetyVerdict::Allowed,
            SafetyMode::ReadOnly if Self::is_read_request(&bytes) => SafetyVerdict::Allowed,
            SafetyMode::ReadOnly => SafetyVerdict::Blocked { service: bytes[0] },
        }
    }

    /// A request that only reads: a safe service, for 0x10 a safe session,
    /// and for 0x22 a complete identifier.
    pub fn is_read_request(request: &[u8]) -> bool {
        match request {
            [] => false,
            [0x10, rest @ ..] => rest.first().is_some_and(|s| SAFE_SESSIONS.contains(s)),
            [0x22, ..] => request.len() >= MIN_READ_BY_ID_LEN,
            [sid, ..] => Self::is_safe_service(*sid),
        }
    }

    /// Does this request need its own confirmation, whatever the mode?
    pub fn danger(request: &[u8]) -> Option<Danger> {
        match request {
            [0x22, ..] if request.len() < MIN_READ_BY_ID_LEN => Some(Danger::ShortRead),
            // bit 7 only asks the ECU not to answer
            [0x11, kind, ..] if kind & 0x7F >= 0x40 => Some(Danger::VendorReset),
            [0x10, 0x02 | 0x82 | 0x85, ..] => Some(Danger::Programming),
            [0x34 | 0x36 | 0x37 | 0x3D, ..] => Some(Danger::MemoryWrite),
            [0x31, 0x01, 0xFF, 0x00, ..] => Some(Danger::Erase),
            _ => None,
        }
    }

    /// Same as [`Self::danger`], for a request given as hex text.
    pub fn danger_hex(request_hex: &str) -> Option<Danger> {
        let compact: String = request_hex.chars().filter(|c| !c.is_whitespace()).collect();
        Self::danger(&hex_bytes(&compact))
    }

    /// Same as [`Self::is_read_request`], for a request given as hex text.
    pub fn is_read_hex(request_hex: &str) -> bool {
        Self::read_only().check(request_hex) == SafetyVerdict::Allowed
    }
}

/// Bytes of hex text without spaces; stops at the first invalid pair.
fn hex_bytes(compact: &str) -> Vec<u8> {
    (0..compact.len())
        .step_by(2)
        .map_while(|i| {
            compact
                .get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_blocks_writes() {
        let p = SafetyPolicy::read_only();
        assert_eq!(p.check("22 F1 90"), SafetyVerdict::Allowed);
        assert_eq!(
            p.check("2EF19041"),
            SafetyVerdict::Blocked { service: 0x2E }
        );
        assert_eq!(
            p.check("31 01 FF"),
            SafetyVerdict::Blocked { service: 0x31 }
        );
        assert_eq!(
            p.check("3B 80 00"),
            SafetyVerdict::Blocked { service: 0x3B }
        );
        // clearing DTCs is a write: refused in read-only mode
        assert_eq!(
            p.check("14 FF FF FF"),
            SafetyVerdict::Blocked { service: 0x14 }
        );
        assert_eq!(p.check("14FF00"), SafetyVerdict::Blocked { service: 0x14 });
        assert_eq!(p.check("33"), SafetyVerdict::Blocked { service: 0x33 });
        // sessions: default, extended and the KWP session only
        for ok in ["1001", "1003", "10C0", "1081"] {
            assert_eq!(p.check(ok), SafetyVerdict::Allowed, "{ok}");
        }
        for bad in ["1002", "1085", "1082", "1004", "10"] {
            assert_eq!(
                p.check(bad),
                SafetyVerdict::Blocked { service: 0x10 },
                "{bad}"
            );
        }
        for bad in ["1101", "2701", "2F", "3101", "3401", "2E", "3B", "28", "85"] {
            assert!(
                matches!(p.check(bad), SafetyVerdict::Blocked { .. }),
                "{bad}"
            );
        }
        // reads
        for ok in [
            "22F190", "190209", "2180", "1A80", "17FF00", "18000000", "3E00", "3E",
        ] {
            assert_eq!(p.check(ok), SafetyVerdict::Allowed, "{ok}");
        }
        assert_eq!(p.check("2"), SafetyVerdict::Malformed);
        assert_eq!(p.check("zz"), SafetyVerdict::Malformed);
    }
    #[test]
    fn short_read_by_id_is_not_a_read() {
        let p = SafetyPolicy::read_only();
        for bad in ["22", "22F1", "22 01"] {
            assert_eq!(
                p.check(bad),
                SafetyVerdict::Blocked { service: 0x22 },
                "{bad}"
            );
            assert_eq!(SafetyPolicy::danger_hex(bad), Some(Danger::ShortRead));
        }
        assert_eq!(p.check("22F190"), SafetyVerdict::Allowed);
        assert_eq!(SafetyPolicy::danger_hex("22 F1 90"), None);
        // a one-byte identifier is normal for 21 and 1A
        assert_eq!(p.check("2180"), SafetyVerdict::Allowed);
        assert_eq!(SafetyPolicy::danger_hex("2180"), None);
    }
    #[test]
    fn vendor_reset_needs_confirmation() {
        for bad in ["1140", "11 40", "11C0", "115F"] {
            assert_eq!(SafetyPolicy::danger_hex(bad), Some(Danger::VendorReset));
        }
        for ok in ["11", "1101", "1102", "1103", "1181", "2EF19040", "", "zz"] {
            assert_eq!(SafetyPolicy::danger_hex(ok), None, "{ok}");
        }
    }
    #[test]
    fn programming_needs_confirmation() {
        for (hex, d) in [
            ("1002", Danger::Programming),
            ("1085", Danger::Programming),
            ("34 00 44", Danger::MemoryWrite),
            ("3601", Danger::MemoryWrite),
            ("3D 14 00", Danger::MemoryWrite),
            ("3101FF00", Danger::Erase),
        ] {
            assert_eq!(SafetyPolicy::danger_hex(hex), Some(d), "{hex}");
        }
        // everyday writes and routines are covered by expert mode itself
        for ok in [
            "1001", "1003", "10C0", "2EF19041", "3B8000", "31010203", "14FFFFFF",
        ] {
            assert_eq!(SafetyPolicy::danger_hex(ok), None, "{ok}");
        }
    }
    #[test]
    fn expert_allows_all() {
        let p = SafetyPolicy {
            mode: SafetyMode::Expert,
        };
        assert_eq!(p.check("2EF19041"), SafetyVerdict::Allowed);
    }
}
