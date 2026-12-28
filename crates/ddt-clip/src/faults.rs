//! Fault codes of a control unit.

use crate::db::FaultKind;
use crate::ecu::{Calc, Ecu, Fault};
use crate::eval::{meaning, Replies};
use crate::formula::{Formula, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Presence {
    /// it is there now
    Present,
    /// it was there and is stored
    Stored,
    /// the module sent a code that is not in the data
    Unknown,
    /// the module sent it, but by its status it is not a fault
    Ignored,
}

/// A fault the module reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// name in [`Ecu::faults`]; None for an unknown code
    pub fault: Option<String>,
    /// bytes that name the fault in requests about it
    pub dtc: Vec<u8>,
    pub status: Option<u8>,
    pub presence: Presence,
    /// "short circuit to ground"
    pub character: String,
}

impl Found {
    /// Number of the fault as shown: "9595" or "9595-93".
    pub fn number(&self) -> String {
        match self.dtc.as_slice() {
            [a, b, t] => format!("{a:02X}{b:02X}-{t:02X}"),
            d => crate::hex_text(d),
        }
    }
}

fn good(c: &Option<Calc>) -> Option<&Formula> {
    c.as_ref()?.as_ref().ok()
}

impl Ecu {
    /// Requests that have to be sent to know the faults.
    pub fn fault_requests(&self) -> Vec<Vec<u8>> {
        match self.faults_as {
            FaultKind::StdA | FaultKind::StdB | FaultKind::Uds => {
                let r = &self.fault_request;
                let ok = matches!(r.first(), Some(0x17..=0x19));
                if ok {
                    vec![r.clone()]
                } else {
                    Vec::new()
                }
            }
            FaultKind::FailFlag => {
                let f: Vec<&Formula> = self
                    .faults
                    .values()
                    .flat_map(|f| [&f.exists, &f.period, &f.character])
                    .filter_map(good)
                    .collect();
                self.formula_requests(&f, None)
            }
            FaultKind::None => Vec::new(),
        }
    }

    /// The faults in the replies to [`Ecu::fault_requests`]. `Err` when the
    /// module gave no usable answer: that does not mean "no faults".
    pub fn found_faults(&self, replies: &Replies) -> Result<Vec<Found>, String> {
        let mut out = match self.faults_as {
            FaultKind::StdA => self.listed(replies, 2, 3)?,
            FaultKind::StdB | FaultKind::Uds => self.listed(replies, 3, 4)?,
            FaultKind::FailFlag => self.flagged(replies)?,
            FaultKind::None => {
                return Err("no fault codes are known for this control unit".into());
            }
        };
        out.sort_by_key(|f| f.presence);
        Ok(out)
    }

    fn listed(&self, replies: &Replies, head: usize, size: usize) -> Result<Vec<Found>, String> {
        let reply = replies
            .get(&self.fault_request)
            .filter(|r| !r.is_empty())
            .ok_or("no answer")?;
        let sid = self.fault_request.first().copied().unwrap_or(0);
        if reply.len() < head || reply[0] != sid.wrapping_add(0x40) {
            return Err(crate::hex_text(reply));
        }
        let records = &reply[head..];
        // the older form tells how many there are, the rest is filling
        let count = if size == 3 {
            usize::from(reply[1])
        } else {
            usize::MAX
        };
        let mut out: Vec<Found> = Vec::new();
        for r in records.chunks_exact(size).take(count) {
            if r[0] == 0 && r[1] == 0 {
                continue;
            }
            // formulas look at the first record of a list
            let mut one = reply[..head].to_vec();
            one.extend(r);
            let f = self.judge(r, &one);
            if !out.contains(&f) {
                out.push(f);
            }
        }
        Ok(out)
    }

    fn judge(&self, record: &[u8], reply: &[u8]) -> Found {
        let number = u16::from_be_bytes([record[0], record[1]]);
        let status = record.last().copied();
        let dtc = record[..record.len() - 1].to_vec();
        let mut best: Option<Found> = None;
        // one number can stand for several faults, told apart by the type
        for (name, f) in self.faults.iter().filter(|(_, f)| f.dtc == Some(number)) {
            let run = |c: &Option<Calc>| self.record_value(good(c)?, reply);
            let found = Found {
                fault: Some(name.clone()),
                dtc: dtc.clone(),
                status,
                presence: presence(f, &run),
                character: character(f, &run),
            };
            if best.as_ref().is_none_or(|b| found.presence < b.presence) {
                best = Some(found);
            }
        }
        best.unwrap_or(Found {
            fault: None,
            dtc,
            status,
            presence: Presence::Unknown,
            character: String::new(),
        })
    }

    /// Value of a formula about one fault record.
    fn record_value(&self, f: &Formula, reply: &[u8]) -> Option<Value> {
        f.eval(&|name| {
            let m = self.mnemonics.get(name)?;
            let place = m
                .services
                .iter()
                .find_map(|s| self.services.get(s)?.places.get(name))?;
            Some(Value::Raw(crate::eval::cut(m, place, reply)?))
        })
    }

    fn flagged(&self, replies: &Replies) -> Result<Vec<Found>, String> {
        let requests = self.fault_requests();
        let answered = |r: &Vec<u8>| {
            replies
                .get(r)
                .is_some_and(|a| a.first().is_some_and(|b| *b != 0x7F))
        };
        if !requests.iter().any(answered) {
            return Err("no answer".into());
        }
        let mut out = Vec::new();
        for (name, f) in &self.faults {
            let run = |c: &Option<Calc>| self.run(good(c)?, replies, None);
            // without a period it cannot be told whether it is there
            if good(&f.period).is_none() || run(&f.exists).and_then(|v| v.num()).is_none() {
                continue;
            }
            let p = presence(f, &run);
            if matches!(p, Presence::Present | Presence::Stored) {
                out.push(Found {
                    fault: Some(name.clone()),
                    dtc: Vec::new(),
                    status: None,
                    presence: p,
                    character: character(f, &run),
                });
            }
        }
        Ok(out)
    }

    /// Lines of help for a fault: those of its character, else all.
    pub fn fault_help(&self, f: &Found) -> Vec<String> {
        let Some(d) = f.fault.as_ref().and_then(|n| self.faults.get(n)) else {
            return Vec::new();
        };
        let own: Vec<String> = d
            .help
            .iter()
            .filter(|l| {
                !f.character.is_empty()
                    && l.split(':').next().map(str::trim) == Some(f.character.as_str())
            })
            .cloned()
            .collect();
        if own.is_empty() {
            d.help.clone()
        } else {
            own
        }
    }
}

fn presence(f: &Fault, run: &dyn Fn(&Option<Calc>) -> Option<Value>) -> Presence {
    let num = |c| run(c).and_then(|v: Value| v.num());
    if num(&f.exists) == Some(0.0) {
        return Presence::Ignored;
    }
    match (f.period.is_some(), num(&f.period)) {
        (true, Some(1.0)) => Presence::Present,
        (true, Some(0.0)) => Presence::Ignored,
        _ => Presence::Stored,
    }
}

fn character(f: &Fault, run: &dyn Fn(&Option<Calc>) -> Option<Value>) -> String {
    let n = run(&f.character).and_then(|v| v.num());
    meaning(&f.meanings, n)
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .unwrap_or_default()
}
