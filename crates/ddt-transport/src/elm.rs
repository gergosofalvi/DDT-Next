//! ELM327 driver (CAN), ported from DDT4All `core/elm/elm.py`.
//!
//! Same command sequence as the Python code: `init_can` with `AT CAF0` and
//! manual ISO-TP framing, `set_can_addr` with flow-control setup, and the
//! 250/500 kbit/s selection by tester id length.

use std::time::Duration;

use crate::isotp::{data_lines, frames_for, reassemble};
use crate::link::Link;
use crate::session::{CanSpeed, Transport, TransportError};

pub struct Elm327 {
    link: Box<dyn Link>,
    version: String,
    timeout: Duration,
    current: Option<(String, String)>,
    /// tx id -> detected speed, like `can_speed_cache`.
    speed_cache: Vec<(String, CanSpeed)>,
}

impl Elm327 {
    /// Reset the adapter and check it answers like an ELM327.
    pub fn connect(link: Box<dyn Link>) -> Result<Self, TransportError> {
        let mut elm = Self {
            link,
            version: String::new(),
            timeout: Duration::from_secs(5),
            current: None,
            speed_cache: Vec::new(),
        };
        let z = elm.raw("ATZ")?;
        let mut v = elm.raw("ATI")?;
        if !v.to_uppercase().contains("ELM") && !v.to_uppercase().contains("STN") {
            if z.to_uppercase().contains("ELM") {
                v = z.clone();
            } else {
                return Err(TransportError::NotElm(
                    format!("{} {}", z.trim(), v.trim()).trim().to_string(),
                ));
            }
        }
        elm.version = v
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.eq_ignore_ascii_case("ATI"))
            .unwrap_or("ELM327")
            .to_string();
        elm.init_can()?;
        Ok(elm)
    }

    fn raw(&mut self, cmd: &str) -> Result<String, TransportError> {
        let cmd = cmd.to_uppercase();
        self.link.send_line(&cmd)?;
        self.link.read_prompt(self.timeout)
    }

    fn cmd(&mut self, cmd: &str) -> Result<String, TransportError> {
        self.raw(cmd)
    }

    /// `ELM.init_can`.
    pub fn init_can(&mut self) -> Result<(), TransportError> {
        for c in [
            "AT WS", "AT E1", "AT S0", "AT H0", "AT L0", "AT AL", "AT CAF0", "AT CFC1",
        ] {
            self.cmd(c)?;
        }
        self.current = None;
        Ok(())
    }

    fn set_speed(&mut self, tx: &str, speed: CanSpeed) -> Result<(), TransportError> {
        let short = tx.len() == 3;
        let sp = match (speed, short) {
            (CanSpeed::K250, true) => "AT SP 8",
            (CanSpeed::K250, false) => "AT SP 9",
            (_, true) => "AT SP 6",
            (_, false) => "AT SP 7",
        };
        self.cmd(sp)?;
        Ok(())
    }

    /// `probe_can_reply`: a 10 C0 frame, true only on 50 C0 / 7F 10.
    fn probe(&mut self, rx: &str) -> Result<bool, TransportError> {
        self.cmd("AT CAF0")?;
        self.cmd(&format!("AT CRA {rx}"))?;
        let r = self.raw("0210C0")?.to_uppercase().replace(' ', "");
        Ok(r.contains("50C0") || r.contains("7F10"))
    }

    /// `ELM.set_can_addr`.
    fn set_can_addr(&mut self, tx: &str, rx: &str, speed: CanSpeed) -> Result<(), TransportError> {
        if rx.len() == 8 {
            self.cmd(&format!("AT CP {}", &tx[..2]))?;
            self.cmd(&format!("AT SH {}", &tx[2..]))?;
        } else {
            self.cmd(&format!("AT SH {tx}"))?;
        }
        self.cmd(&format!("AT FC SH {tx}"))?;
        self.cmd("AT FC SD 30 00 00")?;
        self.cmd("AT FC SM 1")?;
        self.cmd("AT ST FF")?;
        self.cmd("AT AT 0")?;
        match speed {
            CanSpeed::Auto => {
                let cached = self
                    .speed_cache
                    .iter()
                    .find(|(t, _)| t == tx)
                    .map(|(_, s)| *s);
                if let Some(s) = cached {
                    self.set_speed(tx, s)?;
                } else {
                    self.set_speed(tx, CanSpeed::K250)?;
                    if self.probe(rx)? {
                        self.speed_cache.push((tx.to_string(), CanSpeed::K250));
                    } else {
                        self.set_speed(tx, CanSpeed::K500)?;
                        if self.probe(rx)? {
                            self.speed_cache.push((tx.to_string(), CanSpeed::K500));
                        }
                    }
                }
            }
            s => self.set_speed(tx, s)?,
        }
        // Some clones reset these after AT SP.
        self.cmd("AT CAF0")?;
        self.cmd("AT S0")?;
        self.cmd("AT AL")?;
        self.cmd("AT AT 1")?;
        self.cmd(&format!("AT CRA {rx}"))?;
        Ok(())
    }
}

impl Transport for Elm327 {
    fn describe(&self) -> String {
        self.link.describe()
    }

    fn version(&self) -> String {
        self.version.clone()
    }

    fn select_can(&mut self, tx: &str, rx: &str, speed: CanSpeed) -> Result<(), TransportError> {
        let key = (tx.to_string(), rx.to_string());
        if self.current.as_ref() == Some(&key) {
            return Ok(());
        }
        self.set_can_addr(tx, rx, speed)?;
        self.current = Some(key);
        Ok(())
    }

    /// `ELM.send_can`.
    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, TransportError> {
        if request.is_empty() {
            return Err(TransportError::BadAnswer("empty request".into()));
        }
        let mut lines = Vec::new();
        for f in frames_for(request) {
            let answer = self.raw(&f)?;
            if answer.contains("TIMEOUT") && data_lines(&answer, &f).is_empty() {
                return Err(TransportError::NoAnswer);
            }
            lines.extend(data_lines(&answer, &f));
        }
        reassemble(lines, request[0]).map_err(|e| match e {
            crate::isotp::FrameError::NoData => TransportError::NoAnswer,
            e => TransportError::BadAnswer(e.to_string()),
        })
    }

    fn adapter_command(&mut self, cmd: &str) -> Result<String, TransportError> {
        let r = self.raw(cmd)?;
        Ok(r.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case(cmd))
            .collect::<Vec<_>>()
            .join(" "))
    }

    fn close(&mut self) {
        let _ = self.raw("ATPC");
    }
}
