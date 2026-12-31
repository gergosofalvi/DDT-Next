//! CLIP mode: an own reader for the data folder of the workshop tool.
//!
//! The folder belongs to the user; nothing of it is shipped with the
//! application. This crate only reads files and computes: it never talks to
//! a vehicle. The application asks it which requests to send, passes them
//! through the safety policy, and gives the replies back to be decoded.
//!
//! * [`container`]: the packed text files (`SG*.xml`, `*.bqm`)
//! * [`db`]: the folder: vehicles, control units, languages
//! * [`docs`]: the repair sheets of the folder, their index and search
//! * [`ecu`]: one control unit: screens, values, faults, commands
//! * [`formula`]: the expressions values and faults are computed with
//! * [`eval`]: replies to values
//! * [`faults`]: fault codes
//! * [`command`]: what a command would send
//! * [`names`]: names of the folder for the codes of an ecu.zip file
//! * [`vin`], [`form`], [`script`]: the guided procedures

pub mod command;
pub mod container;
pub mod db;
pub mod docs;
pub mod ecu;
pub mod eval;
pub mod expected;
pub mod faults;
pub mod form;
pub mod formula;
pub mod names;
pub mod script;
pub mod vin;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClipError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("{0}: not readable: {1}")]
    Format(String, String),
    #[error("not in the CLIP folder: {0}")]
    Missing(String),
}

/// Bytes of hex text; None when it is not whole bytes of hex.
pub fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let c: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if c.len() % 2 != 0 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..c.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&c[i..i + 2], 16).ok())
        .collect()
}

/// Upper-case hex without spaces.
pub fn hex_text(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// Text of a file: UTF-8 or UTF-16 with a byte order mark.
pub(crate) fn decode_text(b: &[u8]) -> String {
    let wide = |b: &[u8], le: bool| {
        let w: Vec<u16> = b
            .chunks_exact(2)
            .map(|c| {
                if le {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    u16::from_be_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&w)
    };
    match b {
        [0xFF, 0xFE, rest @ ..] => wide(rest, true),
        [0xFE, 0xFF, rest @ ..] => wide(rest, false),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => match std::str::from_utf8(b) {
            Ok(s) => s.to_string(),
            // old files say UTF-8 and hold Latin-1
            Err(_) => b.iter().map(|&x| x as char).collect(),
        },
    }
}
