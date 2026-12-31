//! CLIP mode: control units, faults, values and commands with the data of
//! the user's own CLIP folder.
//!
//! This version only reads, see [`CLIP_WRITES`]: commands are worked out and
//! shown, but nothing that changes the car leaves CLIP mode.
//!
//! What keeps the user safe:
//! - values, identifications and faults are only ever read;
//! - a command goes out only in expert mode, only after its own question with
//!   the exact bytes, and only when the control unit has just identified
//!   itself as the one the data is for;
//! - what is sent is what was shown: the command is worked out again from
//!   fresh values right before sending, and any difference stops it.

use std::cell::RefCell as Cell;
use std::sync::{Arc, Mutex};

use ddt_clip::command::{self, Format, Outcome, PlanError, Step};
use ddt_clip::db::{ClipDb, Unit, Vehicle, VehicleRef};
use ddt_clip::ecu::{Command, Ecu, Input, Item, Kind};
use ddt_clip::eval::Replies;
use ddt_clip::faults::{Found, Presence};
use ddt_transport::DiagSession;

use super::*;
use crate::clip_backup;
use crate::clip_demo::{ClipDemo, Memory};
use crate::conn::JobEnv;
use crate::module::refusal;

/// CLIP mode may write. Off until commands were tested on real cars; it is
/// checked where a request leaves CLIP mode, not only in the window.
pub(crate) const CLIP_WRITES: bool = false;

/// May CLIP mode send this request at all?
fn may_send(q: &[u8]) -> bool {
    CLIP_WRITES || SafetyPolicy::is_read_request(q)
}

/// Rows of "all of the vehicle" start here, found ones at 0.
const ALL: usize = 100_000;

/// How a control unit is reached.
#[derive(Clone)]
pub(crate) struct Link {
    pub(crate) unit: Arc<Unit>,
    tx: String,
    rx: String,
    speed: CanSpeed,
}

#[derive(Clone)]
struct FoundUnit {
    addr: String,
    /// None: something answers there, but no control unit of the data fits
    unit: Option<(Arc<Unit>, u32)>,
    faults: Option<usize>,
}

struct OpenUnit {
    ecu: Arc<Ecu>,
    /// None: no CAN identifiers for it
    link: Option<Link>,
    replies: Replies,
    found: Vec<Found>,
    /// rows of the fault list: fault name, index in `found`
    fault_rows: Vec<(Option<String>, Option<usize>)>,
    groups: Vec<Vec<Item>>,
    commands: Vec<String>,
    /// the chosen command, the values read for it, what it would send
    command: Option<String>,
    now: Replies,
    steps: Option<Vec<Step>>,
    /// choices of a form
    picks: Vec<Option<usize>>,
}

/// Result of the automatic test: identity, requests, replies, faults, stopped.
type Tested = Result<(Identity, Vec<Vec<u8>>, Replies, Option<Vec<Found>>, bool), String>;

#[derive(Default)]
pub struct ClipState {
    pub mode: bool,
    db: Option<Arc<ClipDb>>,
    vehicle: Option<Arc<Vehicle>>,
    /// number of the vehicle in the folder
    number: Option<String>,
    found: Vec<FoundUnit>,
    open: Option<OpenUnit>,
    demo: Option<Arc<Mutex<Memory>>>,
    /// picked while the automatic test of another one was running
    next: Option<usize>,
    /// where the last automatic backup is
    backup: Option<PathBuf>,
    /// the running guided procedure
    pub(crate) procedure: Option<std::sync::mpsc::Sender<crate::clip_procedure::Msg>>,
}

/// What identification said.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Identity {
    Same = 1,
    Other = 2,
}

/// Work with the control unit in a job.
pub(crate) struct Bus<'a> {
    s: Cell<&'a mut DiagSession>,
    pub(crate) env: &'a JobEnv<'a>,
}

impl Bus<'_> {
    /// One request; the user confirmed exactly these bytes when `confirmed`.
    pub(crate) fn ask(&self, q: &[u8], confirmed: bool) -> Result<Vec<u8>, String> {
        if !may_send(q) {
            return Err(tr("CLIP mode is read-only in this version."));
        }
        let mut s = self.s.borrow_mut();
        let r = if confirmed {
            s.request_confirmed(q)
        } else {
            s.request(q)
        };
        self.env.flush(&mut s);
        r.map_err(|e| e.to_string())
    }

    pub(crate) fn lost(&self) -> bool {
        self.s.borrow().lost().is_some()
    }

    /// Select it and open its diagnostic session. `Err`: it does not answer.
    pub(crate) fn enter(&self, l: &Link) -> Result<(), String> {
        self.s
            .borrow_mut()
            .select_can(&l.unit.doc, &l.tx, &l.rx, l.speed)
            .map_err(|e| e.to_string())?;
        if let Some(q) = command::session_start(&l.unit) {
            self.ask(&q, false)?;
        }
        Ok(())
    }

    /// Does the control unit say it is this one?
    pub(crate) fn identify(&self, u: &Unit) -> Result<Identity, String> {
        let mut replies = Replies::new();
        let mut last = tr("no answer");
        for i in &u.idents {
            if !replies.contains_key(&i.request) {
                match self.ask(&i.request, false) {
                    Ok(r) => {
                        replies.insert(i.request.clone(), r);
                    }
                    Err(e) => last = e,
                }
            }
        }
        if replies.is_empty() && !u.idents.is_empty() {
            return Err(last);
        }
        Ok(if u.identified(&|q| replies.get(q).cloned()) {
            Identity::Same
        } else {
            Identity::Other
        })
    }

    /// Send reads; what gets no answer is left out.
    fn read(&self, requests: Vec<Vec<u8>>) -> Replies {
        let mut out = Replies::new();
        for q in requests {
            if self.env.stopped() || self.lost() {
                break;
            }
            if let Ok(r) = self.ask(&q, false) {
                out.insert(q, r);
            }
        }
        out
    }

    /// Wait, and keep the session of the control unit open meanwhile.
    pub(crate) fn wait(&self, u: &Unit, mut ms: u64) -> bool {
        while ms > 0 {
            let part = ms.min(2000);
            if !self.env.wait(part) {
                return false;
            }
            ms -= part;
            if ms > 0 && SafetyPolicy::is_read_request(&u.keep_alive) {
                let _ = self.ask(&u.keep_alive, false);
            }
        }
        true
    }
}

