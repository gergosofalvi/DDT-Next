//! The window of a guided procedure of CLIP mode. The script runs in a job on
//! the connection thread; this file shows its screens, takes the clicks to
//! it, and asks before every command with the exact bytes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use ddt_clip::command::{self, Outcome, Step};
use ddt_clip::ecu::Command;
use ddt_clip::script::{self, Action, End, Host, RowKind, Sent, View};
use slint::VecModel;

use super::*;
use crate::clip::{bytes_of, outcome_text, Bus, Identity, Link};

/// From the window to the running script.
pub enum Msg {
    Do(Action),
    Answer(i64),
}

/// Numbers of the buttons under the question before a command.
const SEND: i64 = 1;
const STOP: i64 = 0;

thread_local! {
    /// Lines of the window. They are changed in place, so a field that is
    /// being typed in keeps its cursor.
    static ROWS: RefCell<Rc<VecModel<ClipStepRow>>> = RefCell::default();
}

struct Window<'a, 'b> {
    bus: &'a Bus<'b>,
    link: &'a Link,
    from_user: Receiver<Msg>,
    /// what the user typed last, by field
    typed: HashMap<String, String>,
    alive: Instant,
    /// why it had to end
    problem: Option<String>,
}

impl Window<'_, '_> {
    /// The next message; None when there was none until then. Keeps the
    /// session of the control unit open meanwhile.
    fn next(&mut self, wait: Option<Duration>) -> Option<Msg> {
        let end = wait.map(|w| Instant::now() + w);
        loop {
            if self.bus.env.stopped() || self.bus.lost() {
                return Some(Msg::Do(Action::Exit));
            }
            let step = Duration::from_millis(50);
            let left = end.map_or(step, |e| e.saturating_duration_since(Instant::now()));
            match self.from_user.recv_timeout(left.min(step)) {
                Ok(m) => return Some(m),
                Err(RecvTimeoutError::Disconnected) => return Some(Msg::Do(Action::Exit)),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if end.is_some_and(|e| e <= Instant::now()) {
                return None;
            }
            let q = &self.link.unit.keep_alive;
            if self.alive.elapsed() > Duration::from_secs(2) && SafetyPolicy::is_read_request(q) {
                self.alive = Instant::now();
                let _ = self.bus.ask(q, false);
            }
        }
    }

    /// Show a question and wait for its button; None when the user closes
    /// the procedure.
    fn question(
        &mut self,
        kind: i32,
        title: String,
        text: String,
        bytes: String,
        buttons: Vec<(i64, String)>,
    ) -> Option<i64> {
        // clicks from before the question are not its answer
        while self.from_user.try_recv().is_ok() {}
        let known: Vec<i64> = buttons.iter().map(|b| b.0).collect();
        post(move |a| {
            let ui = a.ui();
            let c = Clip::get(&ui);
            c.set_ask_title(ss(title));
            c.set_ask_text(ss(text));
            c.set_ask_bytes(ss(bytes));
            c.set_ask_buttons(steps(buttons.into_iter().map(|(i, t)| (i, t, true))));
            c.set_procedure_ask(kind);
        });
        let answer = loop {
            match self.next(None) {
                Some(Msg::Answer(n)) if known.contains(&n) => break Some(n),
                None | Some(Msg::Do(Action::Exit)) => break None,
                _ => {}
            }
        };
        post(|a| Clip::get(&a.ui()).set_procedure_ask(0));
        answer
    }
}

fn steps(l: impl Iterator<Item = (i64, String, bool)>) -> ModelRc<ClipStepButton> {
    let l: Vec<ClipStepButton> = l
        .map(|(id, label, enabled)| ClipStepButton {
            id: id as i32,
            label: ss(label),
            enabled,
        })
        .collect();
    ModelRc::new(VecModel::from(l))
}

fn note(text: String) {
    post(move |a| Clip::get(&a.ui()).set_procedure_note(ss(text)));
}

impl Host for Window<'_, '_> {
    fn read(&mut self, q: &[u8]) -> Option<Vec<u8>> {
        self.alive = Instant::now();
        self.bus.ask(q, false).ok()
    }

