//! Commands: what exactly would be sent, and how to run it so that the user
//! can stop it at any time.

use thiserror::Error;

use crate::db::Unit;
use crate::ecu::{Answer, Command, Ecu, Exchange, Input, Item};
use crate::eval::{paste, Replies};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlanError {
    #[error("this is a guided procedure, it cannot be sent as a plain command")]
    Scenario,
    #[error("the data has no request for this command")]
    Nothing,
    #[error("a value is needed")]
    NoValue,
    #[error("the value does not have the right length: {got} instead of {want} bytes")]
    Length { got: usize, want: usize },
    #[error("the value does not fit")]
    TooBig,
    #[error("the current value could not be read, so the rest of it would be lost")]
    NoCurrent,
    #[error("the command needs a security code or a parameter that is not supported")]
    Unsupported,
    #[error("not a valid value: {0}")]
    BadInput(String),
}

/// One request of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub request: Vec<u8>,
    /// wait after it, ms
    pub wait: u64,
    pub answers: Vec<Answer>,
    /// asked while the module says it is still working
    pub again: Option<Exchange>,
}

/// How the typed text becomes bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Hex,
    Number,
    Text,
    Vin,
}

/// CRC-16/X-25 of the VIN, as it is stored after it.
pub fn vin_crc(b: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for x in b {
        crc ^= u16::from(*x);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                crc >> 1 ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

impl Ecu {
    fn write_id(&self, request: &[u8]) -> Option<(String, &crate::ecu::DataId)> {
        match request {
            [0x2E, a, b] => {
                let id = format!("{a:02X}{b:02X}");
                self.data_ids.get(&id).map(|d| (id, d))
            }
            _ => None,
        }
    }

    /// Reads that are needed before [`Ecu::plan`]: the current values.
    pub fn plan_reads(&self, c: &Command) -> Vec<Vec<u8>> {
        let mut out = self.requests(&c.shows, None);
        for s in c.services.iter().filter_map(|s| self.services.get(s)) {
            if let ([0x2E, a, b], false) = (s.start.request.as_slice(), s.start.params.is_empty()) {
                let r = vec![0x22, *a, *b];
                if !out.contains(&r) {
                    out.push(r);
                }
            }
        }
        out
    }

    /// Length of the value the command wants, when the data tells it.
    pub fn input_len(&self, c: &Command) -> Option<usize> {
        c.services
            .iter()
            .filter_map(|s| self.services.get(s))
            .find_map(|s| {
                let p = s.start.params.first()?;
                p.size
                    .or_else(|| self.write_id(&s.start.request).map(|(_, d)| d.bytes))
            })
    }

    /// The format to offer first for a typed value.
    pub fn input_format(&self, c: &Command) -> Format {
        let s = c.services.iter().find_map(|s| {
            let s = self.services.get(s)?;
            Some((s, s.start.params.first()?))
        });
        match s {
            Some(_) if c.vin.is_some() => Format::Vin,
            Some((s, _)) if matches!(s.start.request[..], [0x3B, 0x81] | [0x2E, 0xF1, 0x90]) => {
                Format::Vin
            }
            Some((_, p)) if p.kind == "a" => Format::Number,
            _ => Format::Hex,
        }
    }

    /// Bytes of a typed value.
    pub fn encode(&self, c: &Command, format: Format, text: &str) -> Result<Vec<u8>, PlanError> {
        let bad = || PlanError::BadInput(text.trim().to_string());
        let len = self.input_len(c);
        let t = text.trim();
        if t.is_empty() {
            return Err(PlanError::NoValue);
        }
        let v = match format {
            Format::Hex => crate::hex_bytes(t).ok_or_else(bad)?,
            Format::Number => {
                let n: u64 = t.parse().map_err(|_| bad())?;
                let b = n.to_be_bytes();
                let used = (8 - n.leading_zeros() as usize / 8).max(1);
                let want = len.unwrap_or(used);
                if used > want {
                    return Err(PlanError::TooBig);
                }
                let mut v = vec![0; want.saturating_sub(8)];
                v.extend(&b[8 - want.min(8)..]);
                v
            }
            Format::Text => {
                if !t.bytes().all(|b| (0x20..0x7F).contains(&b)) {
                    return Err(bad());
                }
                t.as_bytes().to_vec()
            }
            Format::Vin => {
                let t = t.to_uppercase();
                let ok = t.len() == 17
                    && t.bytes()
                        .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'I' | b'O' | b'Q'));
                if !ok {
                    return Err(bad());
                }
                let mut v = t.into_bytes();
                // the length in the data tells whether the check sum belongs
                // to it; without one the kind of the write does
                let crc = match (len, &c.vin) {
                    (Some(n), _) => n != 17,
                    (None, Some(w)) => w.crc,
                    (None, None) => c.services.iter().any(|s| {
                        let s = self.services.get(s);
                        s.is_some_and(|s| s.start.request.first() == Some(&0x3B))
                    }),
                };
                if crc {
                    let crc = vin_crc(&v).to_le_bytes();
                    v.extend(crc);
                }
                v
            }
        };
        match len {
            Some(want) if v.len() != want => Err(PlanError::Length { got: v.len(), want }),
            _ => Ok(v),
        }
    }

    /// Everything the command would send. `value`: the chosen or typed value.
    pub fn plan(
        &self,
        c: &Command,
        value: Option<&[u8]>,
        replies: &Replies,
    ) -> Result<Vec<Step>, PlanError> {
        if !c.scenario.is_empty() {
            return Err(PlanError::Scenario);
        }
        if c.input != Input::None && value.is_none() {
            return Err(PlanError::NoValue);
        }
        self.steps(c, value, Some(replies))
    }

    /// The requests of a command. Without `replies` the value is a whole one
    /// already, and never only a part of what is stored.
    pub(crate) fn steps(
        &self,
        c: &Command,
        value: Option<&[u8]>,
        replies: Option<&Replies>,
    ) -> Result<Vec<Step>, PlanError> {
        let mut out = Vec::new();
        for id in &c.services {
            let s = self.services.get(id).ok_or(PlanError::Nothing)?;
            let mut request = s.start.request.clone();
            // unlocking needs a secret code of the module
            if request.first() == Some(&0x27) {
                return Err(PlanError::Unsupported);
            }
            match s.start.params.as_slice() {
                [] => {}
                [p] if matches!(p.kind.as_str(), "n" | "a" | "r") => {
                    let v = value.filter(|v| !v.is_empty()).ok_or(PlanError::NoValue)?;
                    let v = match self.write_id(&request) {
                        Some((did, d)) => match replies {
                            Some(replies) => self.whole(c, &did, d, v, replies)?,
                            None if v.len() == d.bytes => v.to_vec(),
                            None => {
                                return Err(PlanError::Length {
                                    got: v.len(),
                                    want: d.bytes,
                                })
                            }
                        },
                        None => match p.size {
                            Some(want) if want != v.len() => {
                                return Err(PlanError::Length { got: v.len(), want })
                            }
                            _ => v.to_vec(),
                        },
                    };
                    if p.at > request.len() {
                        return Err(PlanError::Unsupported);
                    }
                    request.splice(p.at..p.at, v);
                }
                _ => return Err(PlanError::Unsupported),
            }
            out.push(Step {
                request,
                wait: s.start.delay.unwrap_or(0).max(s.delay),
                answers: s.start.answers.clone(),
                again: s.again.clone(),
            });
        }
        if out.is_empty() {
            return Err(PlanError::Nothing);
        }
        Ok(out)
    }

    /// All bytes of a `2E` value. When the command changes only a part of
    /// it, the rest comes from the value read before.
    fn whole(
        &self,
        c: &Command,
        did: &str,
        d: &crate::ecu::DataId,
        v: &[u8],
        replies: &Replies,
    ) -> Result<Vec<u8>, PlanError> {
        let mut parts: Vec<&String> = c
            .shows
            .iter()
            .filter_map(|i: &Item| self.values.get(i)?.calc.as_ref()?.as_ref().ok())
            .flat_map(|f| f.names())
            .filter(|n| d.places.contains_key(*n))
            .collect();
        parts.sort();
        parts.dedup();
        let part = match parts.as_slice() {
            [one] => Some(*one),
            // nothing shown: a value with a single field is not ambiguous
            [] if d.places.len() == 1 => d.places.keys().next(),
            _ => None,
        };
        let field = part.and_then(|n| Some((self.mnemonics.get(n)?, d.places.get(n)?)));
        // a VIN with its check sum fills more than the field of the VIN
        let vin = v.len() == d.bytes && v.len() == 19 && c.input == Input::Free;
        match field {
            Some((m, p)) if m.bits < d.bytes * 8 && !vin => {
                let id = crate::hex_bytes(did).unwrap_or_default();
                let mut read = vec![0x22];
                read.extend(&id);
                let mut head = vec![0x62];
                head.extend(&id);
                let mut now = replies
                    .get(&read)
                    .and_then(|r| r.strip_prefix(head.as_slice()))
                    .filter(|r| r.len() >= d.bytes)
                    .ok_or(PlanError::NoCurrent)?[..d.bytes]
                    .to_vec();
                paste(m, p, &mut now, v).ok_or(PlanError::TooBig)?;
                Ok(now)
            }
            _ if v.len() == d.bytes => Ok(v.to_vec()),
            _ => Err(PlanError::Length {
                got: v.len(),
                want: d.bytes,
            }),
        }
    }
}