/// Identify what is fitted at one address.
fn find_at(bus: &Bus, units: &[(Link, u32)]) -> Result<Vec<(Arc<Unit>, u32)>, String> {
    let Some((first, _)) = units.first() else {
        return Err(String::new());
    };
    let start = |l: &Link| command::session_start(&l.unit);
    let mut starts: Vec<Option<Vec<u8>>> = Vec::new();
    for (l, _) in units {
        if !starts.contains(&start(l)) {
            starts.push(start(l));
        }
    }
    bus.s
        .borrow_mut()
        .select_can(&first.unit.address, &first.tx, &first.rx, first.speed)
        .map_err(|e| e.to_string())?;
    let mut good = Replies::new();
    let mut answered = false;
    for st in starts {
        if let Some(q) = &st {
            // silence: nothing is fitted there
            bus.ask(q, false)?;
            answered = true;
        }
        let mut asked: Vec<&[u8]> = Vec::new();
        let mut found: Vec<(Arc<Unit>, u32)> = Vec::new();
        for (l, family) in units.iter().filter(|(l, _)| start(l) == st) {
            let mut fits = !l.unit.idents.is_empty();
            for i in &l.unit.idents {
                if !fits || bus.env.stopped() {
                    fits = false;
                    break;
                }
                if !good.contains_key(&i.request) && !asked.contains(&i.request.as_slice()) {
                    asked.push(&i.request);
                    match bus.ask(&i.request, false) {
                        Ok(r) => {
                            answered = true;
                            if r.first() != Some(&0x7F) {
                                good.insert(i.request.clone(), r);
                            }
                        }
                        Err(e) if !answered => return Err(e),
                        Err(_) => {}
                    }
                }
                fits = good.get(&i.request).is_some_and(|r| i.matches(r));
            }
            if !fits {
                continue;
            }
            let bytes = |u: &Unit| u.idents.iter().map(|i| i.bytes.len()).sum::<usize>();
            // one of each family: the one that is described most exactly
            match found.iter_mut().find(|(_, f)| f == family) {
                Some(o) if bytes(&o.0) >= bytes(&l.unit) => {}
                Some(o) => o.0 = l.unit.clone(),
                None => found.push((l.unit.clone(), *family)),
            }
        }
        if !found.is_empty() || bus.env.stopped() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// "0745" as the adapters want it: three digits, or eight for a 29-bit one.
pub fn can_id(id: &str) -> String {
    match u32::from_str_radix(id, 16) {
        Ok(n) if n <= 0x7FF => format!("{n:03X}"),
        Ok(n) => format!("{n:08X}"),
        Err(_) => id.to_string(),
    }
}

fn is_fault(f: &Found) -> bool {
    matches!(
        f.presence,
        Presence::Present | Presence::Stored | Presence::Unknown
    )
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn has(text: &str, filter: &str) -> bool {
    let text = text.to_lowercase();
    filter
        .to_lowercase()
        .split_whitespace()
        .all(|w| text.contains(w))
}

fn plan_error(e: &PlanError) -> String {
    match e {
        PlanError::Scenario => tr("guided procedure, not available yet"),
        PlanError::Nothing => tr("the data has no request for it"),
        PlanError::NoValue => tr("Choose or type the new value."),
        PlanError::Length { got, want } => {
            trf("The value has {} bytes, the module wants {}.", &[got, want])
        }
        PlanError::TooBig => tr("The value does not fit."),
        PlanError::NoCurrent => {
            tr("The present value could not be read, so the rest of it would be lost.")
        }
        PlanError::Unsupported => tr("needs a security code or another parameter"),
        PlanError::BadInput(t) => trf("Not a valid value: {}", &[t]),
    }
}

/// Why a command can never be sent with this data; None when it can.
fn never(e: &Ecu, c: &Command) -> Option<PlanError> {
    if c.form.is_some() || c.script.is_some() {
        return None;
    }
    let now = e
        .plan_reads(c)
        .into_iter()
        .map(|q| {
            let mut a = q.clone();
            a[0] = a[0].wrapping_add(0x40);
            a.resize(a.len() + 80, 0);
            (q, a)
        })
        .collect();
    let value = match &c.input {
        Input::None => None,
        Input::Choice(l) => l.first().and_then(|v| ddt_clip::hex_bytes(&v.0)),
        Input::Free => Some(vec![0; e.input_len(c).unwrap_or(1)]),
    };
    e.plan(c, value.as_deref(), &now).err().filter(|e| {
        matches!(
            e,
            PlanError::Scenario | PlanError::Nothing | PlanError::Unsupported
        )
    })
}

/// Text languages of the folder that fit a language of the application.
fn languages_for(code: &str) -> &'static [&'static str] {
    match code {
        "hu" => &["HG", "HU"],
        "de" => &["DE", "GE", "AL"],
        "fr" => &["FR"],
        "es" => &["SP", "ES"],
        "it" => &["IT"],
        "nl" => &["NL"],
        "pl" => &["PL"],
        "pt" => &["PT"],
        "ro" => &["RO"],
        "ru" => &["RU"],
        "sr" => &["SR"],
        "tr" => &["TR", "TU"],
        "cs_CZ" => &["CZ", "TC"],
        "uk_UA" => &["UA"],
        _ => &["GB", "EN"],
    }
}

fn group_name(g: &str) -> String {
    match g {
        "AC" => tr("Actuator tests"),
        "CF" => tr("Configuration"),
        "VP" => tr("Vehicle parameters"),
        "RZ" => tr("Resets"),
        _ => tr("Guided procedures"),
    }
}

/// The CLIP folder in the first of these languages it has.
pub fn open_folder(wanted: &[String]) -> Option<Result<ClipDb, ddt_clip::ClipError>> {
    ClipDb::find(&config::data_folder()).map(|root| {
        let mut db = ClipDb::open(&root, &wanted[0])?;
        let pick = wanted
            .iter()
            .find(|w| db.languages.iter().any(|l| l.eq_ignore_ascii_case(w)));
        if let Some(l) = pick {
            db.set_language(l)?;
        }
        Ok::<_, ddt_clip::ClipError>(db)
    })
}

impl ClipState {
    /// The folder, when it is read already.
    pub fn db(&self) -> Option<Arc<ClipDb>> {
        self.db.clone()
    }
}

impl App {
    pub(crate) fn wire_clip(self: &Rc<Self>) {
        let ui = self.ui();
        let a = self.clone();
        ui.on_clip_mode_changed(move |on| a.set_clip_mode(on));
        let c = Clip::get(&ui);
        macro_rules! on {
            ($m:ident, |$a:ident $(, $x:ident)*| $e:expr) => {{
                let $a = self.clone();
                c.$m(move |$($x),*| { $e; });
            }};
        }
        on!(on_reload, |a| a.clip_load(None));
        on!(on_language_changed, |a, i| {
            let l = Clip::get(&a.ui()).get_languages().row_data(i as usize);
            a.clip_load(l.map(|l| l.to_string()))
        });
        on!(on_vehicle_search, |a, t| a.clip_vehicles(&t));
        on!(on_vehicle_picked, |a, i| a.clip_vehicle(i as usize));
        on!(on_scan, |a| a.clip_scan());
        on!(on_stop, |a| a.conn.stop_job());
        on!(on_unit_picked, |a, i| a.clip_open(i as usize));
        on!(on_units_changed, |a| a.clip_units());
        on!(on_read_tab, |a| a.clip_read());
        on!(on_tab_changed, |a| {
            Clip::get(&a.ui()).set_live(false);
            a.clip_read()
        });
        on!(on_fault_picked, |a, i| a.clip_fault(i as usize));
        on!(on_faults_changed, |a| a.clip_faults());
        on!(on_ask_clear, |a| a.clip_ask_clear());
        on!(on_group_picked, |a, i| {
            Clip::get(&a.ui()).set_group(i);
            Clip::get(&a.ui()).set_value_filter(ss(""));
            a.clip_values();
            a.clip_read()
        });
        on!(on_values_changed, |a| a.clip_values());
        on!(on_value_about, |a, i| a.clip_about(i as usize));
        on!(on_live_changed, |a| if Clip::get(&a.ui()).get_live() {
            a.clip_read()
        });
        on!(on_commands_changed, |a| a.clip_commands());
        on!(on_command_picked, |a, i| a.clip_command(i as usize));
        on!(on_input_changed, |a| a.clip_preview());
        on!(on_ask_send, |a| a.clip_ask_send());
        on!(on_send, |a| a.clip_send());
        on!(on_field_changed, |a, i, choice| {
            if let Some(o) = a.st.borrow_mut().clip.open.as_mut() {
                if let Some(p) = o.picks.get_mut(i as usize) {
                    *p = usize::try_from(choice).ok();
                }
            }
            a.clip_preview()
        });
        self.wire_procedure();
        c.set_writes(CLIP_WRITES);
        on!(on_open_backup, |a| {
            let folder = a.st.borrow().clip.backup.clone();
            if let Some(f) = folder {
                open_path(&f);
            }
        });
    }

    fn set_clip_mode(&self, on: bool) {
        {
            let st = self.st.borrow();
            if st.job || st.scanning || st.backup.is_some() || st.clip.mode == on {
                return;
            }
        }
        // each side starts without the right to write
        self.read_only_again();
        if on && self.st.borrow().backup_view.is_some() {
            self.close_backup_view();
        }
        self.st.borrow_mut().clip.mode = on;
        let ui = self.ui();
        ui.set_clip_mode(on);
        Clip::get(&ui).set_live(false);
        if on {
            if self.st.borrow().clip.db.is_none() {
                self.clip_load(None);
            }
        } else if self.live() && self.st.borrow().open.is_some() {
            // the adapter points at a control unit of this mode
            self.select_live_ecu();
        }
    }

    /// Another car, or none any more.
    pub(crate) fn clip_connection_changed(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.clip.found.clear();
            st.clip.demo = None;
            if let Some(o) = st.clip.open.as_mut() {
                o.replies.clear();
                o.found.clear();
                o.now.clear();
                o.steps = None;
            }
        }
        let ui = self.ui();
        let c = Clip::get(&ui);
        c.set_live(false);
        c.set_identity(0);
        c.set_test_status(ss(""));
        c.set_test_saved(false);
        c.set_show_confirm(false);
        c.set_status(ss(""));
        c.set_fault_status(ss(""));
        c.set_outcome(ss(""));
        self.clip_units();
        self.clip_faults();
        self.clip_values();
        self.clip_idents();
        self.clip_preview();
    }

    // ---------- the folder ----------

    fn clip_load(&self, language: Option<String>) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        if c.get_loading() || self.st.borrow().job {
            return;
        }
        c.set_loading(true);
        c.set_ready(false);
        c.set_problem(ss(""));
        let app = self.st.borrow().settings.language.clone();
        let wanted: Vec<String> = match language {
            Some(l) => vec![l],
            None => languages_for(app.as_deref().unwrap_or("en"))
                .iter()
                .map(|l| l.to_string())
                .collect(),
        };
        std::thread::spawn(move || {
            let r = open_folder(&wanted);
            post(move |a| a.clip_loaded(r));
        });
    }

    fn clip_loaded(&self, r: Option<Result<ClipDb, ddt_clip::ClipError>>) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        c.set_loading(false);
        let db = match r {
            None => return,
            Some(Err(e)) => {
                self.log(
                    journal::ERROR,
                    trf("Cannot read the CLIP folder: {}", &[&e]),
                );
                c.set_problem(ss(e.to_string()));
                return;
            }
            Some(Ok(db)) => db,
        };
        self.log(
            journal::OK,
            trf(
                "CLIP folder read: {} control units, {} vehicles, language {}",
                &[&db.unit_count(), &db.vehicles.len(), &db.language()],
            ),
        );
        c.set_languages(model(db.languages.iter().map(ss).collect()));
        let at = db.languages.iter().position(|l| l == db.language());
        c.set_language(at.map_or(0, |i| i as i32));
        c.set_ready(true);
        let before = c.get_vehicle();
        {
            let mut st = self.st.borrow_mut();
            let mode = st.clip.mode;
            st.clip = ClipState {
                mode,
                db: Some(Arc::new(db)),
                ..Default::default()
            };
        }
        self.read_expected(true);
        c.set_vehicle(ss(""));
        c.set_vehicle_note(ss(""));
        c.set_status(ss(""));
        self.clip_close_unit();
        self.clip_vehicles("");
        self.clip_units();
        // only the language changed: the same vehicle by its code
        let code = before.rsplit(" / ").next().unwrap_or("").to_string();
        let again = self.st.borrow().clip.db.as_ref().and_then(|db| {
            db.vehicles
                .iter()
                .position(|v| !code.is_empty() && v.code == code)
        });
        if let Some(i) = again {
            self.clip_vehicle(i);
        }
    }

    /// The CLIP folder, when it is read already.
    pub(crate) fn clip_db(&self) -> Option<Arc<ClipDb>> {
        self.st.borrow().clip.db.clone()
    }

    /// Text languages of the folder for the language of the application.
    pub(crate) fn clip_language(&self) -> Vec<String> {
        let st = self.st.borrow();
        let l = languages_for(st.settings.language.as_deref().unwrap_or("en"));
        l.iter().map(|l| l.to_string()).collect()
    }

    /// Number of the chosen vehicle and of the open control unit.
    pub(crate) fn clip_place(&self) -> (Option<String>, Option<String>) {
        let st = self.st.borrow();
        let c = &st.clip;
        (c.number.clone(), c.open.as_ref().map(|o| o.ecu.id.clone()))
    }

    fn clip_vehicles(&self, filter: &str) {
        let st = self.st.borrow();
        let Some(db) = &st.clip.db else { return };
        let rows = db
            .vehicles
            .iter()
            .enumerate()
            .filter(|(_, v)| has(&format!("{} {}", v.name, v.code), filter))
            .map(|(i, v)| ClipVehicleRow {
                name: ss(&v.name),
                code: ss(&v.code),
                index: i as i32,
            })
            .collect();
        Clip::get(&self.ui()).set_vehicles(model(rows));
    }

    fn clip_vehicle(&self, index: usize) {
        let (db, v): (Arc<ClipDb>, VehicleRef) = {
            let st = self.st.borrow();
            let Some(db) = st.clip.db.clone().filter(|_| !st.job) else {
                return;
            };
            let Some(v) = db.vehicles.get(index).cloned() else {
                return;
            };
            (db, v)
        };
        let ui = self.ui();
        let c = Clip::get(&ui);
        match db.vehicle(&v) {
            Ok(x) => {
                c.set_vehicle(ss(join_with(&[&v.name, &v.code], " / ")));
                c.set_vehicle_note(ss(if x.one_wire > 0 {
                    trf(
                        "{} control units of this vehicle use the old one-wire line, which DDT-Next cannot reach.",
                        &[&x.one_wire],
                    )
                } else {
                    String::new()
                }));
                let mut st = self.st.borrow_mut();
                st.clip.vehicle = Some(Arc::new(x));
                st.clip.number = Some(v.number());
                st.clip.found.clear();
                st.clip.demo = None;
            }
            Err(e) => self.log(
                journal::ERROR,
                trf("Cannot read the CLIP folder: {}", &[&e]),
            ),
        }
        c.set_status(ss(""));
        c.set_side_tab(0);
        self.clip_close_unit();
        self.clip_units();
    }

    fn clip_close_unit(&self) {
        self.st.borrow_mut().clip.open = None;
        let ui = self.ui();
        let c = Clip::get(&ui);
        c.set_open(false);
        c.set_selected(-1);
        c.set_live(false);
    }

    /// Both lists of control units.
    fn clip_units(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let filter = c.get_unit_filter();
        let st = self.st.borrow();
        let Some(db) = &st.clip.db else { return };
        let row = |u: &Unit, family: u32, state, faults, index: usize| ClipUnitRow {
            name: ss(db.family_name(family)),
            detail: ss(format!("{}   {}  @{}", u.doc, u.id, u.address)),
            state,
            faults,
            index: index as i32,
        };
        let found = st
            .clip
            .found
            .iter()
            .enumerate()
            .map(|(i, f)| match &f.unit {
                Some((u, family)) => row(u, *family, 0, f.faults.map_or(-1, |n| n as i32), i),
                None => ClipUnitRow {
                    name: ss(tr("Unknown control unit")),
                    detail: ss(format!("@{}", f.addr)),
                    state: 1,
                    faults: -1,
                    index: -1,
                },
            });
        c.set_found(model(found.collect()));
        let mut all: Vec<ClipUnitRow> = st
            .clip
            .vehicle
            .iter()
            .flat_map(|v| v.units.iter().enumerate())
            .map(|(i, f)| row(&f.unit, f.family, 2, -1, ALL + i))
            .filter(|r| has(&format!("{} {}", r.name, r.detail), &filter))
            .collect();
        all.sort_by(|a, b| (&a.name, &a.detail).cmp(&(&b.name, &b.detail)));
        c.set_all(model(all));
    }

    // ---------- on the bus ----------

    fn clip_link(&self, u: &Arc<Unit>) -> Option<Link> {
        let st = self.st.borrow();
        let v = st.clip.vehicle.as_ref()?;
        let ids = v.ids.get(&u.address)?;
        Some(Link {
            unit: u.clone(),
            tx: can_id(&ids.tx),
            rx: can_id(&ids.rx),
            speed: if v.slow {
                CanSpeed::K250
            } else {
                CanSpeed::K500
            },
        })
    }

    /// Work on the bus: of the car, or of the demo car. Both go through the
    /// same session and its safety policy.
    pub(crate) fn clip_job<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Bus) -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&App, Result<T, String>) + Send + 'static,
    ) -> bool {
        let demo = {
            let mut st = self.st.borrow_mut();
            if !st.connected || st.job {
                return false;
            }
            let demo = st.demo;
            let clip = &mut st.clip;
            let (Some(db), Some(v)) = (&clip.db, &clip.vehicle) else {
                return false;
            };
            demo.then(|| {
                clip.demo
                    .get_or_insert_with(|| Arc::new(Mutex::new(Memory::new(db.clone(), v.clone()))))
                    .clone()
            })
        };
        let started = self.job(
            move |s, env| {
                let mut own;
                let s = match demo {
                    Some(memory) => {
                        own = DiagSession::new(Box::new(ClipDemo { memory, addr: None }));
                        own.set_mode(env.mode());
                        &mut own
                    }
                    None => s.ok_or_else(|| tr("Not connected"))?,
                };
                // expert mode cannot be on here; the session makes sure too
                let mode = s.mode();
                if !CLIP_WRITES {
                    s.set_mode(SafetyMode::ReadOnly);
                }
                let bus = Bus {
                    s: Cell::new(s),
                    env,
                };
                let r = work(&bus);
                bus.s.borrow_mut().set_mode(mode);
                r
            },
            move |a, r| {
                Clip::get(&a.ui()).set_busy(false);
                done(a, r)
            },
        );
        if started {
            Clip::get(&self.ui()).set_busy(true);
        }
        started
    }

    fn clip_scan(&self) {
        let (db, addrs) = {
            let st = self.st.borrow();
            let (Some(db), Some(v)) = (st.clip.db.clone(), st.clip.vehicle.clone()) else {
                return;
            };
            drop(st);
            let mut addrs: BTreeMap<String, Vec<(Link, u32)>> = BTreeMap::new();
            for f in &v.units {
                if let Some(l) = self.clip_link(&f.unit) {
                    let e = addrs.entry(f.unit.address.clone()).or_default();
                    e.push((l, f.family));
                }
            }
            (db, addrs)
        };
        let n = addrs.len();
        self.begin(trf("CLIP: searching {} addresses", &[&n]));
        self.clip_close_unit();
        self.st.borrow_mut().clip.found.clear();
        self.clip_units();
        let started = self.clip_job(
            move |bus| {
                for (i, (addr, units)) in addrs.iter().enumerate() {
                    if bus.env.stopped() {
                        break;
                    }
                    if bus.lost() {
                        return Err(tr("The connection to the adapter was lost."));
                    }
                    let a = addr.clone();
                    let name = db.family_name(units[0].1);
                    post(move |app| {
                        let ui = app.ui();
                        let c = Clip::get(&ui);
                        c.set_progress(i as f32 / n.max(1) as f32);
                        c.set_status(ss(trf(
                            "Searching {}/{}: {} {}",
                            &[&(i + 1), &n, &a, &name],
                        )));
                    });
                    let Ok(found) = find_at(bus, units) else {
                        continue; // nothing answers there
                    };
                    let mut out: Vec<FoundUnit> = Vec::new();
                    for (unit, family) in found {
                        // the session and the address are still the right ones
                        let faults = db.load(&unit).ok().and_then(|e| {
                            let r = bus.read(e.fault_requests());
                            let l = e.found_faults(&r).ok()?;
                            Some(l.iter().filter(|f| is_fault(f)).count())
                        });
                        out.push(FoundUnit {
                            addr: addr.clone(),
                            unit: Some((unit, family)),
                            faults,
                        });
                    }
                    if out.is_empty() {
                        out.push(FoundUnit {
                            addr: addr.clone(),
                            unit: None,
                            faults: None,
                        });
                    }
                    post(move |app| {
                        app.st.borrow_mut().clip.found.extend(out);
                        app.clip_units();
                    });
                }
                Ok(bus.env.stopped())
            },
            move |a, r| {
                let ui = a.ui();
                let c = Clip::get(&ui);
                c.set_scanning(false);
                let text = match r {
                    Ok(stopped) => {
                        let st = a.st.borrow();
                        let l = &st.clip.found;
                        let known = l.iter().filter(|f| f.unit.is_some()).count();
                        let faults: usize = l.iter().filter_map(|f| f.faults).sum();
                        let t = trf(
                            "{} control units found, {} unknown, {} faults",
                            &[&known, &(l.len() - known), &faults],
                        );
                        if stopped {
                            format!("{t} ({})", tr("stopped"))
                        } else {
                            t
                        }
                    }
                    Err(e) => e,
                };
                a.log(journal::OK, text.clone());
                c.set_status(ss(text));
            },
        );
        let ui = self.ui();
        let c = Clip::get(&ui);
        c.set_scanning(started);
        c.set_progress(0.0);
    }

    // ---------- one control unit ----------

    fn clip_open(&self, index: usize) {
        if Clip::get(&self.ui()).get_testing() {
            self.st.borrow_mut().clip.next = Some(index);
            return self.conn.stop_job();
        }
        let (db, unit, family) = {
            let st = self.st.borrow();
            let Some(db) = st.clip.db.clone().filter(|_| !st.job) else {
                return;
            };
            let u = if index >= ALL {
                let v = st.clip.vehicle.as_ref();
                v.and_then(|v| v.units.get(index - ALL))
                    .map(|f| (f.unit.clone(), f.family))
            } else {
                st.clip.found.get(index).and_then(|f| f.unit.clone())
            };
            let Some((u, f)) = u else { return };
            (db, u, f)
        };
        let ecu = match db.load(&unit) {
            Ok(e) => Arc::new(e),
            Err(e) => return self.log(journal::ERROR, trf("Cannot open {}: {}", &[&unit.doc, &e])),
        };
        let link = self.clip_link(&unit);
        let ui = self.ui();
        let c = Clip::get(&ui);
        c.set_live(false);
        c.set_selected(index as i32);
        let title = db.family_name(family);
        let label = Some(&ecu.label).filter(|l| **l != title);
        c.set_title(ss(&title));
        c.set_subtitle(ss(join_parts(&[
            label.unwrap_or(&String::new()),
            &unit.doc,
            &unit.id,
            &format!("@{}", unit.address),
            &link
                .as_ref()
                .map(|l| format!("{} → {}", l.tx, l.rx))
                .unwrap_or_default(),
        ])));
        c.set_identity(0);
        c.set_can_clear(self.clip_eraser(&ecu).is_some());
        c.set_known(false);
        c.set_fault_filter(ss(""));
        c.set_fault_status(ss(""));
        c.set_value_filter(ss(""));
        c.set_command_filter(ss(""));
        c.set_command(-1);
        c.set_outcome(ss(""));
        // values by screen: the main ones, then each function
        let mut names = Vec::new();
        let mut groups: Vec<Vec<Item>> = Vec::new();
        for s in ["SY", "SP", "LC"] {
            for g in ecu.screen(s).iter().flat_map(|s| &s.groups) {
                let items: Vec<Item> = g
                    .items
                    .iter()
                    .filter(|i| matches!(i.kind, Kind::Parameter | Kind::State))
                    .cloned()
                    .collect();
                if items.is_empty() {
                    continue;
                }
                let title = match (s, g.title.is_empty()) {
                    (_, false) => g.title.clone(),
                    ("LC", _) => tr("Configuration"),
                    ("SY", _) => tr("Main values"),
                    _ => tr("Values"),
                };
                match names.iter().position(|n| *n == title) {
                    Some(i) => {
                        let new = items.into_iter().filter(|x| !groups[i].contains(x));
                        let new: Vec<Item> = new.collect();
                        groups[i].extend(new);
                    }
                    None => {
                        names.push(title);
                        groups.push(items);
                    }
                }
            }
        }
        c.set_groups(model(names.iter().map(ss).collect()));
        c.set_group(0);
        self.begin(trf("CLIP: opened {}", &[&unit.doc]));
        for p in &ecu.problems {
            self.log(journal::ERROR, p.clone());
        }
        self.st.borrow_mut().clip.open = Some(OpenUnit {
            ecu,
            link,
            replies: Replies::new(),
            found: Vec::new(),
            fault_rows: Vec::new(),
            groups,
            commands: Vec::new(),
            command: None,
            now: Replies::new(),
            picks: Vec::new(),
            steps: None,
        });
        c.set_open(true);
        self.clip_faults();
        self.clip_idents();
        self.clip_values();
        self.clip_commands();
        self.clip_test();
    }

    /// The automatic test on entering a control unit: identification, fault
    /// codes and every value the data can read. Only reads are sent. What it
    /// read is saved as a backup.
    fn clip_test(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        self.st.borrow_mut().clip.backup = None;
        c.set_test_status(ss(""));
        c.set_test_saved(false);
        let (ecu, link) = {
            let st = self.st.borrow();
            let Some(o) = &st.clip.open else { return };
            if !st.connected || st.job {
                return;
            }
            (o.ecu.clone(), o.link.clone())
        };
        let Some(link) = link else {
            c.set_identity(3);
            return self.log(journal::ERROR, tr("No CAN identifiers known for this ECU"));
        };
        self.begin(trf("CLIP: automatic test of {}", &[&link.unit.doc]));
        let when = chrono::Local::now();
        let id = link.unit.id.clone();
        let e = ecu.clone();
        let l = link.clone();
        let started = self.clip_job(
            move |bus| {
                bus.enter(&l)?;
                let who = bus.identify(&l.unit)?;
                // the faults first: they are shown while the rest is read
                let mut asked = e.fault_requests();
                let mut replies = bus.read(asked.clone());
                let first = replies.clone();
                let id = l.unit.id.clone();
                post(move |a| {
                    let ok = match a.st.borrow_mut().clip.open.as_mut() {
                        Some(o) if o.ecu.id == id => {
                            o.replies.extend(first);
                            true
                        }
                        _ => false,
                    };
                    if ok {
                        Clip::get(&a.ui()).set_identity(who as i32);
                        a.clip_judge_faults();
                    }
                });
                let found = e.found_faults(&replies).ok();
                let mut rest = clip_backup::fault_details(&e, found.as_deref().unwrap_or(&[]));
                rest.extend(e.requests(&clip_backup::items(&e), None));
                let n = rest.len();
                for (i, q) in rest.into_iter().enumerate() {
                    if asked.contains(&q) {
                        continue;
                    }
                    if bus.env.stopped() {
                        break;
                    }
                    if bus.lost() {
                        return Err(tr("The connection to the adapter was lost."));
                    }
                    if i % 5 == 0 {
                        post(move |a| {
                            let ui = a.ui();
                            let c = Clip::get(&ui);
                            c.set_test_progress(i as f32 / n as f32);
                            c.set_test_status(ss(trf(
                                "Automatic test and backup: {} of {}",
                                &[&i, &n],
                            )));
                        });
                    }
                    replies.extend(bus.read(vec![q.clone()]));
                    asked.push(q);
                }
                Ok((who, asked, replies, found, bus.env.stopped()))
            },
            move |a, r| {
                let ui = a.ui();
                let c = Clip::get(&ui);
                c.set_testing(false);
                let next = a.st.borrow_mut().clip.next.take();
                let same = {
                    let st = a.st.borrow();
                    st.clip.open.as_ref().is_some_and(|o| o.ecu.id == id)
                };
                if same {
                    a.clip_tested(&ecu, &link, when, r);
                }
                if let Some(i) = next {
                    a.clip_open(i);
                }
            },
        );
        if started {
            c.set_test_progress(0.0);
            c.set_test_status(ss(tr("Automatic test: reading the fault codes…")));
        }
        c.set_testing(started);
    }

    fn clip_tested(
        &self,
        ecu: &Ecu,
        link: &Link,
        when: chrono::DateTime<chrono::Local>,
        r: Tested,
    ) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let (who, asked, replies, found, stopped) = match r {
            Ok(r) => r,
            Err(e) => {
                c.set_identity(3);
                let t = trf("The automatic test failed, no backup was made: {}", &[&e]);
                self.log(journal::ERROR, t.clone());
                return c.set_test_status(ss(t));
            }
        };
        if let Some(o) = self.st.borrow_mut().clip.open.as_mut() {
            o.replies.extend(replies.clone());
        }
        self.clip_idents();
        self.clip_values();
        if stopped {
            let t = tr("The automatic test was stopped, no backup was made.");
            self.log(journal::ERROR, t.clone());
            return c.set_test_status(ss(t));
        }
        let n = clip_backup::count(ecu, &clip_backup::items(ecu), &replies);
        let stamp = |t: &chrono::DateTime<chrono::Local>| t.format("%Y-%m-%d %H:%M:%S").to_string();
        let (meta, demo) = {
            let st = self.st.borrow();
            let meta = clip_backup::Meta {
                vehicle: c.get_vehicle().to_string(),
                unit: link.unit.doc.clone(),
                name: ecu.label.clone(),
                id: link.unit.id.clone(),
                address: link.unit.address.clone(),
                can: format!("{} → {}", link.tx, link.rx),
                identified: who == Identity::Same,
                voltage: st.voltage,
                source: if st.demo { "demo" } else { "vehicle" }.into(),
                started: stamp(&when),
                finished: stamp(&chrono::Local::now()),
                application: format!("DDT-Next {}", env!("CARGO_PKG_VERSION")),
            };
            (meta, if st.demo { "DEMO" } else { "" })
        };
        let folder = backup::backup_root().join(backup::folder_name(
            &[demo, "CLIP", &meta.vehicle, &meta.unit],
            &when,
        ));
        let mut parts = vec![trf(
            "Automatic test: {} of {} values read",
            &[&n.read, &n.values],
        )];
        if n.off_limits > 0 {
            parts.push(trf("{} outside of its limits", &[&n.off_limits]));
        }
        match clip_backup::save(&folder, &meta, ecu, &asked, &replies, found.as_deref()) {
            Ok(()) => {
                parts.push(tr("backup saved"));
                self.log(journal::OK, trf("Backup saved to {}", &[&folder.display()]));
                self.st.borrow_mut().clip.backup = Some(folder);
                c.set_test_saved(true);
            }
            Err(e) => {
                let t = trf("the backup could not be saved: {}", &[&e]);
                self.log(journal::ERROR, t.clone());
                parts.push(t);
            }
        }
        c.set_test_status(ss(parts.join("  ·  ")));
    }

    /// Requests of the open tab.
    fn clip_wanted(&self) -> Vec<Vec<u8>> {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let st = self.st.borrow();
        let Some(o) = &st.clip.open else {
            return Vec::new();
        };
        match c.get_tab() {
            0 => o.ecu.fault_requests(),
            1 => o.ecu.requests(&ident_items(&o.ecu), None),
            2 => o.ecu.requests(&self.shown_values(o), None),
            _ => Vec::new(),
        }
    }

    /// Read what the open tab shows.
    fn clip_read(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let tab = c.get_tab();
        let link = {
            let st = self.st.borrow();
            let Some(o) = &st.clip.open else { return };
            if !st.connected || st.job {
                return;
            }
            o.link.clone()
        };
        let Some(link) = link else {
            c.set_identity(3);
            return self.log(journal::ERROR, tr("No CAN identifiers known for this ECU"));
        };
        let requests = self.clip_wanted();
        let known = c.get_identity();
        if tab == 3 && known != 0 {
            return;
        }
        let live = c.get_live();
        if !live {
            self.begin(trf("CLIP: reading {}", &[&link.unit.doc]));
        }
        let asked = requests.clone();
        let id = link.unit.id.clone();
        self.clip_job(
            move |bus| {
                bus.enter(&link)?;
                let who = if known == 0 || !live {
                    Some(bus.identify(&link.unit)?)
                } else {
                    None
                };
                Ok((who, bus.read(requests)))
            },
            move |a, r| {
                let ui = a.ui();
                let c = Clip::get(&ui);
                {
                    let mut st = a.st.borrow_mut();
                    let o = st.clip.open.as_mut().filter(|o| o.ecu.id == id);
                    let Some(o) = o else { return };
                    // an old value must not look like a new one
                    for q in &asked {
                        o.replies.remove(q);
                    }
                    match &r {
                        Ok((who, replies)) => {
                            o.replies.extend(replies.clone());
                            if let Some(w) = who {
                                c.set_identity(*w as i32);
                            }
                        }
                        Err(_) => c.set_identity(3),
                    }
                }
                if let Err(e) = &r {
                    c.set_live(false);
                    a.log(journal::ERROR, e.clone());
                }
                match tab {
                    0 => a.clip_judge_faults(),
                    1 => a.clip_idents(),
                    2 => a.clip_values(),
                    _ => {}
                }
                if c.get_live() && c.get_tab() == 2 {
                    later(250, |a| {
                        let ui = a.ui();
                        let c = Clip::get(&ui);
                        if c.get_live() && c.get_tab() == 2 {
                            a.clip_read();
                        }
                    });
                }
            },
        );
    }

    // ---------- faults ----------

    fn clip_judge_faults(&self) {
        let r = {
            let st = self.st.borrow();
            let Some(o) = &st.clip.open else { return };
            o.ecu.found_faults(&o.replies)
        };
        let ui = self.ui();
        let c = Clip::get(&ui);
        let text = match r {
            Ok(l) => {
                let n = |p| l.iter().filter(|f| f.presence == p).count();
                let (now, old) = (n(Presence::Present), n(Presence::Stored));
                let new = n(Presence::Unknown);
                let mut t = if now + old + new == 0 {
                    tr("The module reports no fault.")
                } else {
                    trf("{} present and {} stored faults", &[&now, &old])
                };
                if new > 0 {
                    t = format!("{t}, {}", trf("{} codes that are not in the data", &[&new]));
                }
                self.log(journal::OK, t.clone());
                let total = l.iter().filter(|f| is_fault(f)).count();
                let mut st = self.st.borrow_mut();
                let clip = &mut st.clip;
                if let Some(o) = clip.open.as_mut() {
                    let id = o.ecu.id.clone();
                    o.found = l;
                    for f in &mut clip.found {
                        if f.unit.as_ref().is_some_and(|(u, _)| u.id == id) {
                            f.faults = Some(total);
                        }
                    }
                }
                t
            }
            Err(e) => {
                if let Some(o) = self.st.borrow_mut().clip.open.as_mut() {
                    o.found.clear();
                }
                let t = trf("The fault codes could not be read: {}", &[&e]);
                self.log(journal::ERROR, t.clone());
                t
            }
        };
        let when = chrono::Local::now().format("%H:%M:%S");
        c.set_fault_status(ss(format!("{when}  ·  {text}")));
        self.clip_units();
        self.clip_faults();
    }

    fn clip_faults(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let filter = c.get_fault_filter();
        let mut st = self.st.borrow_mut();
        let Some(o) = st.clip.open.as_mut() else {
            c.set_faults(ModelRc::default());
            return;
        };
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        if c.get_known() {
            for f in o.ecu.faults.values() {
                let number = f.dtc.map(|d| format!("{d:04X}")).unwrap_or_default();
                let at = o
                    .found
                    .iter()
                    .position(|x| x.fault.as_deref() == Some(&f.name));
                let row = FaultRow {
                    number: ss(if number.is_empty() { &f.code } else { &number }),
                    obd: ss(if number.is_empty() { "" } else { &f.code }),
                    title: ss(&f.label),
                    detail: ss(""),
                    also: ss(""),
                    state: at.map_or(2, |i| presence_index(o.found[i].presence)),
                };
                if has(&format!("{number} {} {}", f.code, f.label), &filter) {
                    rows.push(row);
                    keys.push((Some(f.name.clone()), at));
                }
            }
        } else {
            for (i, f) in o.found.iter().enumerate() {
                let d = f.fault.as_ref().and_then(|n| o.ecu.faults.get(n));
                let number = f.number();
                let code = d.map(|d| d.code.clone()).unwrap_or_default();
                let row = FaultRow {
                    title: ss(
                        d.map_or_else(|| tr("This code is not in the data"), |d| d.label.clone())
                    ),
                    detail: ss(&f.character),
                    also: ss(""),
                    obd: ss(if number.is_empty() { "" } else { &code }),
                    number: ss(if number.is_empty() { &code } else { &number }),
                    state: presence_index(f.presence),
                };
                if has(&format!("{number} {code} {}", row.title), &filter) {
                    rows.push(row);
                    keys.push((f.fault.clone(), Some(i)));
                }
            }
        }
        o.fault_rows = keys;
        c.set_fault(-1);
        c.set_faults(model(rows));
    }

    fn clip_fault(&self, index: usize) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let (link, requests, found, items) = {
            let st = self.st.borrow();
            let Some(o) = &st.clip.open else { return };
            let Some((name, at)) = o.fault_rows.get(index).cloned() else {
                return;
            };
            let found = at.and_then(|i| o.found.get(i)).cloned();
            let d = name.as_ref().and_then(|n| o.ecu.faults.get(n));
            let help = match (&found, d) {
                (Some(f), _) => o.ecu.fault_help(f),
                (None, Some(d)) => d.help.clone(),
                _ => Vec::new(),
            };
            c.set_fault_help(ss(help.join("\n")));
            c.set_fault_title(ss(d.map(|d| d.label.clone()).unwrap_or_default()));
            let mut items: Vec<Item> = Vec::new();
            let extra = o.ecu.screen("ED");
            let extra = extra.iter().flat_map(|s| &s.groups).flat_map(|g| &g.items);
            let own = d.iter().flat_map(|d| d.stored.iter().chain(&d.current));
            for i in own.chain(extra.filter(|_| found.is_some())) {
                if !items.contains(i) {
                    items.push(i.clone());
                }
            }
            let dtc = found.as_ref().map(|f| f.dtc.clone());
            let requests = o.ecu.requests(&items, dtc.as_deref());
            (o.link.clone(), requests, found, items)
        };
        c.set_fault(index as i32);
        let dtc = found.map(|f| f.dtc);
        let show = move |a: &App, r: &Replies, read: bool| {
            let st = a.st.borrow();
            let Some(o) = &st.clip.open else { return };
            let rows = items
                .iter()
                .filter_map(|i| {
                    let q = o.ecu.values.get(i)?;
                    let v = o.ecu.reading(i, r, dtc.as_deref()).text;
                    Some(KeyValue {
                        key: ss(&q.label),
                        value: ss(v.unwrap_or_else(|| if read { "–" } else { "" }.into())),
                    })
                })
                .collect();
            // the data has some of them twice, under two numbers
            let mut rows: Vec<KeyValue> = rows;
            let all = rows.clone();
            let mut i = 0;
            rows.retain(|r| {
                i += 1;
                !all[..i - 1].contains(r)
            });
            Clip::get(&a.ui()).set_fault_values(model(rows));
        };
        show(self, &Replies::new(), false);
        let Some(link) = link.filter(|_| !requests.is_empty()) else {
            return;
        };
        let id = link.unit.id.clone();
        self.clip_job(
            move |bus| {
                bus.enter(&link)?;
                Ok(bus.read(requests))
            },
            move |a, r| {
                let same =
                    a.st.borrow()
                        .clip
                        .open
                        .as_ref()
                        .is_some_and(|o| o.ecu.id == id);
                if same && Clip::get(&a.ui()).get_fault() == index as i32 {
                    match r {
                        Ok(r) => show(a, &r, true),
                        Err(e) => a.log(journal::ERROR, e),
                    }
                }
            },
        );
    }

    /// The command that clears the faults.
    fn clip_eraser(&self, e: &Ecu) -> Option<String> {
        e.erasers
            .iter()
            .find(|n| {
                e.commands
                    .get(*n)
                    .is_some_and(|c| c.input == Input::None && never(e, c).is_none())
            })
            .cloned()
    }

    fn clip_ask_clear(&self) {
        if !CLIP_WRITES {
            return;
        }
        let ecu = self.st.borrow().clip.open.as_ref().map(|o| o.ecu.clone());
        let Some(name) = ecu.and_then(|e| self.clip_eraser(&e)) else {
            return;
        };
        self.clip_choose(&name);
        self.clip_ask_send();
    }

    // ---------- identification and values ----------

    fn clip_idents(&self) {
        let st = self.st.borrow();
        let Some(o) = &st.clip.open else { return };
        let rows = ident_items(&o.ecu)
            .iter()
            .filter_map(|i| {
                let q = o.ecu.values.get(i)?;
                let v = o.ecu.reading(i, &o.replies, None).text;
                Some(KeyValue {
                    key: ss(join_parts(&[&q.label, &q.code])),
                    value: ss(v.unwrap_or_else(|| "–".into())),
                })
            })
            .collect();
        Clip::get(&self.ui()).set_idents(model(rows));
    }

    /// Items on the values tab: a group, or what the search finds.
    fn shown_values(&self, o: &OpenUnit) -> Vec<Item> {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let filter = c.get_value_filter();
        if filter.trim().is_empty() {
            let i = c.get_group().max(0) as usize;
            return o.groups.get(i).cloned().unwrap_or_default();
        }
        let mut out: Vec<&ddt_clip::ecu::Quantity> = o
            .ecu
            .values
            .values()
            .filter(|q| matches!(q.kind, Kind::Parameter | Kind::State))
            .filter(|q| has(&format!("{} {}", q.code, q.label), &filter))
            .collect();
        out.sort_by(|a, b| (&a.code, &a.name).cmp(&(&b.code, &b.name)));
        // a short search would read half of the module
        out.truncate(60);
        out.into_iter()
            .map(|q| Item {
                kind: q.kind,
                name: q.name.clone(),
            })
            .collect()
    }

    pub(crate) fn clip_values(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let st = self.st.borrow();
        let Some(o) = &st.clip.open else { return };
        let rows: Vec<ClipValueRow> = self
            .shown_values(o)
            .iter()
            .filter_map(|i| {
                let q = o.ecu.values.get(i)?;
                let r = o.ecu.reading(i, &o.replies, None);
                let number = st.clip.number.as_deref();
                let expected = st.names.expected_of(&q.code, &q.original, number);
                Some(ClipValueRow {
                    code: ss(&q.code),
                    label: ss(&q.label),
                    value: ss(r.text.unwrap_or_else(|| "–".into())),
                    alert: r.off_limits,
                    expected: ss(crate::names::short(&expected).unwrap_or_default()),
                    more: !expected.is_empty() || !q.help.is_empty() || !q.meanings.is_empty(),
                })
            })
            .collect();
        let m = c.get_values();
        let same = m.row_count() == rows.len()
            && rows
                .iter()
                .enumerate()
                .all(|(i, r)| m.row_data(i).is_some_and(|x| x.label == r.label));
        if same {
            // the list keeps its place while it is read again and again
            for (i, r) in rows.into_iter().enumerate() {
                m.set_row_data(i, r);
            }
        } else {
            c.set_values(model(rows));
        }
    }

    /// The "i" of a value.
    fn clip_about(&self, row: usize) {
        let st = self.st.borrow();
        let Some(o) = &st.clip.open else { return };
        let Some(i) = self.shown_values(o).get(row).cloned() else {
            return;
        };
        let Some(q) = o.ecu.values.get(&i) else {
            return;
        };
        let value = o.ecu.reading(&i, &o.replies, None).text;
        let mut l = vec![crate::names::kv(
            tr("Value"),
            value.unwrap_or_else(|| "–".into()),
        )];
        l.extend(crate::names::note_rows(&ddt_clip::names::Note {
            code: q.code.clone(),
            unit: q.unit.clone(),
            limits: q.limits,
            meanings: q.meanings.clone(),
            ..Default::default()
        }));
        let e = st
            .names
            .expected_of(&q.code, &q.original, st.clip.number.as_deref());
        let ui = self.ui();
        let g = crate::About::get(&ui);
        g.set_name(ss(&q.label));
        g.set_label(ss(""));
        g.set_help(ss(q.help.join("\n")));
        g.set_rows(model(l));
        g.set_expected(model(crate::names::expected_rows(&e)));
        g.set_number(ss(""));
        g.set_noted(model(Vec::new()));
        g.set_can_read(false);
        g.set_status(ss(""));
        g.set_show(true);
    }

    // ---------- commands ----------

    fn clip_commands(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let filter = c.get_command_filter();
        let mut st = self.st.borrow_mut();
        let Some(o) = st.clip.open.as_mut() else {
            return;
        };
        let mut rows = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for g in ["AC", "CF", "VP", "RZ", "SC"] {
            let mut head = Some(group_name(g));
            let screens: &[&str] = if g == "SC" {
                &["SC", "SCS", "EZ"]
            } else {
                std::slice::from_ref(&g)
            };
            let items = screens
                .iter()
                .filter_map(|s| o.ecu.screen(s))
                .flat_map(|s| &s.groups)
                .flat_map(|g| &g.items)
                .filter(|i| i.kind == Kind::Command);
            for i in items {
                let Some(cmd) = o.ecu.commands.get(&i.name) else {
                    continue;
                };
                // the VIN has another name in most languages
                let vin = if cmd.vin.is_some() { "VIN" } else { "" };
                let text = format!("{} {} {vin}", cmd.code, cmd.label);
                if names.contains(&i.name) || !has(&text, &filter) {
                    continue;
                }
                if let Some(h) = head.take() {
                    rows.push(ClipCommandRow {
                        header: true,
                        code: ss(""),
                        label: ss(h),
                        note: ss(""),
                        index: -1,
                    });
                }
                let note = never(&o.ecu, cmd).map(|e| plan_error(&e));
                rows.push(ClipCommandRow {
                    header: false,
                    code: ss(&cmd.code),
                    label: ss(&cmd.label),
                    note: ss(note.unwrap_or_default()),
                    index: names.len() as i32,
                });
                names.push(i.name.clone());
            }
        }
        let at = o
            .command
            .as_ref()
            .and_then(|c| names.iter().position(|n| n == c));
        c.set_command(at.map_or(-1, |i| i as i32));
        o.commands = names;
        c.set_commands(model(rows));
    }

    fn clip_command(&self, index: usize) {
        let name = {
            let st = self.st.borrow();
            let o = st.clip.open.as_ref();
            o.and_then(|o| o.commands.get(index).cloned())
        };
        let Some(name) = name else { return };
        self.clip_choose(&name);
        Clip::get(&self.ui()).set_command(index as i32);
        self.clip_read_command();
    }

    /// Show a command; nothing is read or sent yet.
    fn clip_choose(&self, name: &str) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        {
            let mut st = self.st.borrow_mut();
            let Some(o) = st.clip.open.as_mut() else {
                return;
            };
            let Some(cmd) = o.ecu.commands.get(name) else {
                return;
            };
            c.set_command_title(ss(&cmd.label));
            c.set_command_before(ss(&cmd.before));
            c.set_command_after(ss(&cmd.after));
            c.set_command_now(ModelRc::default());
            c.set_outcome(ss(""));
            let (input, choices) = match &cmd.input {
                Input::None => (0, Vec::new()),
                Input::Choice(l) => (1, l.iter().map(|(_, t)| ss(t)).collect()),
                Input::Free => (2, Vec::new()),
            };
            let input = if cmd.form.is_some() { 3 } else { input };
            c.set_command_script(match &cmd.script {
                Some(s) if s.sends() => 1,
                Some(_) => 2,
                None => 0,
            });
            c.set_fields(ModelRc::default());
            o.picks = vec![None; cmd.form.as_ref().map_or(0, |f| f.fields.len())];
            c.set_command_input(input);
            c.set_choices(model(choices));
            c.set_choice(-1);
            c.set_typed(ss(""));
            c.set_typed_again(ss(""));
            c.set_command_vin(cmd.vin.is_some());
            c.set_format(match o.ecu.input_format(cmd) {
                Format::Hex => 0,
                Format::Number => 1,
                Format::Text => 2,
                Format::Vin => 3,
            });
            o.command = Some(name.to_string());
            o.now.clear();
        }
        self.clip_preview();
    }

    /// Read what the chosen command is about to change.
    fn clip_read_command(&self) {
        let (link, requests, name) = {
            let st = self.st.borrow();
            let Some(o) = &st.clip.open else { return };
            let Some((name, cmd)) = o
                .command
                .as_ref()
                .and_then(|n| Some((n.clone(), o.ecu.commands.get(n)?)))
            else {
                return;
            };
            (o.link.clone(), o.ecu.plan_reads(cmd), name)
        };
        let Some(link) = link.filter(|_| !requests.is_empty()) else {
            return;
        };
        self.clip_job(
            move |bus| {
                bus.enter(&link)?;
                Ok(bus.read(requests))
            },
            move |a, r| match r {
                Ok(r) => a.clip_command_now(&name, r),
                Err(e) => a.log(journal::ERROR, e),
            },
        );
    }

    fn clip_command_now(&self, name: &str, now: Replies) {
        {
            let mut st = self.st.borrow_mut();
            let Some(o) = st.clip.open.as_mut() else {
                return;
            };
            if o.command.as_deref() != Some(name) {
                return;
            }
            o.now = now;
            let Some(cmd) = o.ecu.commands.get(name) else {
                return;
            };
            let rows = cmd
                .shows
                .iter()
                .filter_map(|i| {
                    let q = o.ecu.values.get(i)?;
                    let v = o.ecu.reading(i, &o.now, None).text;
                    Some(KeyValue {
                        key: ss(&q.label),
                        value: ss(v.unwrap_or_else(|| "–".into())),
                    })
                })
                .collect();
            let ui = self.ui();
            let c = Clip::get(&ui);
            if let Some(f) = &cmd.form {
                // the lists show what is in the module now
                o.picks = o.ecu.form_now(f, &o.now);
                let fields = f.fields.iter().zip(&o.picks).map(|(f, p)| ClipField {
                    label: ss(&f.label),
                    choices: model(f.choices.iter().map(|x| ss(&x.0)).collect()),
                    choice: p.map_or(-1, |i| i as i32),
                });
                c.set_fields(model(fields.collect()));
            } else {
                c.set_command_now(model(rows));
            }
        }
        self.clip_preview();
    }

    /// The VIN has to be typed twice, the same way.
    fn clip_vin_differs(&self, cmd: &Command) -> bool {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let same = |s: SharedString| s.trim().to_uppercase();
        cmd.vin.is_some() && same(c.get_typed()) != same(c.get_typed_again())
    }

    /// The chosen or typed value in bytes.
    fn clip_value(&self, e: &Ecu, cmd: &Command) -> Result<Option<Vec<u8>>, PlanError> {
        let ui = self.ui();
        let c = Clip::get(&ui);
        match &cmd.input {
            Input::None => Ok(None),
            Input::Choice(l) => {
                let i = usize::try_from(c.get_choice()).map_err(|_| PlanError::NoValue)?;
                let v = &l.get(i).ok_or(PlanError::NoValue)?.0;
                ddt_clip::hex_bytes(v)
                    .map(Some)
                    .ok_or_else(|| PlanError::BadInput(v.clone()))
            }
            Input::Free => {
                let f = match c.get_format() {
                    _ if cmd.vin.is_some() => Format::Vin,
                    1 => Format::Number,
                    2 => Format::Text,
                    3 => Format::Vin,
                    _ => Format::Hex,
                };
                e.encode(cmd, f, &c.get_typed()).map(Some)
            }
        }
    }

    fn clip_preview(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let plan = {
            let st = self.st.borrow();
            let Some(o) = &st.clip.open else { return };
            let cmd = o.command.as_ref().and_then(|n| o.ecu.commands.get(n));
            let Some(cmd) = cmd else { return };
            if let Some(s) = &cmd.script {
                c.set_sendable(true);
                c.set_preview(ss(""));
                c.set_command_problem(ss(if s.sends() && !CLIP_WRITES {
                    tr("This procedure sends commands, so it cannot be started in this version.")
                } else if s.sends() {
                    tr("This procedure goes step by step in its own window. Before every command it shows what would be sent, and you decide.")
                } else {
                    tr("This procedure only reads from the module. It opens in its own window.")
                }));
                return;
            }
            match never(&o.ecu, cmd) {
                Some(e) => Err(e),
                None if cmd.form.is_some() => o.ecu.plan_form(cmd, &o.picks, &o.now),
                None => self
                    .clip_value(&o.ecu, cmd)
                    .and_then(|v| o.ecu.plan(cmd, v.as_deref(), &o.now)),
            }
        };
        let differs = {
            let st = self.st.borrow();
            let o = st.clip.open.as_ref();
            let cmd = o.and_then(|o| o.ecu.commands.get(o.command.as_ref()?));
            cmd.is_some_and(|cmd| self.clip_vin_differs(cmd))
        };
        c.set_sendable(plan.is_ok() && !differs);
        match &plan {
            Ok(_) if differs => {
                c.set_preview(ss(""));
                c.set_command_problem(ss(tr("Type the same VIN again in the second field.")));
            }
            Ok(s) => {
                c.set_preview(ss(bytes_of(s)));
                c.set_command_problem(ss(""));
            }
            Err(PlanError::NoValue) if c.get_command_input() == 3 => {
                c.set_preview(ss(""));
                c.set_command_problem(ss(tr("Nothing is changed yet.")));
            }
            Err(e) => {
                c.set_preview(ss(""));
                c.set_command_problem(ss(plan_error(e)));
            }
        }
        if let Some(o) = self.st.borrow_mut().clip.open.as_mut() {
            o.steps = plan.ok().filter(|_| !differs);
        }
    }

    /// The question before a command, with exactly what would be sent.
    /// The chosen command with its control unit.
    pub(crate) fn clip_chosen(&self) -> Option<(Arc<Ecu>, Command, Link)> {
        let st = self.st.borrow();
        let o = st.clip.open.as_ref()?;
        let c = o.ecu.commands.get(o.command.as_ref()?)?;
        Some((o.ecu.clone(), c.clone(), o.link.clone()?))
    }

    fn clip_ask_send(&self) {
        let ui = self.ui();
        let c = Clip::get(&ui);
        let st = self.st.borrow();
        if !st.connected || st.job {
            return;
        }
        let Some(o) = &st.clip.open else { return };
        let cmd = o.command.as_ref().and_then(|n| o.ecu.commands.get(n));
        let Some(cmd) = cmd else { return };
        // a procedure that only reads needs no question
        if cmd.script.as_ref().is_some_and(|s| !s.sends()) {
            drop(st);
            return self.clip_procedure();
        }
        if !CLIP_WRITES {
            return;
        }
        if st.policy.mode != SafetyMode::Expert {
            return;
        }
        let none = Vec::new();
        let steps = match &o.steps {
            Some(s) => s,
            None if cmd.script.is_some() => &none,
            None => return,
        };
        let mut text = vec![tr("CLIP mode is in beta: commands were not tried on every car. You send this at your own risk."), match cmd.group.as_str() {
            "AC" => tr("This moves or switches a part of the car. Keep hands, clothes and tools away, and stop the engine unless the text below says otherwise."),
            _ if cmd.script.is_some() => tr("This guided procedure can change the configuration of the module or move parts of the car. Read every step. If you close it half way, what was already sent stays in the module."),
            "CF" | "VP" => tr("This changes the configuration of the control unit. With a wrong value the car may not work or not start. The present value is in the log."),
            _ if cmd.form.is_some() => tr("This changes the configuration of the control unit. With a wrong value the car may not work or not start. The present value is in the log."),
            _ => tr("This deletes or resets data in the control unit. It cannot be taken back."),
        }];
        if steps
            .iter()
            .any(|s| SafetyPolicy::danger(&s.request).is_some())
        {
            text.insert(
                0,
                format!(
                    "⚠  {}",
                    tr("One of these requests can erase the control unit or make it unusable.")
                ),
            );
        }
        if let Some(v) = st.voltage.filter(|v| !st.demo && low_voltage(*v)) {
            text.insert(
                0,
                format!(
                    "⚠  {}",
                    trf(
                        "Low battery voltage: {} V. Connect a charger before you go on.",
                        &[&format!("{v:.1}")]
                    )
                ),
            );
        }
        if let Some(now) = o.ecu.vin_now(cmd, &o.now) {
            text.push(trf("The VIN in the module now: {}", &[&now.text]));
            let sum = matches!(self.clip_value(&o.ecu, cmd), Ok(Some(v)) if v.len() > 17);
            if sum && now.crc_ok == Some(false) {
                text.push(format!("⚠  {}", tr("The check sum stored with the present VIN is not the one DDT-Next would write. The module may count it in another way: better not write it.")));
            }
        } else if cmd.vin.is_some() {
            text.push(format!(
                "⚠  {}",
                tr("The present VIN could not be read, so it cannot be written back later.")
            ));
        }
        if cmd.vin.is_some() {
            text.push(tr("Write only the VIN of the car this module is fitted in. Some modules accept a VIN only once."));
        }
        if steps.iter().any(|s| s.request.first() == Some(&0x11)) {
            text.push(tr("The module restarts at the end. It can take a minute or two; leave the ignition on."));
        }
        if !cmd.before.is_empty() {
            text.push(cmd.before.clone());
        }
        if let Some(f) = &cmd.form {
            let now = o.ecu.form_now(f, &o.now);
            let name = |f: &ddt_clip::form::Field, i: Option<usize>| {
                i.and_then(|i| Some(f.choices.get(i)?.0.clone()))
                    .unwrap_or_else(|| "–".into())
            };
            for ((f, old), new) in f.fields.iter().zip(now).zip(&o.picks) {
                if old != *new {
                    text.push(format!(
                        "{}:  {}  →  {}",
                        f.label,
                        name(f, old),
                        name(f, *new)
                    ));
                }
            }
        }
        let value = match &cmd.input {
            Input::None => String::new(),
            Input::Choice(l) => l
                .get(c.get_choice().max(0) as usize)
                .map(|x| x.1.clone())
                .unwrap_or_default(),
            Input::Free if cmd.vin.is_some() => c.get_typed().trim().to_uppercase(),
            Input::Free => c.get_typed().to_string(),
        };
        c.set_confirm_title(ss(if value.is_empty() {
            cmd.label.clone()
        } else {
            format!("{}:  {value}", cmd.label)
        }));
        c.set_confirm_text(ss(text.join("\n\n")));
        c.set_confirm_bytes(ss(bytes_of(steps)));
        c.set_understood(false);
        c.set_show_confirm(true);
    }

    fn clip_send(&self) {
        if !CLIP_WRITES {
            return;
        }
        let ui = self.ui();
        let c = Clip::get(&ui);
        if c.get_command_script() != 0 {
            if c.get_understood() {
                self.clip_procedure();
            }
            return;
        }
        let work = {
            let st = self.st.borrow();
            if st.policy.mode != SafetyMode::Expert || !c.get_understood() {
                return;
            }
            let Some(o) = &st.clip.open else { return };
            let cmd = o.command.as_ref().and_then(|n| o.ecu.commands.get(n));
            let (Some(cmd), Some(steps), Some(link)) = (cmd, o.steps.clone(), o.link.clone())
            else {
                return;
            };
            let Ok(value) = self.clip_value(&o.ecu, cmd) else {
                return;
            };
            (
                o.ecu.clone(),
                cmd.clone(),
                steps,
                link,
                value,
                o.picks.clone(),
            )
        };
        let (ecu, cmd, steps, link, value, picks) = work;
        let picks2 = picks.clone();
        c.set_understood(false);
        c.set_outcome(ss(""));
        self.begin(trf("CLIP command: {}", &[&cmd.label]));
        let typed = c.get_typed().trim().to_uppercase();
        let erases = ecu.erasers.contains(&cmd.name);
        let (e2, c2, value2) = (ecu.clone(), cmd.clone(), value.clone());
        self.clip_job(
            move |bus| {
                bus.enter(&link)?;
                if bus.identify(&link.unit)? != Identity::Same {
                    return Err(tr(
                        "The control unit did not identify itself as this one. Nothing was sent.",
                    ));
                }
                let reads = e2.plan_reads(&c2);
                let now = bus.read(reads.clone());
                let plan = if c2.form.is_some() {
                    e2.plan_form(&c2, &picks, &now)
                } else {
                    e2.plan(&c2, value.as_deref(), &now)
                };
                if plan.as_ref() != Ok(&steps) {
                    return Err(tr(
                        "The present value changed since the preview. Nothing was sent, look at it again.",
                    ));
                }
                let end = command::run(
                    &steps,
                    &mut |q| {
                        // only the bytes of the question count as confirmed
                        let shown = steps.iter().any(|s| {
                            s.request == q || s.again.as_ref().is_some_and(|a| a.request == q)
                        });
                        bus.ask(q, shown)
                    },
                    &mut |ms| bus.wait(&link.unit, ms),
                );
                // `stop` must not keep the new value from being read
                let mut after = Replies::new();
                for q in reads {
                    if let Ok(r) = bus.ask(&q, false) {
                        after.insert(q, r);
                    }
                }
                Ok((end, now, after))
            },
            move |a, r| {
                let ui = a.ui();
                let c = Clip::get(&ui);
                let (ok, text) = match r {
                    Err(e) => (false, e),
                    Ok((end, before, after)) => {
                        let vin = ecu.vin_now(&cmd, &after).map(|v| v.text);
                        let old = unchanged(&ecu, &cmd, value2.as_deref(), &before, &after);
                        let set = cmd
                            .form
                            .as_ref()
                            .map(|f| ecu.form_now(f, &after) == picks2);
                        a.clip_command_now(&cmd.name, after);
                        let (ok, text) = outcome_text(&cmd, &end);
                        match (ok && cmd.vin.is_some(), vin) {
                            _ if ok && set == Some(true) => {
                                (true, tr("The new settings are in the module."))
                            }
                            _ if ok && set == Some(false) => (
                                false,
                                tr("The module accepted it, but does not give back all of the new settings. Some modules use them only after the ignition was switched off and on."),
                            ),
                            (false, _) => match old.filter(|_| ok) {
                                Some(v) => (
                                    false,
                                    trf("The module accepted it, but still gives the old value: {}. Some modules use a new value only after the ignition was switched off and on.", &[&v]),
                                ),
                                None => (ok, text),
                            },
                            (_, Some(v)) if v == typed => {
                                (true, trf("The new VIN is in the module: {}", &[&v]))
                            }
                            (_, v) => (
                                false,
                                trf(
                                    "The module accepted it, but reading it back gives another VIN: {}",
                                    &[&v.unwrap_or_else(|| tr("no answer"))],
                                ),
                            ),
                        }
                    }
                };
                a.log(if ok { journal::OK } else { journal::ERROR }, text.clone());
                c.set_outcome(ss(&text));
                c.set_outcome_ok(ok);
                if erases {
                    if !ok {
                        c.set_fault_status(ss(text));
                    } else if c.get_tab() == 0 {
                        a.clip_read();
                    }
                }
            },
        );
    }
}