    fn send(&mut self, cmd: &Command, plan: &[Step]) -> Sent {
        let mut text = vec![cmd.label.clone()];
        if plan
            .iter()
            .any(|s| SafetyPolicy::danger(&s.request).is_some())
        {
            text.push(format!(
                "⚠  {}",
                tr("One of these requests can erase the control unit or make it unusable.")
            ));
        }
        if !cmd.before.is_empty() {
            text.push(cmd.before.clone());
        }
        let answer = self.question(
            2,
            tr("The procedure wants to send this to the car"),
            text.join("\n"),
            bytes_of(plan),
            vec![(STOP, tr("Stop the procedure")), (SEND, tr("Send"))],
        );
        if answer != Some(SEND) {
            return Sent::Stop;
        }
        note(trf("Sending: {}", &[&cmd.label]));
        let end = command::run(
            plan,
            &mut |q| {
                // only the bytes of the question count as confirmed
                let shown = plan
                    .iter()
                    .any(|s| s.request == q || s.again.as_ref().is_some_and(|a| a.request == q));
                self.bus.ask(q, shown)
            },
            &mut |ms| self.bus.wait(&self.link.unit, ms),
        );
        self.alive = Instant::now();
        let (_, text) = outcome_text(cmd, &end);
        note(format!("{}: {text}", cmd.label));
        match end {
            Outcome::Done(_) => Sent::Done,
            Outcome::Refused(b) => Sent::Refused(b.get(2).copied()),
            Outcome::Unexpected(_) => Sent::Refused(None),
            // it is not known in what state the module is: do not go on
            Outcome::Stopped | Outcome::LeftOn(_) | Outcome::TooLong | Outcome::Failed(_) => {
                self.problem = Some(format!("{}: {text}", cmd.label));
                Sent::Stop
            }
        }
    }

    fn show(&mut self, v: &View) {
        let v = v.clone();
        // the field already shows what was typed, perhaps more by now
        let own: Vec<bool> = v
            .rows
            .iter()
            .map(|r| r.kind == RowKind::Edit && self.typed.get(&r.id) == Some(&r.text))
            .collect();
        post(move |a| {
            let ui = a.ui();
            let c = Clip::get(&ui);
            c.set_procedure_title(ss(&v.title));
            c.set_procedure_buttons(steps(v.buttons.iter().map(|b| {
                let label = b.label.clone().unwrap_or_else(|| match b.id {
                    0 => tr("« Back"),
                    1 => tr("Next »"),
                    2 => tr("Confirm"),
                    3 => tr("Finish"),
                    n => n.to_string(),
                });
                (b.id, label, b.enabled)
            })));
            ROWS.with_borrow(|rows| {
                for (i, r) in v.rows.iter().enumerate() {
                    let old = rows.row_data(i).filter(|o| o.id == r.id.as_str());
                    let same = old.as_ref().filter(|o| {
                        o.items.row_count() == r.items.len()
                            && o.items.iter().zip(&r.items).all(|(a, b)| a == b.as_str())
                    });
                    let new = ClipStepRow {
                        id: ss(&r.id),
                        kind: match r.kind {
                            RowKind::Text => 0,
                            RowKind::Edit => 1,
                            RowKind::Choice => 2,
                            RowKind::Push => 3,
                            RowKind::Progress => 4,
                            RowKind::Lamp => 5,
                        },
                        text: match &old {
                            Some(o) if own[i] => o.text.clone(),
                            _ => ss(&r.text),
                        },
                        enabled: r.enabled,
                        items: match same {
                            Some(o) => o.items.clone(),
                            None => ModelRc::new(VecModel::from(
                                r.items.iter().map(ss).collect::<Vec<_>>(),
                            )),
                        },
                        choice: r.index.map_or(-1, |i| i as i32),
                        level: r.level,
                    };
                    if i >= rows.row_count() {
                        rows.push(new);
                    } else if rows.row_data(i).as_ref() != Some(&new) {
                        rows.set_row_data(i, new);
                    }
                }
                while rows.row_count() > v.rows.len() {
                    rows.remove(rows.row_count() - 1);
                }
            });
        });
    }

    fn ask(&mut self, title: &str, text: &str, buttons: &[i64]) -> Option<i64> {
        let name = |n: i64| match n {
            1 => tr("OK"),
            2 => tr("Cancel"),
            3 => tr("Yes"),
            4 => tr("No"),
            5 => tr("Abort"),
            6 => tr("Try again"),
            7 => tr("Ignore"),
            n => n.to_string(),
        };
        let buttons = buttons.iter().map(|b| (*b, name(*b))).collect();
        self.question(1, title.into(), text.into(), String::new(), buttons)
    }