/// Sends one request and gives its answer.
pub type Send<'a> = dyn FnMut(&[u8]) -> Result<Vec<u8>, String> + 'a;

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// status number of the last reply, "" when it has none
    Done(String),
    /// the module refused a request
    Refused(Vec<u8>),
    /// a reply the data does not know
    Unexpected(Vec<u8>),
    /// the user stopped it
    Stopped,
    /// it kept saying "still working"
    TooLong,
    /// no reply
    Failed(String),
    /// it broke off, and the module did not accept the request that ends
    /// what was started
    LeftOn(Vec<u8>),
}

/// Longest a module may say "still working".
const MAX_AGAIN: usize = 100;

/// What a request drives: an output, or a routine.
fn drives(r: &[u8]) -> Option<&[u8]> {
    match r {
        [0x2F, a @ ..] if a.len() > 2 => Some(&a[..2]),
        [0x30, a @ ..] if !a.is_empty() => Some(&a[..1]),
        // the standard routine control has start, stop, result
        [0x31, 0x01, a @ ..] if a.len() > 1 => Some(&a[..2]),
        [0x31, a @ ..] if !a.is_empty() => Some(&a[..1]),
        _ => None,
    }
}

/// Does `r` belong to the same output or routine, as its end?
fn ends(r: &[u8], start: &[u8]) -> bool {
    let Some(what) = drives(start) else {
        return false;
    };
    match r {
        [0x32, a @ ..] => a.starts_with(what),
        [0x31, 0x02, a @ ..] => start.starts_with(&[0x31, 0x01]) && a.starts_with(what),
        [0x2F | 0x30, ..] => r[0] == start[0] && drives(r) == Some(what),
        _ => false,
    }
}

