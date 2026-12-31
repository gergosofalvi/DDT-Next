//! The "i" button of DDT mode: the names and explanations the user's CLIP
//! folder has for the faults and values of the open ECU, and what the module
//! noted about a fault.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ddt_clip::db::ClipDb;
use ddt_clip::docs::Docs;
use ddt_clip::expected::{Expected, Reference};
use ddt_clip::names::{Names, Note};
use ddt_core::dtc::Dtc;
use ddt_core::freeze::{self, Noted};
use slint::{Global, ModelRc, VecModel};

use crate::clip::open_folder;
use crate::i18n::{tr, trf};
use crate::{config, journal, module, post, ss, About, App, ItemRef, KeyValue, OpenEcu};

#[derive(Default)]
pub struct NamesState {
    db: Option<Arc<ClipDb>>,
    /// by ECU file, for this `db`
    known: HashMap<String, Arc<Names>>,
    /// of the open ECU
    open: Arc<Names>,
    /// expected values of the repair sheets; None: not read yet
    expected: Option<Arc<Expected>>,
    /// number of the vehicle chosen in DDT mode, when the folder has it
    vehicle: Option<String>,
    stop: Arc<AtomicBool>,
}

impl NamesState {
    pub fn fault(&self, code: u16) -> Option<&Note> {
        self.open.faults.get(&code)
    }

    pub fn value(&self, data: &str) -> Option<&Note> {
        self.open.values.get(data)
    }

    /// What the repair sheets expect of a value of the open ECU.
    fn expected(&self, data: &str) -> Vec<&Reference> {
        match self.value(data) {
            Some(n) => self.expected_of(&n.code, &n.original, self.vehicle.as_deref()),
            None => Vec::new(),
        }
    }

    pub fn expected_of(&self, code: &str, name: &str, vehicle: Option<&str>) -> Vec<&Reference> {
        let e = self.expected.as_ref();
        e.map(|e| e.get(code, name, vehicle)).unwrap_or_default()
    }

    /// The name in the folder, and the expected value if there is just one.
    pub fn also(&self, data: &str) -> String {
        let Some(n) = self.value(data) else {
            return String::new();
        };
        match short(&self.expected(data)) {
            Some(v) => format!("{}  ·  {}", n.label, trf("expected: {}", &[&v])),
            None => n.label.clone(),
        }
    }
}

/// The expected value when the sheets agree on it and it fits in a line.
pub fn short(l: &[&Reference]) -> Option<String> {
    let plain = |v: &str| v.replace(' ', "").replace(',', ".").to_lowercase();
    let v = &l.first()?.value;
    let one = l.iter().all(|r| plain(&r.value) == plain(v));
    (one && v.chars().count() <= 40 && !v.contains(';')).then(|| v.clone())
}

/// Condition and expected value of each sheet, with what it is for.
pub fn expected_rows(l: &[&Reference]) -> Vec<KeyValue> {
    let list = |s: &str| s.replace("• ", "").replace("; ", "\n");
    let mut out: Vec<KeyValue> = Vec::new();
    for r in l.iter().take(8) {
        let mut v = list(&r.value);
        if l.len() > 1 {
            v.push_str(&format!("\n({})", crate::library::some_of(&r.applies, 5)));
        }
        out.push(kv(list(&r.condition), v));
    }
    out
}

pub fn kv(k: String, v: impl AsRef<str>) -> KeyValue {
    KeyValue {
        key: ss(k),
        value: ss(v),
    }
}

pub fn rows(v: Vec<KeyValue>) -> ModelRc<KeyValue> {
    ModelRc::new(VecModel::from(v))
}

/// The lines of the folder about a fault or a value.
pub fn note_rows(n: &Note) -> Vec<KeyValue> {
    let mut out = Vec::new();
    if !n.code.is_empty() {
        out.push(kv(tr("Number in CLIP"), &n.code));
    }
    if !n.unit.is_empty() {
        out.push(kv(tr("Unit"), &n.unit));
    }
    if let Some((low, high)) = n.limits.filter(|(a, b)| a < b) {
        let t = format!("{low} … {high} {}", n.unit);
        out.push(kv(tr("Limits in CLIP"), t.trim()));
    }
    for (raw, text) in &n.meanings {
        out.push(kv(format!("  {raw}"), text));
    }
    out
}