    fn action(&mut self, wait: Option<Duration>) -> Option<Action> {
        match self.next(wait)? {
            Msg::Do(a) => {
                if let Action::Edit(id, text, _) = &a {
                    self.typed.insert(id.clone(), text.clone());
                }
                Some(a)
            }
            // an answer that came too late: nothing happens
            Msg::Answer(_) if wait.is_some() => None,
            Msg::Answer(_) => Some(Action::Button(-1)),
        }
    }

    fn wait(&mut self, ms: u64) -> bool {
        self.bus.wait(&self.link.unit, ms)
    }
}

impl App {
    pub(crate) fn wire_procedure(self: &Rc<Self>) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        ROWS.with_borrow(|r| c.set_procedure_rows(ModelRc::from(r.clone())));
        macro_rules! on {
            ($m:ident, |$($x:ident),*| $e:expr) => {{
                let a = self.clone();
                c.$m(move |$($x),*| a.procedure_msg($e));
            }};
        }
        on!(on_procedure_button, |i| Msg::Do(Action::Button(i.into())));
        on!(on_procedure_edit, |id, t, enter| Msg::Do(Action::Edit(
            id.to_string(),
            t.to_string(),
            enter
        )));
        on!(on_procedure_choose, |id, i| Msg::Do(Action::Choose(
            id.to_string(),
            usize::try_from(i).unwrap_or(usize::MAX)
        )));
        on!(on_procedure_push, |id| Msg::Do(Action::Push(
            id.to_string()
        )));
        on!(on_procedure_answer, |n| Msg::Answer(n.into()));
        let a = self.clone();
        c.on_procedure_close(move || a.conn.stop_job());
    }

    fn procedure_msg(&self, m: Msg) {
        if let Some(tx) = &self.st.borrow().clip.procedure {
            let _ = tx.send(m);
        }
    }

    /// Run the chosen procedure. The window stays until it ends.
    pub(crate) fn clip_procedure(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let Some((ecu, cmd, link)) = self.clip_chosen() else {
            return;
        };
        let Some(script) = cmd.script.clone() else {
            return;
        };
        if script.sends()
            && (!crate::clip::CLIP_WRITES || self.st.borrow().policy.mode != SafetyMode::Expert)
        {
            return;
        }
        c.set_understood(false);
        c.set_outcome(ss(""));
        self.begin(trf("Guided procedure: {}", &[&cmd.label]));
        let (tx, rx) = channel();
        let started = self.clip_job(
            move |bus| {
                bus.enter(&link)?;
                if bus.identify(&link.unit)? != Identity::Same {
                    return Err(tr(
                        "The control unit did not identify itself as this one. Nothing was sent.",
                    ));
                }
                let mut w = Window {
                    bus,
                    link: &link,
                    from_user: rx,
                    typed: HashMap::new(),
                    alive: Instant::now(),
                    problem: None,
                };
                let end = script::run(&script, &ecu, &mut w);
                match (w.problem, end) {
                    (Some(p), _) => Err(p),
                    (_, End::Finished) => Ok(tr("The procedure ended.")),
                    (_, End::Closed) if bus.lost() => {
                        Err(tr("The connection to the adapter was lost."))
                    }
                    (_, End::Closed) => Ok(tr("The procedure was closed.")),
                    (_, End::Broken(e)) => Err(trf("The procedure cannot go on: {}", &[&e])),
                }
            },
            move |a, r| {
                let ui = a.ui();
                let c = Clip::get(&ui);
                a.st.borrow_mut().clip.procedure = None;
                c.set_procedure(false);
                c.set_procedure_ask(0);
                let (ok, text) = match r {
                    Ok(t) => (true, t),
                    Err(t) => (false, t),
                };
                a.log(if ok { journal::OK } else { journal::ERROR }, text.clone());
                c.set_outcome(ss(text));
                c.set_outcome_ok(ok);
            },
        );
        if started {
            ROWS.with_borrow(|r| r.set_vec(Vec::new()));
            self.st.borrow_mut().clip.procedure = Some(tx);
            c.set_procedure_title(ss(&cmd.label));
            c.set_procedure_note(ss(""));
            c.set_procedure_buttons(ModelRc::default());
            c.set_procedure_ask(0);
            c.set_procedure(true);
        }
    }
}