/// What is still to be sent when a command breaks off. The steps of a command
/// leave everything they drove at rest: for every output that was driven, the
/// last request about it is the one that ends it.
fn at_rest(done: &[&Step], left: &[Step]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for s in done {
        let end = left.iter().rev().find(|x| ends(&x.request, &s.request));
        let Some(end) = end.map(|x| &x.request) else {
            continue;
        };
        // the same request once more would only do it again
        let last = done
            .iter()
            .rev()
            .find(|d| drives(&d.request) == drives(&s.request));
        if last.is_some_and(|d| d.request == *end) || out.contains(end) {
            continue;
        }
        out.push(end.clone());
    }
    out
}

/// Run the steps. `send` sends one request, `wait` waits and returns false as
/// soon as the user wants to stop. After a stop or an error only the requests
/// that end what was started are still sent, so that nothing is left running.
pub fn run(steps: &[Step], send: &mut Send, wait: &mut dyn FnMut(u64) -> bool) -> Outcome {
    let mut end = Outcome::Done(String::new());
    let mut done: Vec<&Step> = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        let mut started = false;
        let r = step(s, send, wait, &mut started);
        if started {
            done.push(s);
        }
        match r {
            Ok(status) => end = Outcome::Done(status),
            Err(o) => {
                end = o;
                for q in at_rest(&done, &steps[i + 1..]) {
                    let good = |r: Result<Vec<u8>, String>| {
                        r.is_ok_and(|r| r.first() == Some(&q[0].wrapping_add(0x40)))
                    };
                    if !good(send(&q)) && !good(send(&q)) {
                        return Outcome::LeftOn(q);
                    }
                }
                break;
            }
        }
    }
    end
}

fn step(
    s: &Step,
    send: &mut Send,
    wait: &mut dyn FnMut(u64) -> bool,
    started: &mut bool,
) -> Result<String, Outcome> {
    let first = send(&s.request);
    // without an answer it can still have worked
    *started |= !matches!(&first, Ok(r) if r.first() == Some(&0x7F));
    let mut reply = first.map_err(Outcome::Failed)?;
    let mut status = judge(&s.request, &s.answers, &reply)?;
    let mut n = 0;
    while status.busy {
        let Some(again) = &s.again else { break };
        if n >= MAX_AGAIN {
            return Err(Outcome::TooLong);
        }
        n += 1;
        if !wait(again.delay.unwrap_or(s.wait).max(100)) {
            return Err(Outcome::Stopped);
        }
        reply = send(&again.request).map_err(Outcome::Failed)?;
        status = judge(&again.request, &again.answers, &reply)?;
    }
    if s.wait > 0 && !wait(s.wait) {
        return Err(Outcome::Stopped);
    }
    Ok(status.status)
}

fn judge(request: &[u8], answers: &[Answer], reply: &[u8]) -> Result<Answer, Outcome> {
    if reply.first() == Some(&0x7F) {
        return Err(Outcome::Refused(reply.to_vec()));
    }
    // the longest beginning that fits says the most
    if let Some(a) = answers
        .iter()
        .filter(|a| !a.bytes.is_empty() && reply.starts_with(&a.bytes))
        .max_by_key(|a| a.bytes.len())
    {
        return Ok(a.clone());
    }
    let positive = request.first().map(|s| s.wrapping_add(0x40)) == reply.first().copied();
    if answers.is_empty() && positive {
        return Ok(Answer::default());
    }
    Err(Outcome::Unexpected(reply.to_vec()))
}

/// Opening the session of a control unit: only the sessions that read-only
/// mode knows as safe.
pub fn session_start(u: &Unit) -> Option<Vec<u8>> {
    (u.start.first() == Some(&0x10) && ddt_core::SafetyPolicy::is_read_request(&u.start))
        .then(|| u.start.clone())
}
