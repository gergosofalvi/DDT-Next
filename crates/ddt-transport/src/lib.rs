//! Vehicle transport for DDT4All.
//!
//! * [`link`]: byte links to an adapter (serial port for USB and classic
//!   Bluetooth, TCP for WiFi adapters).
//! * [`elm`]: the ELM327 command set as DDT4All uses it (CAN with manual
//!   ISO-TP framing, `AT CAF0`), ported from `core/elm/elm.py`.
//! * [`j2534`]: interfaces with a J2534 PassThru driver (Windows).
//! * [`diag`]: adapter version, voltage and CAN controller status.
//! * [`session`]: [`DiagSession`], the only way the application sends a
//!   diagnostic request. It checks every request with the core
//!   [`ddt_core::SafetyPolicy`] before it reaches the adapter, and records a
//!   trace of everything sent and received.
//! * [`scan`]: ECU scan and identification (`ecu_scanner.py`).
//! * [`sim`]: a simulated bus for demo mode, answering like DDT4All's
//!   simulation mode.

pub mod adapter;
pub mod ble;
pub mod diag;
pub mod elm;
pub mod isotp;
pub mod j2534;
pub mod link;
pub mod nrc;
pub mod scan;
pub mod session;
pub mod sim;

pub use adapter::{AdapterKind, AdapterProfile, BAUD_AUTO};
pub use session::{DiagSession, SessionError, Trace, TraceKind, Transport, TransportError};

/// Format bytes as upper-case spaced hex ("22 F1 90").
pub fn hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse hex text with or without spaces.
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let c: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if c.len() % 2 != 0 || !c.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..c.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&c[i..i + 2], 16).ok())
        .collect()
}