impl App {
    pub(crate) fn wire_names(self: &Rc<Self>) {
        let ui = self.ui();
        let g = About::get(&ui);
        let a = self.clone();
        g.on_fault(move |n| a.about_fault(&n));
        let a = self.clone();
        g.on_data(move |n| a.about_data(&n));
        let a = self.clone();
        g.on_item(move |i| {
            let name = {
                let st = a.st.borrow();
                let o = st.open.as_ref();
                match o.and_then(|o| o.items.get(usize::try_from(i).ok()?)) {
                    Some(ItemRef::Display { data, .. } | ItemRef::Input { data }) => data.clone(),
                    _ => return,
                }
            };
            a.about_data(&name);
        });
        let a = self.clone();
        g.on_read(move || a.read_noted());
        let a = self.clone();
        g.on_guide(move || {
            let ui = a.ui();
            let g = About::get(&ui);
            g.set_show(false);
            crate::Faults::get(&a.ui()).invoke_guide(g.get_number());
        });
    }

    /// Another ECU was opened: look for its names in the CLIP folder.
    pub(crate) fn find_names(&self) {
        About::get(&self.ui()).set_show(false);
        self.names_vehicle();
        let (href, addr, file, db, known) = {
            let mut st = self.st.borrow_mut();
            let st = &mut *st;
            st.names.stop.store(true, Ordering::Relaxed);
            st.names.stop = Arc::default();
            st.names.open = Arc::default();
            // CLIP mode has read the folder again, in another language maybe
            if let Some(db) = st.clip.db() {
                if st.names.db.as_ref().is_none_or(|x| !Arc::ptr_eq(x, &db)) {
                    st.names.known.clear();
                    st.names.db = Some(db);
                }
            }
            let Some(o) = &st.open else { return };
            let e = &st.entries[o.entry];
            let known = st.names.known.get(&e.href).cloned();
            if let Some(n) = &known {
                st.names.open = n.clone();
            }
            (
                e.href.clone(),
                e.addr.clone(),
                o.file.clone(),
                st.names.db.clone(),
                known.is_some(),
            )
        };
        if known {
            self.names_vehicle();
            return self.names_changed();
        }
        let stop = self.st.borrow().names.stop.clone();
        let language = self.clip_language();
        std::thread::spawn(move || {
            let db = db.or_else(|| open_folder(&language)?.ok().map(Arc::new));
            let Some(db) = db else { return };
            let Some(names) = Names::find(&db, &file, &addr, &stop) else {
                return;
            };
            post(move |a| a.names_found(href, db, names));
        });
    }

    /// The vehicle chosen in DDT mode, as the folder counts them.
    fn names_vehicle(&self) {
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let v = st.vehicle.and_then(|i| st.catalog.vehicles.get(i));
        let code = v.map(|v| v.code.to_uppercase()).unwrap_or_default();
        let code = code.split("PH").next().unwrap_or("");
        let db = st.names.db.as_ref();
        let found = db.and_then(|db| {
            let mut l = db
                .vehicles
                .iter()
                .filter(|r| r.code.eq_ignore_ascii_case(code));
            // two vehicles with one code: no telling which one it is
            l.next().filter(|_| l.next().is_none())
        });
        st.names.vehicle = found.filter(|_| !code.is_empty()).map(|r| r.number());
    }