/// The value the command should have changed, when it is still the old one
/// and not the one that was chosen.
fn unchanged(
    e: &Ecu,
    cmd: &Command,
    value: Option<&[u8]>,
    before: &Replies,
    after: &Replies,
) -> Option<String> {
    let (Input::Choice(l), [item]) = (&cmd.input, cmd.shows.as_slice()) else {
        return None;
    };
    let wanted = l
        .iter()
        .find(|(v, _)| ddt_clip::hex_bytes(v).as_deref() == value)
        .map(|(_, t)| t)?;
    let now = e.reading(item, after, None).text?;
    let same = Some(&now) == e.reading(item, before, None).text.as_ref();
    (same && now != *wanted).then_some(now)
}

pub(crate) fn outcome_text(cmd: &Command, end: &Outcome) -> (bool, String) {
    match end {
        Outcome::Done(s) => {
            let t = cmd.statuses.iter().find(|(n, _)| n == s);
            let t = t.map(|(_, t)| t.as_str()).unwrap_or("");
            (true, join_parts(&[&tr("The control unit carried it out."), t]))
        }
        Outcome::Refused(b) => (false, trf("The control unit refused it: {}", &[&refusal(b)])),
        Outcome::Unexpected(b) => (false, trf("Unexpected answer: {}", &[&refusal(b)])),
        Outcome::Stopped => (false, tr("Stopped. What it had started was switched off where the data has a request for it.")),
        Outcome::LeftOn(q) => (
            false,
            trf("⚠  The module did not accept the request that switches it off ({}). Something can still be running: switch the ignition off.", &[&ddt_transport::hex_spaced(q)]),
        ),
        Outcome::TooLong => (false, tr("The control unit is still working after a long time.")),
        Outcome::Failed(e) => (
            false,
            trf("No answer, so it is not known whether it was carried out: {}", &[e]),
        ),
    }
}

