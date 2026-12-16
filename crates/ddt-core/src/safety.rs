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
        let sid = u8::from_str_radix(&compact[..2], 16).expect("hex");
        let sub = compact
            .get(2..4)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match self.mode {
            SafetyMode::Expert => SafetyVerdict::Allowed,
            SafetyMode::ReadOnly if Self::is_read_request(sid, sub) => SafetyVerdict::Allowed,
            SafetyMode::ReadOnly => SafetyVerdict::Blocked { service: sid },
        }
    }

    /// A request that only reads: a safe service, and for 0x10 a safe session.
    pub fn is_read_request(sid: u8, sub: Option<u8>) -> bool {
        match sid {
            0x10 => sub.is_some_and(|s| SAFE_SESSIONS.contains(&s)),
            _ => Self::is_safe_service(sid),
        }
    }

    /// Same as [`Self::is_read_request`], for a request given as hex text.
    pub fn is_read_hex(request_hex: &str) -> bool {
        Self::read_only().check(request_hex) == SafetyVerdict::Allowed
    }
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
    fn expert_allows_all() {
        let p = SafetyPolicy {
            mode: SafetyMode::Expert,
        };
        assert_eq!(p.check("2EF19041"), SafetyVerdict::Allowed);
    }
}