    /// Read the expected values of the repair sheets once, in the background.
    pub(crate) fn read_expected(&self, again: bool) {
        {
            let mut st = self.st.borrow_mut();
            if st.names.expected.is_some() && !again {
                return;
            }
            st.names.expected = Some(Arc::default());
        }
        std::thread::spawn(move || {
            let docs = Docs::find(&config::data_folder()).and_then(|r| Docs::open(&r).ok());
            let Some(docs) = docs else {
                // the folder may be copied while the application runs
                return post(|a| a.st.borrow_mut().names.expected = None);
            };
            let e = Arc::new(Expected::read(&docs));
            post(move |a| {
                a.log(
                    journal::INFO,
                    trf(
                        "Expected values read from the repair sheets: {}",
                        &[&e.len()],
                    ),
                );
                a.st.borrow_mut().names.expected = Some(e);
                a.refresh_request_detail();
                a.clip_values();
            });
        });
    }

    fn names_found(&self, href: String, db: Arc<ClipDb>, names: Names) {
        let text = if names.is_empty() {
            tr("The CLIP folder has no control unit that surely is this module: no names from there.")
        } else {
            trf(
                "Names from the CLIP folder: {} faults, {} values (control unit {})",
                &[
                    &names.faults.len(),
                    &names.values.len(),
                    &names.units.join(", "),
                ],
            )
        };
        let names = Arc::new(names);
        {
            let mut st = self.st.borrow_mut();
            let st = &mut *st;
            let other = st.names.db.as_ref().is_some_and(|x| !Arc::ptr_eq(x, &db));
            if other {
                return; // the folder was read again meanwhile
            }
            st.names.db = Some(db);
            st.names.known.insert(href.clone(), names.clone());
            let open = st.open.as_ref().map(|o| &st.entries[o.entry].href);
            if open != Some(&href) {
                return;
            }
            st.names.open = names;
        }
        self.log(journal::INFO, text);
        self.names_vehicle();
        self.read_expected(false);
        self.names_changed();
    }

    /// Show the names, or the "i" that leads to them, everywhere.
    fn names_changed(&self) {
        self.show_faults();
        self.render_screen();
        self.refresh_request_detail();
        let ui = self.ui();
        let selected = ui.get_selected_data();
        self.refresh_data();
        if selected >= 0 {
            self.data_selected(selected as usize);
        }
    }

    fn fault_by_number(&self, number: &str) -> Option<Dtc> {
        let st = self.st.borrow();
        st.dtcs.iter().find(|d| d.number() == number).cloned()
    }

    fn about_fault(&self, number: &str) {
        let Some(d) = self.fault_by_number(number) else {
            return;
        };
        let ui = self.ui();
        let g = About::get(&ui);
        let st = self.st.borrow();
        let Some(o) = &st.open else { return };
        let note = st.names.fault(d.code);
        let mut l = vec![kv(
            tr("Fault code"),
            format!("{}  ·  {}", d.number(), d.obd()),
        )];
        if !d.failure.is_empty() {
            l.push(kv(tr("Kind of fault"), &d.failure));
        }
        if !d.flags.is_empty() {
            l.push(kv(tr("Status"), d.flags.join(", ")));
        }
        l.extend(note.iter().flat_map(|n| note_rows(n)));
        g.set_name(ss(&d.device));
        g.set_label(ss(note.map(|n| n.label.as_str()).unwrap_or_default()));
        g.set_help(ss(note.map(|n| n.help.join("\n")).unwrap_or_default()));
        g.set_rows(rows(l));
        g.set_expected(rows(Vec::new()));
        g.set_number(ss(number));
        g.set_noted(rows(Vec::new()));
        g.set_can_read(st.connected && !freeze::requests(&o.file, &d).is_empty());
        g.set_status(ss(""));
        g.set_show(true);
    }

    fn about_data(&self, name: &str) {
        let ui = self.ui();
        let g = About::get(&ui);
        let st = self.st.borrow();
        let Some(o) = &st.open else { return };
        let Some(note) = st.names.value(name) else {
            return;
        };
        let mut l = Vec::new();
        if let Some(v) = Self::read_value(o, name) {
            let unit = o.file.data.get(name).map_or("", |d| d.unit.as_str());
            l.push(kv(tr("Value"), format!("{v} {unit}").trim()));
        }
        l.extend(note_rows(note));
        if let Some(c) = o.file.data.get(name).map(|d| d.comment.trim()) {
            if !c.is_empty() {
                l.push(kv(tr("Comment"), c));
            }
        }
        g.set_name(ss(name));
        g.set_label(ss(&note.label));
        g.set_help(ss(note.help.join("\n")));
        g.set_rows(rows(l));
        g.set_expected(rows(expected_rows(&st.names.expected(name))));
        g.set_number(ss(""));
        g.set_noted(rows(Vec::new()));
        g.set_can_read(false);
        g.set_status(ss(""));
        g.set_show(true);
    }

