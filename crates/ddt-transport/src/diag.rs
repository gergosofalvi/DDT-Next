//! Adapter diagnostics: what the adapter says about itself, the supply
//! voltage and the CAN controller. Only adapter commands are used, nothing is
//! sent to the vehicle.

use crate::session::{DiagSession, SessionError};

/// Answers of the adapter; None when it does not know the command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diagnostics {
    /// port and speed, address or Bluetooth name
    pub link: String,
    /// `ATI`
    pub version: String,
    /// `AT@1`
    pub device: Option<String>,
    /// `STDI`, STN chips only
    pub stn: Option<String>,
    /// `ATRV`
    pub voltage: Option<f32>,
    /// `ATDP`: protocol in use
    pub protocol: Option<String>,
    /// `ATCS`: transmit and receive error counters of the CAN controller
    pub can: Option<CanStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanStatus {
    pub raw: String,
    /// (transmit, receive) error counters
    pub errors: Option<(u8, u8)>,
}

/// "12.4V" -> 12.4
pub fn parse_voltage(answer: &str) -> Option<f32> {
    let up = answer.to_uppercase();
    let before = &up[..up.rfind('V')?];
    let number: String = before
        .chars()
        .rev()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    number.parse().ok().filter(|v| (0.0..100.0).contains(v))
}

/// "T:00 R:00" (hexadecimal counters)
pub fn parse_can_status(answer: &str) -> CanStatus {
    let up = answer.to_uppercase();
    let counter = |tag: &str| {
        let rest = up.split_once(tag)?.1.trim_start();
        let hex: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
        u8::from_str_radix(&hex, 16).ok()
    };
    CanStatus {
        raw: answer.trim().to_string(),
        errors: counter("T:").zip(counter("R:")),
    }
}

/// Ask the adapter everything. Fails only when the adapter is gone.
pub fn run(s: &mut DiagSession) -> Result<Diagnostics, SessionError> {
    let link = s.describe();
    let mut ask = |cmd: &str| -> Result<Option<String>, SessionError> {
        let r = s.adapter_info(cmd)?;
        let r = r.trim();
        Ok((!r.is_empty() && !r.contains('?') && !r.contains("TIMEOUT")).then(|| r.to_string()))
    };
    Ok(Diagnostics {
        link,
        version: ask("ATI")?.unwrap_or_default(),
        device: ask("AT@1")?,
        stn: ask("STDI")?,
        voltage: ask("ATRV")?.as_deref().and_then(parse_voltage),
        protocol: ask("ATDP")?,
        can: ask("ATCS")?.as_deref().map(parse_can_status),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voltages() {
        assert_eq!(parse_voltage("12.4V"), Some(12.4));
        assert_eq!(parse_voltage("ATRV 11.9 V"), Some(11.9));
        assert_eq!(parse_voltage("0.0V"), Some(0.0));
        for bad in ["?", "", "TIMEOUT", "12.4", "V", "NO DATA"] {
            assert_eq!(parse_voltage(bad), None, "{bad}");
        }
    }

    #[test]
    fn can_error_counters() {
        assert_eq!(parse_can_status("T:00 R:00 ").errors, Some((0, 0)));
        assert_eq!(parse_can_status("T:80 R:0A").errors, Some((0x80, 10)));
        assert_eq!(parse_can_status("OFF").errors, None);
    }
}