fn join_with(parts: &[&str], by: &str) -> String {
    let l: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    l.join(by)
}

pub(crate) fn bytes_of(steps: &[Step]) -> String {
    let hex = ddt_transport::hex_spaced;
    let mut out: Vec<String> = Vec::new();
    for s in steps {
        out.push(hex(&s.request));
        // sent again and again while the module is busy
        if let Some(a) = &s.again {
            if a.request != s.request {
                out.push(format!("  … {}", hex(&a.request)));
            }
        }
    }
    out.join("\n")
}

fn presence_index(p: Presence) -> i32 {
    match p {
        Presence::Present => 0,
        Presence::Stored => 1,
        Presence::Ignored => 2,
        Presence::Unknown => 3,
    }
}

fn ident_items(e: &Ecu) -> Vec<Item> {
    let screen = e.screen("ID");
    let mut out: Vec<Item> = screen
        .iter()
        .flat_map(|s| &s.groups)
        .flat_map(|g| &g.items)
        .filter(|i| i.kind == Kind::Ident)
        .cloned()
        .collect();
    if out.is_empty() {
        out = e
            .values
            .keys()
            .filter(|i| i.kind == Kind::Ident)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_ids() {
        assert_eq!(can_id("0745"), "745");
        assert_eq!(can_id("18DA26F1"), "18DA26F1");
    }

    #[test]
    fn nothing_that_writes_leaves() {
        for q in [
            &[0x22, 0x21, 0x04][..],
            &[0x21, 0x80],
            &[0x19, 0x02, 0xFF],
            &[0x10, 0x03],
            &[0x10, 0xC0],
            &[0x3E, 0x00],
        ] {
            assert!(may_send(q), "{q:02X?}");
        }
        // only reads and the harmless sessions, whatever the second byte
        for sid in 0..=0xFFu8 {
            let safe = SafetyPolicy::is_safe_service(sid) || matches!(sid, 0x10 | 0x22);
            for sub in 0..=0xFFu8 {
                let q = [sid, sub, 0x01, 0x02];
                assert!(safe || !may_send(&q), "{q:02X?}");
            }
        }
        for sid in [
            0x11, 0x14, 0x27, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x34, 0x3B, 0x3D,
        ] {
            assert!(!may_send(&[sid, 1, 2, 3]), "{sid:02X}");
        }
        assert!(!may_send(&[0x10, 0x02]) && !may_send(&[0x10, 0x85]));
    }

    #[test]
    fn searching() {
        assert!(has("PR013 Battery voltage", "volt pr0"));
        assert!(!has("PR013 Battery voltage", "volt x"));
        assert!(has("anything", " "));
    }
}
