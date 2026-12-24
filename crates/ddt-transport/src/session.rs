//! The diagnostic session: the single gate between the application and the
//! vehicle. Every request is checked by the core safety policy here, before
//! any byte reaches the adapter.

use std::time::SystemTime;

use ddt_core::{SafetyMode, SafetyPolicy, SafetyVerdict};
use thiserror::Error;

use crate::hex_spaced;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    #[error("cannot open adapter: {0}")]
    Open(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("adapter did not answer as an ELM327: {0}")]
    NotElm(String),
    /// The adapter is gone: unplugged, out of range or switched off.
    #[error("connection to the adapter lost: {0}")]
    Disconnected(String),
    #[error("no answer from the ECU")]
    NoAnswer,
    #[error("bad answer: {0}")]
    BadAnswer(String),
    #[error("protocol not supported by this adapter yet: {0}")]
    Unsupported(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SessionError {
    /// The safety policy refused the request; nothing was sent.
    #[error("blocked by read-only mode (service {service:02X})")]
    Blocked { service: u8 },
    /// The request can damage the module and was not confirmed; nothing was sent.
    #[error("not sent: this request can damage the module and needs its own confirmation")]
    Unconfirmed,
    #[error("malformed request")]
    Malformed,
    #[error(transparent)]
    Transport(#[from] TransportError),
}

/// CAN bus speed for an ECU (Python `brp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanSpeed {
    K500,
    K250,
    /// Try 250 kbit/s, then 500 kbit/s (`detect_can_speed`).
    Auto,
}

/// How bytes reach an ECU. Implemented by the ELM327 driver and the simulator.
/// Not used directly by the application: go through [`DiagSession`].
pub trait Transport: Send {
    fn describe(&self) -> String;
    /// Adapter identification ("ELM327 v1.5" …).
    fn version(&self) -> String;
    fn select_can(&mut self, tx: &str, rx: &str, speed: CanSpeed) -> Result<(), TransportError>;
    /// Send one UDS/KWP request and return the ECU's answer (positive or 7F).
    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, TransportError>;
    /// Adapter-level command (AT…), for the connection check only.
    fn adapter_command(&mut self, cmd: &str) -> Result<String, TransportError>;
    fn close(&mut self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceKind {
    Info,
    Sent,
    Received,
    Negative,
    Blocked,
    Error,
}

/// One line of the communication trace (shown in the log and saved to disk).
#[derive(Debug, Clone)]
pub struct Trace {
    pub at: SystemTime,
    pub kind: TraceKind,
    /// ECU the line belongs to (name or address), may be empty.
    pub ecu: String,
    pub text: String,
}

pub struct DiagSession {
    transport: Box<dyn Transport>,
    policy: SafetyPolicy,
    ecu: String,
    trace: Vec<Trace>,
    lost: Option<String>,
}

impl DiagSession {
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            policy: SafetyPolicy::read_only(),
            ecu: String::new(),
            trace: Vec::new(),
            lost: None,
        }
    }

    /// Why the adapter is gone, once a command found out.
    pub fn lost(&self) -> Option<&str> {
        self.lost.as_deref()
    }

    /// Remember a lost adapter.
    fn seen(&mut self, e: TransportError) -> TransportError {
        if let TransportError::Disconnected(why) = &e {
            self.lost.get_or_insert_with(|| why.clone());
        }
        e
    }

    pub fn describe(&self) -> String {
        self.transport.describe()
    }

    pub fn version(&self) -> String {
        self.transport.version()
    }

    pub fn set_mode(&mut self, mode: SafetyMode) {
        self.policy.mode = mode;
    }

    pub fn mode(&self) -> SafetyMode {
        self.policy.mode
    }

    fn push(&mut self, kind: TraceKind, text: String) {
        self.trace.push(Trace {
            at: SystemTime::now(),
            kind,
            ecu: self.ecu.clone(),
            text,
        });
    }

    /// Take the trace lines recorded since the last call.
    pub fn drain_trace(&mut self) -> Vec<Trace> {
        std::mem::take(&mut self.trace)
    }

    /// Select an ECU on CAN. `label` names it in the trace.
    pub fn select_can(
        &mut self,
        label: &str,
        tx: &str,
        rx: &str,
        speed: CanSpeed,
    ) -> Result<(), SessionError> {
        self.ecu = label.to_string();
        self.push(TraceKind::Info, format!("CAN tx {tx} rx {rx} ({speed:?})"));
        match self.transport.select_can(tx, rx, speed) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.push(TraceKind::Error, e.to_string());
                Err(self.seen(e).into())
            }
        }
    }

    /// Send a request. Refused without touching the adapter unless the policy
    /// allows it. Requests that can damage a module ([`SafetyPolicy::danger`])
    /// are refused here in every mode, see [`request_confirmed`](Self::request_confirmed).
    pub fn request(&mut self, request: &[u8]) -> Result<Vec<u8>, SessionError> {
        self.send(request, false)
    }

    /// Like [`request`](Self::request), for a request the user confirmed one
    /// by one. Read-only mode still applies.
    pub fn request_confirmed(&mut self, request: &[u8]) -> Result<Vec<u8>, SessionError> {
        self.send(request, true)
    }

    fn send(&mut self, request: &[u8], confirmed: bool) -> Result<Vec<u8>, SessionError> {
        let hex = hex_spaced(request);
        match self.policy.check(&hex) {
            SafetyVerdict::Allowed => {}
            SafetyVerdict::Blocked { service } => {
                self.push(TraceKind::Blocked, hex);
                return Err(SessionError::Blocked { service });
            }
            SafetyVerdict::Malformed => {
                self.push(TraceKind::Error, format!("malformed: {hex}"));
                return Err(SessionError::Malformed);
            }
        }
        if !confirmed && SafetyPolicy::danger(request).is_some() {
            self.push(TraceKind::Blocked, hex);
            return Err(SessionError::Unconfirmed);
        }
        self.push(TraceKind::Sent, hex);
        match self.transport.exchange(request) {
            Ok(reply) => {
                let text = hex_spaced(&reply);
                if reply.first() == Some(&0x7F) {
                    let nrc = reply
                        .get(2)
                        .and_then(|c| crate::nrc::describe(*c))
                        .unwrap_or("Unknown");
                    self.push(TraceKind::Negative, format!("{text}  ({nrc})"));
                } else {
                    self.push(TraceKind::Received, text);
                }
                Ok(reply)
            }
            Err(e) => {
                self.push(TraceKind::Error, e.to_string());
                Err(self.seen(e).into())
            }
        }
    }

    /// Hex convenience wrapper around [`request`](Self::request).
    pub fn request_hex(&mut self, hex: &str) -> Result<Vec<u8>, SessionError> {
        let bytes = crate::parse_hex(hex).ok_or(SessionError::Malformed)?;
        self.request(&bytes)
    }

    /// Start a diagnostic session (`start_session_can`): true on 50 xx.
    pub fn start_session(&mut self, hex: &str) -> bool {
        matches!(self.request_hex(hex), Ok(r) if r.first() == Some(&0x50))
    }

    /// Adapter-level command for the connection check. Only `AT` commands
    /// that do not touch the bus are allowed here.
    pub fn adapter_info(&mut self, cmd: &str) -> Result<String, SessionError> {
        let up = cmd.trim().to_uppercase();
        let allowed = [
            "ATI", "AT@1", "ATRV", "ATDP", "ATDPN", "ATCS", "STI", "STDI",
        ];
        if !allowed.contains(&up.as_str()) {
            return Err(SessionError::Malformed);
        }
        self.push(TraceKind::Sent, up.clone());
        let r = match self.transport.adapter_command(&up) {
            Ok(r) => r,
            Err(e) => return Err(self.seen(e).into()),
        };
        self.push(TraceKind::Received, r.clone());
        Ok(r)
    }

    /// Supply voltage at the adapter, which is the car's battery voltage.
    /// Read every few seconds, so it is not traced.
    pub fn voltage(&mut self) -> Option<f32> {
        match self.transport.adapter_command("ATRV") {
            Ok(r) => crate::diag::parse_voltage(&r),
            Err(e) => {
                self.seen(e);
                None
            }
        }
    }

    pub fn close(&mut self) {
        self.push(TraceKind::Info, "close".into());
        self.transport.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Spy(Arc<Mutex<Vec<Vec<u8>>>>);
    impl Transport for Spy {
        fn describe(&self) -> String {
            "spy".into()
        }
        fn version(&self) -> String {
            "spy".into()
        }
        fn select_can(&mut self, _: &str, _: &str, _: CanSpeed) -> Result<(), TransportError> {
            Ok(())
        }
        fn exchange(&mut self, r: &[u8]) -> Result<Vec<u8>, TransportError> {
            self.0.lock().unwrap().push(r.to_vec());
            let mut a = r.to_vec();
            a[0] += 0x40;
            Ok(a)
        }
        fn adapter_command(&mut self, _: &str) -> Result<String, TransportError> {
            Ok("ELM327 v1.5".into())
        }
        fn close(&mut self) {}
    }

    #[test]
    fn writes_never_reach_the_adapter_in_read_only_mode() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut s = DiagSession::new(Box::new(Spy(sent.clone())));
        assert!(s.request(&[0x22, 0xF1, 0x90]).is_ok());
        for w in [0x2E, 0x31, 0x3B, 0x14, 0x27, 0x34, 0x11] {
            let r = s.request(&[w, 0x01, 0x02]);
            if ddt_core::SafetyPolicy::is_read_request(&[w, 0x01, 0x02]) {
                assert!(r.is_ok());
            } else {
                assert_eq!(r, Err(SessionError::Blocked { service: w }));
            }
        }
        let seen = sent.lock().unwrap().clone();
        assert!(seen.iter().all(|r| SafetyPolicy::is_read_request(r)));
        assert!(!seen.iter().any(|r| r[0] == 0x14));
        s.set_mode(SafetyMode::Expert);
        assert!(s.request(&[0x2E, 0xF1, 0x90, 0x00]).is_ok());
        assert_eq!(sent.lock().unwrap().last().unwrap()[0], 0x2E);
    }

    #[test]
    fn dangerous_requests_need_their_own_confirmation() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut s = DiagSession::new(Box::new(Spy(sent.clone())));
        // read-only mode: a confirmation changes nothing
        for r in [[0x11, 0x40], [0x22, 0x01]] {
            assert_eq!(
                s.request_confirmed(&r),
                Err(SessionError::Blocked { service: r[0] })
            );
        }
        s.set_mode(SafetyMode::Expert);
        for r in [[0x11, 0x40], [0x22, 0x01]] {
            assert_eq!(s.request(&r), Err(SessionError::Unconfirmed));
        }
        assert!(sent.lock().unwrap().is_empty());
        assert!(s.request_confirmed(&[0x11, 0x40]).is_ok());
        assert!(s.request(&[0x11, 0x01]).is_ok());
        assert_eq!(sent.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_lost_adapter_is_remembered() {
        struct Gone;
        impl Transport for Gone {
            fn describe(&self) -> String {
                "gone".into()
            }
            fn version(&self) -> String {
                "gone".into()
            }
            fn select_can(&mut self, _: &str, _: &str, _: CanSpeed) -> Result<(), TransportError> {
                Ok(())
            }
            fn exchange(&mut self, r: &[u8]) -> Result<Vec<u8>, TransportError> {
                Err(match r[0] {
                    0x21 => TransportError::NoAnswer,
                    _ => TransportError::Disconnected("unplugged".into()),
                })
            }
            fn adapter_command(&mut self, _: &str) -> Result<String, TransportError> {
                Ok(String::new())
            }
            fn close(&mut self) {}
        }
        let mut s = DiagSession::new(Box::new(Gone));
        assert!(s.request(&[0x21, 0x80]).is_err());
        assert_eq!(s.lost(), None);
        assert!(s.request(&[0x22, 0xF1, 0x90]).is_err());
        assert_eq!(s.lost(), Some("unplugged"));
    }

    #[test]
    fn adapter_commands_are_restricted() {
        let mut s = DiagSession::new(Box::new(Spy(Default::default())));
        assert!(s.adapter_info("ATI").is_ok());
        assert_eq!(s.adapter_info("ATMA"), Err(SessionError::Malformed));
        assert_eq!(s.adapter_info("0210C0"), Err(SessionError::Malformed));
    }
}