    // ---------- what the module noted about a fault ----------

    /// Only service 19 reads leave here: see [`freeze::requests`].
    fn read_noted(&self) {
        let number = About::get(&self.ui()).get_number().to_string();
        let Some(d) = self.fault_by_number(&number) else {
            return;
        };
        let (asks, href) = {
            let st = self.st.borrow();
            let Some(o) = st.open.as_ref().filter(|_| st.connected) else {
                return;
            };
            let href = st.entries[o.entry].href.clone();
            (freeze::requests(&o.file, &d), href)
        };
        if asks.is_empty() {
            return;
        }
        self.begin(trf("Reading what was noted about fault {}", &[&number]));
        if !self.live() {
            let r = asks
                .into_iter()
                .map(|a| {
                    let r = self.demo_exchange(&a.bytes);
                    (a, r)
                })
                .collect();
            return self.noted_read(&href, &number, Ok(r));
        }
        let target = match self.live_target() {
            Ok(t) => t,
            Err(e) => return self.log(journal::ERROR, e),
        };
        let started = self.job(
            move |s, _| {
                let s = s.ok_or_else(module::not_connected)?;
                module::enter(s, &target, false)?;
                Ok(asks
                    .into_iter()
                    .map(|a| {
                        let r = s.request(&a.bytes).map_err(|e| e.to_string());
                        (a, r)
                    })
                    .collect())
            },
            move |a, r| a.noted_read(&href, &number, r),
        );
        let ui = self.ui();
        let g = About::get(&ui);
        g.set_busy(started);
        g.set_status(ss(if started {
            String::new()
        } else {
            tr("Something else is being read. Try again when it is done.")
        }));
    }

    fn noted_read(&self, href: &str, number: &str, r: Result<Answers, String>) {
        let ui = self.ui();
        let g = About::get(&ui);
        g.set_busy(false);
        let st = self.st.borrow();
        let Some(o) = &st.open else { return };
        if st.entries[o.entry].href != href || g.get_number() != number {
            return;
        }
        let mut found = Vec::new();
        let mut problem = None;
        match r {
            Err(e) => problem = Some(e),
            Ok(l) => {
                for (ask, r) in l {
                    match r.and_then(|r| freeze::decode(&o.file, &ask, &r)) {
                        Ok(n) => found.extend(n),
                        // a counter this module does not have
                        Err(e) => problem = Some(e),
                    }
                }
            }
        }
        g.set_status(ss(match (found.is_empty(), problem) {
            (false, _) => String::new(),
            (true, Some(e)) => trf("The module did not tell: {}", &[&e]),
            (true, None) => tr("The module has noted nothing about this fault."),
        }));
        let l = found.iter().map(|n| Self::noted_row(&st.names, o, n));
        g.set_noted(rows(l.collect()));
    }

    fn noted_row(names: &NamesState, o: &OpenEcu, n: &Noted) -> KeyValue {
        let mut key = match names.value(&n.data) {
            Some(x) => format!("{}  ({})", x.label, n.data),
            None if n.data.is_empty() => tr("Not described in ecu.zip"),
            None => o
                .file
                .data
                .get(&n.data)
                .map(|d| d.comment.trim())
                .filter(|c| !c.is_empty() && c.len() < 60)
                .map_or_else(|| n.data.clone(), |c| format!("{c}  ({})", n.data)),
        };
        if let Some(s) = n.snapshot {
            key = format!("{s}. {key}");
        }
        kv(key, format!("{} {}", n.value, n.unit).trim())
    }
}

type Answers = Vec<(freeze::Ask, Result<Vec<u8>, String>)>;
