//! Documentation mode: browse and search the repair sheets of the user's CLIP folder.
//!
//! It only shows files. Nothing here reaches the adapter, whatever a sheet
//! asks the reader to do.

use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use ddt_clip::db::ClipDb;
use ddt_clip::docs::{
    fault_number, obd_code, read_sheet, BlockKind, Docs, Entry, FaultNames, Group, Hint, Sheet,
    Target,
};
use slint::{Global, Model, ModelRc, VecModel};

use crate::i18n::{tr, trf};
use crate::{
    config, join_parts, journal, later, post, ss, App, Library, LibraryEntry, LibraryModule,
    LibraryNeed, LibraryRow, LibraryVehicle,
};

/// Lines shown of a search result.
const SHOWN: usize = 500;

/// A fault to open once the sheets are read.
#[derive(Clone)]
struct Wanted {
    number: String,
    /// number or project code of the vehicle
    vehicle: Option<String>,
    /// CLIP control unit
    unit: Option<String>,
}

/// A sheet that was open.
#[derive(Clone)]
struct Place {
    entry: Entry,
    at: usize,
}

struct Loaded {
    docs: Docs,
    db: Option<Arc<ClipDb>>,
}

#[derive(Default)]
pub struct LibraryState {
    docs: Option<Arc<Docs>>,
    db: Option<Arc<ClipDb>>,
    names: Arc<FaultNames>,
    /// name and vehicles, without "all"
    brands: Vec<(String, Vec<u16>)>,
    brand: Option<usize>,
    vehicle: Option<u16>,
    entries: Vec<Entry>,
    place: Option<Place>,
    history: Vec<Place>,
    links: Vec<Target>,
    /// row of each block of the open sheet
    rows: Vec<usize>,
    stop: Arc<AtomicBool>,
    wanted: Option<Wanted>,
}

/// The vehicles that are looked at; None: all.
type Scope = Option<HashSet<u16>>;

fn within(scope: &Scope, s: &Sheet) -> bool {
    scope
        .as_ref()
        .is_none_or(|v| s.vehicles.iter().any(|x| v.contains(x)))
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn kind_name(kind: u16) -> String {
    match kind {
        104 => tr("Confirming the fault"),
        106 | 111 | 402 => tr("Diagnosis"),
        108 | 110 => tr("Checking the part"),
        102 => tr("Reference values"),
        502 => tr("Before and after the repair"),
        501 => tr("Method"),
        101 | 201 | 401 => tr("Description"),
        109 => tr("How the fault is detected"),
        202 => tr("Ways it can fail"),
        203 => tr("Self-test"),
        212 => tr("What it does"),
        _ => tr("Sheet"),
    }
}

fn hint_text(h: Hint) -> String {
    let named = |code: String, name: String, unit: String| {
        let what = [code, name].join(" ").trim().to_string();
        if unit.is_empty() {
            what
        } else {
            format!("{what} ({unit})")
        }
    };
    match h {
        Hint::Value(c, n, u) => trf("[look at the value: {}]", &[&named(c, n, u)]),
        Hint::Command(c, n, u) => trf("[command of the module: {}]", &[&named(c, n, u)]),
        Hint::Faults(u) => trf("[look at the fault codes: {}]", &[&u]),
        Hint::Clear(u) => trf("[clear the fault codes: {}]", &[&u]),
        Hint::Wiring(w) => trf("[wiring diagram: {}]", &[&w]),
        Hint::Manual(m) => trf("[workshop manual: {}]", &[&m]),
        Hint::End => tr("[end]"),
    }
}

/// "X79/K9K/658" without the vehicle, for the chosen one.
fn variants(applies: &[String], code: Option<&str>) -> Vec<String> {
    let mine: Vec<&String> = applies
        .iter()
        .filter(|a| code.is_none_or(|c| a.split('/').next() == Some(c)))
        .collect();
    let all = if mine.is_empty() {
        applies.iter().collect()
    } else {
        mine
    };
    let mut out: Vec<String> = Vec::new();
    for a in all {
        let t = match code {
            Some(c) => a.strip_prefix(c).unwrap_or(a).trim_start_matches('/'),
            None => a,
        };
        if !t.is_empty() && !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// Add to the sheets of a fault what its component needs in any repair: the
/// reference values, and what to do before and after it.
fn whole_repair(docs: &Docs, e: &mut Entry, scope: &Scope) {
    let of = docs.sheets.partition_point(|s| s.component < e.component);
    let general = docs.sheets[of..]
        .iter()
        .enumerate()
        .take_while(|(_, s)| s.component == e.component)
        .filter(|(_, s)| s.fault.is_empty() && matches!(s.kind, 102 | 502) && within(scope, s))
        .map(|(i, _)| of + i);
    let mut general: Vec<usize> = general.filter(|i| !e.sheets.contains(i)).collect();
    general.sort_by_key(|i| (docs.sheets[*i].kind, *i));
    e.sheets.extend(general);
}

/// Short form of a list for one line.
pub fn some_of(v: &[String], most: usize) -> String {
    let mut t = v.iter().take(most).cloned().collect::<Vec<_>>().join(", ");
    if v.len() > most {
        t.push_str(&format!(" +{}", v.len() - most));
    }
    t
}

/// What the folder has of what is needed: path, what for, there, needed.
fn needs(data: &Path) -> Vec<LibraryNeed> {
    let inside = |dir: &Path, fits: &dyn Fn(&str) -> bool| {
        let rd = std::fs::read_dir(dir).ok()?;
        rd.flatten()
            .find(|e| fits(&e.file_name().to_string_lossy().to_lowercase()))
            .map(|e| e.path())
    };
    let clip = inside(data, &|n| n == "clip");
    let sub = |name: &'static str| {
        clip.as_ref()
            .and_then(|c| inside(c, &move |n| n.starts_with(name)))
    };
    let docs = sub("documentation");
    let links = docs
        .as_ref()
        .and_then(|d| inside(d, &|n| n.ends_with("doclinks")));
    let names = sub("vehicles").is_some() && sub("location").is_some() && sub("ecu").is_some();
    let need = |path: &str, what: String, there: bool, needed: bool| LibraryNeed {
        path: ss(path),
        what: ss(what),
        there,
        needed,
    };
    vec![
        need(
            "CLIP/Documentation/DocDb…/SIE/*.xml",
            tr("The repair sheets, one DocDb folder for each vehicle. Copy only the ones you need if you like."),
            Docs::find(data).is_some(),
            true,
        ),
        need(
            "CLIP/Documentation/…DocLinks",
            tr("The folder whose name ends with DocLinks. It links the modules to their sheets, so fault codes get their names."),
            links.is_some(),
            false,
        ),
        need(
            "CLIP/Ecu…, CLIP/Vehicles, CLIP/Location",
            tr("The three folders of CLIP mode. Brands, vehicle names and fault names come from them; without them vehicles are only numbers."),
            names,
            false,
        ),
    ]
}

impl App {
    pub(crate) fn wire_library(self: &Rc<Self>) {
        let ui = self.ui();
        let a = self.clone();
        ui.on_docs_mode_changed(move |on| a.set_docs_mode(on));
        let l = Library::get(&ui);
        macro_rules! on {
            ($m:ident, |$a:ident $(, $x:ident)*| $e:expr) => {{
                let $a = self.clone();
                l.$m(move |$($x),*| { $e; });
            }};
        }
        on!(on_reload, |a| a.library_load());
        on!(on_brand_changed, |a, i| a.library_brand(i));
        on!(on_vehicle_search, |a, t| a.library_vehicles(&t));
        on!(on_vehicle_picked, |a, i| a
            .library_vehicle(u16::try_from(i).ok()));
        on!(on_modules_changed, |a| a.library_modules());
        on!(on_guide_changed, |a| a.library_scope_changed());
        on!(on_module_picked, |a, i| a.library_module(i as usize));
        on!(on_query_changed, |a| a.library_search());
        on!(on_search_texts, |a| a.library_search_texts());
        on!(on_stop, |a| a
            .st
            .borrow()
            .library
            .stop
            .store(true, Ordering::Relaxed));
        on!(on_entry_picked, |a, i| a.library_entry(i as usize));
        on!(on_sheet_picked, |a, i| a.library_sheet(i as usize));
        on!(on_link, |a, i| a.library_link(i as usize));
        on!(on_back, |a| a.library_back());
        let a = self.clone();
        crate::Faults::get(&ui).on_guide(move |n| {
            let vehicle = {
                let st = a.st.borrow();
                let v = st.vehicle.and_then(|i| st.catalog.vehicles.get(i));
                v.map(|v| v.code.clone())
            };
            a.library_fault(&n, vehicle, None)
        });
        let a = self.clone();
        crate::Clip::get(&ui).on_guide(move |n| {
            let (vehicle, unit) = a.clip_place();
            a.library_fault(&n, vehicle, unit)
        });
    }

    fn set_docs_mode(&self, on: bool) {
        let ui = self.ui();
        if ui.get_docs_mode() == on {
            return;
        }
        ui.set_docs_mode(on);
        if !on {
            return;
        }
        crate::Clip::get(&ui).set_live(false);
        if self.st.borrow().library.docs.is_none() {
            self.library_load();
        }
    }

    // ---------- the folder ----------

    fn library_load(&self) {
        let ui = self.ui();
        let l = Library::get(&ui);
        if l.get_loading() {
            return;
        }
        l.set_loading(true);
        l.set_ready(false);
        l.set_problem(ss(""));
        l.set_needs(model(needs(&config::data_folder())));
        let db = self.clip_db();
        let language = self.clip_language();
        self.st.borrow().library.stop.store(true, Ordering::Relaxed);
        std::thread::spawn(move || {
            let data = config::data_folder();
            let r = Docs::find(&data).map(|root| {
                Docs::open(&root).map(|docs| {
                    // the names only help: the sheets work without them
                    let db = db.or_else(|| crate::clip::open_folder(&language)?.ok().map(Arc::new));
                    Loaded { docs, db }
                })
            });
            post(move |a| a.library_loaded(r));
        });
    }

    fn library_loaded(&self, r: Option<Result<Loaded, ddt_clip::ClipError>>) {
        let ui = self.ui();
        let l = Library::get(&ui);
        l.set_loading(false);
        let loaded = match r {
            None => return,
            Some(Err(e)) => {
                self.log(
                    journal::ERROR,
                    trf("Cannot read the repair sheets: {}", &[&e]),
                );
                l.set_problem(ss(e.to_string()));
                return;
            }
            Some(Ok(x)) => x,
        };
        let docs = Arc::new(loaded.docs);
        self.log(
            journal::OK,
            trf(
                "Repair sheets read: {} sheets for {} vehicles",
                &[&docs.sheets.len(), &docs.vehicles.len()],
            ),
        );
        let brands = self.library_brands(&docs, loaded.db.as_deref());
        let mut shown = vec![ss(tr("All brands"))];
        shown.extend(brands.iter().map(|(b, _)| ss(b)));
        l.set_brands(model(shown));
        l.set_brand(0);
        l.set_vehicle(ss(""));
        l.set_query(ss(""));
        l.set_module_filter(ss(""));
        l.set_ready(true);
        l.set_show_needs(false);
        let db = loaded.db;
        let wanted = {
            let mut st = self.st.borrow_mut();
            let wanted = st.library.wanted.take();
            st.library = LibraryState {
                docs: Some(docs.clone()),
                db: db.clone(),
                brands,
                ..Default::default()
            };
            wanted
        };
        self.library_scope_changed();
        if let Some(db) = db {
            std::thread::spawn(move || {
                let names = Arc::new(FaultNames::read(&docs, &db));
                post(move |a| {
                    let same = {
                        let mut st = a.st.borrow_mut();
                        let same = st
                            .library
                            .docs
                            .as_ref()
                            .is_some_and(|d| Arc::ptr_eq(d, &docs));
                        if same {
                            st.library.names = names;
                        }
                        same
                    };
                    // the lines on the screen get their names
                    if same {
                        a.library_show_entries(None);
                        a.library_head();
                    }
                });
            });
        }
        if let Some(w) = wanted {
            self.library_want(w);
        }
    }

    /// The lists of the folder say which vehicle belongs to which brand. The
    /// built-in names add the brands that have no list of their own.
    fn library_brands(&self, docs: &Docs, db: Option<&ClipDb>) -> Vec<(String, Vec<u16>)> {
        let Some(db) = db else { return Vec::new() };
        let mut out: Vec<(String, Vec<u16>)> = db
            .brands()
            .into_iter()
            .map(|(b, numbers)| {
                let b = if b == "RSM" { "Samsung".into() } else { b };
                (b, numbers.iter().filter_map(|n| docs.vehicle(n)).collect())
            })
            .collect();
        let listed = out.len();
        let names = ddt_core::vehicles::VehicleCatalog::from_json(crate::VEHICLE_NAMES);
        let names = names.map(|c| c.vehicles).unwrap_or_default();
        for v in &db.vehicles {
            let Some(at) = docs.vehicle(&v.number()) else {
                continue;
            };
            for b in names
                .iter()
                .filter(|n| n.code.eq_ignore_ascii_case(&v.code))
                .filter_map(|n| n.brand())
            {
                match out.iter().position(|(x, _)| x == b) {
                    Some(i) if i < listed => {}
                    Some(i) => {
                        if !out[i].1.contains(&at) {
                            out[i].1.push(at)
                        }
                    }
                    None => out.push((b.to_string(), vec![at])),
                }
            }
        }
        out.retain(|(_, v)| !v.is_empty());
        out.sort();
        out
    }

    // ---------- what to look at ----------

    fn library_scope(&self) -> Scope {
        let st = self.st.borrow();
        let l = &st.library;
        match (l.vehicle, l.brand.and_then(|b| l.brands.get(b))) {
            (Some(v), _) => Some(HashSet::from([v])),
            (None, Some((_, v))) => Some(v.iter().copied().collect()),
            _ => None,
        }
    }

    /// Name and project code of a vehicle.
    fn library_vehicle_name(&self, v: u16) -> (String, String) {
        let st = self.st.borrow();
        let Some(docs) = &st.library.docs else {
            return Default::default();
        };
        let number = &docs.vehicles[usize::from(v)].number;
        let db = st.library.db.as_ref();
        db.and_then(|db| db.vehicles.iter().find(|r| &r.number() == number))
            .map_or_else(
                || (trf("Vehicle {}", &[number]), String::new()),
                |r| (r.name.clone(), r.code.clone()),
            )
    }

    fn library_brand(&self, i: i32) {
        {
            let mut st = self.st.borrow_mut();
            st.library.brand = usize::try_from(i - 1).ok();
            st.library.vehicle = None;
        }
        Library::get(&self.ui()).set_vehicle(ss(""));
        self.library_scope_changed();
    }

    fn library_vehicles(&self, filter: &str) {
        let of_brand: Vec<u16> = {
            let st = self.st.borrow();
            let Some(docs) = &st.library.docs else { return };
            match st.library.brand.and_then(|b| st.library.brands.get(b)) {
                Some((_, v)) => v.clone(),
                None => (0..docs.vehicles.len() as u16).collect(),
            }
        };
        let filter = filter.to_lowercase();
        let mut rows: Vec<LibraryVehicle> = of_brand
            .into_iter()
            .map(|v| (v, self.library_vehicle_name(v)))
            .filter(|(_, (n, c))| {
                let t = format!("{n} {c}").to_lowercase();
                filter.split_whitespace().all(|w| t.contains(w))
            })
            .map(|(v, (n, c))| LibraryVehicle {
                name: ss(n),
                code: ss(c),
                index: i32::from(v),
            })
            .collect();
        rows.sort_by(|a, b| (&a.name, &a.code).cmp(&(&b.name, &b.code)));
        if filter.trim().is_empty() {
            rows.insert(
                0,
                LibraryVehicle {
                    index: -1,
                    ..Default::default()
                },
            );
        }
        Library::get(&self.ui()).set_vehicles(model(rows));
    }

    fn library_vehicle(&self, v: Option<u16>) {
        self.st.borrow_mut().library.vehicle = v;
        let name = v.map(|v| self.library_vehicle_name(v));
        let name = name.map(|(n, c)| {
            if c.is_empty() {
                n
            } else {
                format!("{n} / {c}")
            }
        });
        Library::get(&self.ui()).set_vehicle(ss(name.unwrap_or_default()));
        self.library_scope_changed();
    }

    fn library_scope_changed(&self) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let module = l.get_module();
        self.library_close();
        self.library_modules();
        if l.get_query().trim().is_empty() {
            let still = l.get_modules().iter().any(|m| m.index == module);
            if module >= 0 && still {
                self.library_module(module as usize);
            } else {
                l.set_module(-1);
                self.library_show_entries(Some(Vec::new()));
            }
        } else {
            self.library_search();
        }
    }

    /// The list on the left.
    fn library_modules(&self) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let Some(docs) = self.st.borrow().library.docs.clone() else {
            return;
        };
        let scope = self.library_scope();
        // faults and sheets of each component
        let mut has = vec![(0usize, 0usize); docs.components.len()];
        let mut last = (usize::MAX, "");
        for s in docs.sheets.iter().filter(|s| within(&scope, s)) {
            let h = &mut has[s.component];
            h.1 += 1;
            if !s.fault.is_empty() && last != (s.component, s.fault.as_str()) {
                h.0 += 1;
                last = (s.component, s.fault.as_str());
            }
        }
        let guide = l.get_guide();
        let groups = [Group::Module, Group::Part, Group::Symptom, Group::Method];
        let mut counts = [0; 4];
        let filter = l.get_module_filter().to_lowercase();
        let mut rows = Vec::new();
        for (i, c) in docs.components.iter().enumerate() {
            let at = groups.iter().position(|g| *g == c.group).unwrap_or(0);
            let (faults, sheets) = has[i];
            if sheets == 0 {
                continue;
            }
            counts[at] += 1;
            let name = c.name.to_lowercase();
            let shown = if guide {
                faults > 0
            } else {
                at as i32 == l.get_group()
            };
            if !shown || !filter.split_whitespace().all(|w| name.contains(w)) {
                continue;
            }
            rows.push(LibraryModule {
                name: ss(&c.name),
                detail: ss(if guide {
                    trf("{} fault codes", &[&faults])
                } else if faults > 0 {
                    trf("{} fault codes, {} sheets", &[&faults, &sheets])
                } else {
                    trf("{} sheets", &[&sheets])
                }),
                index: i as i32,
            });
        }
        rows.sort_by_key(|r| r.name.to_lowercase());
        l.set_counts(model(counts.to_vec()));
        l.set_modules(model(rows));
    }

    fn library_module(&self, component: usize) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let Some(docs) = self.st.borrow().library.docs.clone() else {
            return;
        };
        self.st.borrow().library.stop.store(true, Ordering::Relaxed);
        let scope = self.library_scope();
        let sheets = docs.sheets.iter().enumerate();
        let sheets = sheets.filter(|(_, s)| s.component == component && within(&scope, s));
        let entries = docs.entries(sheets.map(|(i, _)| i));
        l.set_query(ss(""));
        l.set_module(component as i32);
        self.library_show_entries(Some(entries));
    }

    // ---------- search ----------

    fn library_search(&self) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let query = l.get_query().to_string();
        let (docs, names) = {
            let st = self.st.borrow();
            st.library.stop.store(true, Ordering::Relaxed);
            let Some(d) = st.library.docs.clone() else {
                return;
            };
            (d, st.library.names.clone())
        };
        l.set_module(-1);
        if query.trim().chars().count() < 2 {
            self.library_show_entries(Some(Vec::new()));
            return;
        }
        let scope = self.library_scope();
        let mine = |v: u16| scope.as_ref().is_none_or(|s| s.contains(&v));
        let found = docs.search(&query, &|s| within(&scope, s), &|s| {
            let name = names.get(s.component, &s.fault, &mine);
            format!("{name} {}", kind_name(s.kind))
        });
        self.library_show_entries(Some(found));
    }

    fn library_search_texts(&self) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let query = l.get_query().to_string();
        if query.trim().chars().count() < 2 || l.get_searching() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let docs = {
            let mut st = self.st.borrow_mut();
            let Some(d) = st.library.docs.clone() else {
                return;
            };
            st.library.stop = stop.clone();
            d
        };
        let scope = self.library_scope();
        let total = docs.sheets.iter().filter(|s| within(&scope, s)).count();
        let done = Arc::new(AtomicUsize::new(0));
        l.set_module(-1);
        l.set_progress(0.0);
        l.set_searching(true);
        library_progress(self, done.clone(), total);
        std::thread::spawn(move || {
            let r = docs.search_texts(&query, &|s| within(&scope, s), &stop, &done);
            post(move |a| {
                Library::get(&a.ui()).set_searching(false);
                let same = Arc::ptr_eq(&a.st.borrow().library.stop, &stop);
                if let Some(found) = r.filter(|_| same) {
                    a.library_show_entries(Some(found));
                }
            });
        });
    }

    /// Show these entries; None: the same ones again.
    fn library_show_entries(&self, entries: Option<Vec<Entry>>) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let scope = self.library_scope();
        let mine = |v: u16| scope.as_ref().is_none_or(|s| s.contains(&v));
        if entries.is_some() {
            l.set_entry(-1);
        }
        let mut st = self.st.borrow_mut();
        let Some(docs) = st.library.docs.clone() else {
            return;
        };
        let guide = l.get_guide();
        if let Some(mut e) = entries {
            if guide {
                e.retain(|e| !e.fault.is_empty());
                e.iter_mut().for_each(|e| whole_repair(&docs, e, &scope));
            }
            st.library.entries = e;
        }
        if guide {
            // by name; the ones without a name last, by number
            let l = &mut st.library;
            let names = l.names.clone();
            l.entries.sort_by_cached_key(|e| {
                let n = names.get(e.component, &e.fault, &mine);
                (n.is_empty(), n.to_lowercase(), e.component, e.fault.clone())
            });
        }
        let s = &st.library;
        let one = l.get_module() >= 0;
        let rows = s.entries.iter().take(SHOWN).enumerate().map(|(i, e)| {
            let c = &docs.components[e.component];
            let mut kinds: Vec<String> = Vec::new();
            for k in &e.sheets {
                let k = kind_name(docs.sheets[*k].kind);
                if !kinds.contains(&k) {
                    kinds.push(k);
                }
            }
            let kinds = kinds.join(", ");
            let fault = s.names.get(e.component, &e.fault, &mine);
            let (title, detail) = match (fault.is_empty(), one) {
                (true, true) if e.fault.is_empty() => (kinds, trf("{} sheets", &[&e.sheets.len()])),
                (true, _) => (c.name.clone(), kinds),
                (false, true) => (fault, kinds),
                (false, false) => (fault, join_parts(&[&c.name, &kinds])),
            };
            let number = fault_number(&e.fault);
            if guide {
                // the name first, its code behind it
                let name = s.names.get(e.component, &e.fault, &mine);
                let name = if name.is_empty() { tr("Fault") } else { name };
                return LibraryEntry {
                    title: ss(format!("{name} ({number}, {})", obd_code(&e.fault))),
                    detail: ss(&c.name),
                    index: i as i32,
                    ..Default::default()
                };
            }
            LibraryEntry {
                number: ss(number),
                obd: ss(obd_code(&e.fault)),
                title: ss(title),
                detail: ss(detail),
                index: i as i32,
            }
        });
        l.set_entries(model(rows.collect()));
        let n = s.entries.len();
        let asked = one || l.get_query().trim().chars().count() >= 2;
        l.set_status(ss(match n {
            0 if asked => {
                tr("Nothing found. Try fewer words, another vehicle, or search in the texts too.")
            }
            0 => String::new(),
            n if n > SHOWN => trf("{} found, the first {} are shown", &[&n, &SHOWN]),
            n => trf("{} found", &[&n]),
        }));
    }

    // ---------- a sheet ----------

    fn library_close(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.library.place = None;
            st.library.history.clear();
        }
        let ui = self.ui();
        let l = Library::get(&ui);
        l.set_open(false);
        l.set_can_go_back(false);
        l.set_entry(-1);
    }

    fn library_entry(&self, i: usize) {
        let entry = {
            let mut st = self.st.borrow_mut();
            st.library.history.clear();
            st.library.entries.get(i).cloned()
        };
        let Some(entry) = entry else { return };
        Library::get(&self.ui()).set_entry(i as i32);
        self.library_open(Place { entry, at: 0 });
    }

    fn library_open(&self, p: Place) {
        let Some(docs) = self.st.borrow().library.docs.clone() else {
            return;
        };
        let code = self.library_code();
        let names: Vec<_> = p
            .entry
            .sheets
            .iter()
            .map(|i| {
                let v = variants(&docs.applies(*i), code.as_deref());
                let kind = kind_name(docs.sheets[*i].kind);
                ss(join_parts(&[&kind, &some_of(&v, 4)]))
            })
            .collect();
        let ui = self.ui();
        let l = Library::get(&ui);
        l.set_sheets(model(names));
        let at = p.at;
        self.st.borrow_mut().library.place = Some(p);
        self.library_head();
        self.library_sheet(at);
    }

    /// Project code of the chosen vehicle.
    fn library_code(&self) -> Option<String> {
        let v = self.st.borrow().library.vehicle?;
        Some(self.library_vehicle_name(v).1).filter(|c| !c.is_empty())
    }

    /// Title of the open sheet.
    fn library_head(&self) {
        let scope = self.library_scope();
        let mine = |v: u16| scope.as_ref().is_none_or(|s| s.contains(&v));
        let st = self.st.borrow();
        let (Some(docs), Some(p)) = (&st.library.docs, &st.library.place) else {
            return;
        };
        let e = &p.entry;
        let fault = st.library.names.get(e.component, &e.fault, &mine);
        let number = fault_number(&e.fault);
        let ui = self.ui();
        let l = Library::get(&ui);
        l.set_title(ss(&docs.components[e.component].name));
        l.set_subtitle(ss(join_parts(&[&number, &obd_code(&e.fault), &fault])));
        l.set_can_go_back(!st.library.history.is_empty());
    }

    fn library_sheet(&self, at: usize) {
        let (docs, sheet) = {
            let mut st = self.st.borrow_mut();
            let Some(docs) = st.library.docs.clone() else {
                return;
            };
            let Some(p) = st.library.place.as_mut() else {
                return;
            };
            let Some(sheet) = p.entry.sheets.get(at).copied() else {
                return;
            };
            p.at = at;
            (docs, sheet)
        };
        let scope = self.library_scope();
        let ui = self.ui();
        let l = Library::get(&ui);
        let blocks = docs.text(sheet).and_then(|t| read_sheet(&t, &hint_text));
        let blocks = match blocks {
            Ok(b) => b,
            Err(e) => {
                self.log(
                    journal::ERROR,
                    trf("Cannot read the repair sheets: {}", &[&e]),
                );
                Vec::new()
            }
        };
        let mut rows: Vec<LibraryRow> = Vec::new();
        let mut links = Vec::new();
        let mut starts = Vec::new();
        for b in blocks {
            starts.push(rows.len());
            let kind = match b.kind {
                BlockKind::Title => 0,
                BlockKind::Step => 1,
                BlockKind::Text => 2,
                BlockKind::Item => 3,
                BlockKind::Note => 4,
                BlockKind::Caution => 5,
                BlockKind::Warning => 6,
                BlockKind::Question => 7,
                BlockKind::Yes => 8,
                BlockKind::No => 9,
                BlockKind::TableHead => 10,
                BlockKind::TableRow => 11,
            };
            let row = |kind, text: &str, link| LibraryRow {
                kind,
                indent: b.indent as i32,
                text: ss(text),
                cells: ModelRc::default(),
                link,
            };
            let mut r = row(kind, &b.text, -1);
            r.cells = model(b.cells.iter().map(ss).collect());
            rows.push(r);
            for (label, to) in b.links {
                let leads = match &to {
                    Target::Step(_) => true,
                    Target::Sheet(n) => !docs.linked(n, &|s| within(&scope, s)).is_empty(),
                };
                if leads {
                    rows.push(row(12, &label, links.len() as i32));
                    links.push(to);
                }
            }
        }
        {
            let mut st = self.st.borrow_mut();
            st.library.links = links;
            st.library.rows = starts;
        }
        let code = self.library_code();
        let v = variants(&docs.applies(sheet), code.as_deref());
        l.set_applies(ss(some_of(&v, 12)));
        l.set_sheet(at as i32);
        l.set_goto(-1);
        l.set_rows(model(rows));
        l.set_open(true);
        l.set_shown(l.get_shown().wrapping_add(1));
    }

    fn library_link(&self, i: usize) {
        let ui = self.ui();
        let l = Library::get(&ui);
        let (docs, to) = {
            let st = self.st.borrow();
            let (Some(d), Some(t)) = (st.library.docs.clone(), st.library.links.get(i).cloned())
            else {
                return;
            };
            (d, t)
        };
        match to {
            Target::Step(block) => {
                let row = self.st.borrow().library.rows.get(block).copied();
                // the same step again scrolls again
                l.set_goto(-1);
                later(0, move |a| {
                    Library::get(&a.ui()).set_goto(row.map_or(-1, |r| r as i32));
                });
            }
            Target::Sheet(name) => {
                let scope = self.library_scope();
                let sheets = docs.linked(&name, &|s| within(&scope, s));
                let Some(entry) = docs.entries(sheets).into_iter().next() else {
                    return;
                };
                {
                    let mut st = self.st.borrow_mut();
                    let from = st.library.place.clone();
                    st.library.history.extend(from);
                }
                self.library_open(Place { entry, at: 0 });
            }
        }
    }

    fn library_back(&self) {
        let p = self.st.borrow_mut().library.history.pop();
        if let Some(p) = p {
            self.library_open(p);
        }
    }

    // ---------- from a fault code ----------

    /// Show the repair sheets of a fault that was read from a module.
    fn library_fault(&self, number: &str, vehicle: Option<String>, unit: Option<String>) {
        let w = Wanted {
            number: number.to_string(),
            vehicle,
            unit,
        };
        let ready = self.st.borrow().library.docs.is_some();
        if ready {
            self.set_docs_mode(true);
            self.library_want(w);
        } else {
            self.st.borrow_mut().library.wanted = Some(w);
            self.set_docs_mode(true);
        }
    }

    fn library_want(&self, w: Wanted) {
        let ui = self.ui();
        let l = Library::get(&ui);
        l.set_show_needs(false);
        let Some(docs) = self.st.borrow().library.docs.clone() else {
            return;
        };
        // the vehicle only when there is no doubt about it
        let mut fit: Vec<u16> = Vec::new();
        if let Some(v) = &w.vehicle {
            let code = v.to_uppercase();
            let code = code.split("PH").next().unwrap_or("");
            fit = (0..docs.vehicles.len() as u16)
                .filter(|i| {
                    docs.vehicles[usize::from(*i)].number == *v
                        || (!code.is_empty() && self.library_vehicle_name(*i).1 == code)
                })
                .collect();
        }
        self.st.borrow_mut().library.brand = None;
        l.set_guide(false);
        l.set_brand(0);
        l.set_query(ss(&w.number));
        self.library_vehicle(fit.first().copied().filter(|_| fit.len() == 1));
        let empty = |a: &App| a.st.borrow().library.entries.is_empty();
        // without the failure type: the part is the same
        if empty(self) {
            if let Some((part, _)) = w.number.split_once('-') {
                l.set_query(ss(part));
                self.library_search();
            }
        }
        let open = {
            let st = self.st.borrow();
            let own = w.unit.and_then(|u| docs.component_of(&u));
            let all = &st.library.entries;
            all.iter()
                .position(|e| Some(e.component) == own)
                .or((all.len() == 1).then_some(0))
        };
        if let Some(i) = open.filter(|i| *i < SHOWN) {
            self.library_entry(i);
        }
    }
}

/// Move the bar while a search in the texts runs.
fn library_progress(a: &App, done: Arc<AtomicUsize>, total: usize) {
    let ui = a.ui();
    let l = Library::get(&ui);
    if !l.get_searching() {
        return;
    }
    l.set_progress(done.load(Ordering::Relaxed) as f32 / total.max(1) as f32);
    later(200, move |a| library_progress(a, done, total));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_of_the_chosen_vehicle() {
        let a: Vec<String> = ["X79/K9K/658", "X79/F4R", "XJD/SSESP", "X52"]
            .map(String::from)
            .to_vec();
        assert_eq!(variants(&a, Some("X79")), ["K9K/658", "F4R"]);
        assert_eq!(variants(&a, Some("X52")), Vec::<String>::new());
        assert_eq!(variants(&a, None).len(), 4);
        assert_eq!(some_of(&a, 2), "X79/K9K/658, X79/F4R +2");
    }

    #[test]
    fn the_folder_check_tells_what_is_missing() {
        let dir = std::env::temp_dir().join(format!("library-needs-{}", std::process::id()));
        let there = |d: &Path| needs(d).iter().map(|n| n.there).collect::<Vec<_>>();
        std::fs::create_dir_all(dir.join("CLIP")).unwrap();
        assert_eq!(there(&dir), [false, false, false]);
        std::fs::create_dir_all(dir.join("CLIP/Documentation/DocDb1/SIE")).unwrap();
        assert_eq!(there(&dir), [true, false, false]);
        for d in ["Documentation/XDocLinks", "Vehicles", "Location", "EcuX"] {
            std::fs::create_dir_all(dir.join("CLIP").join(d)).unwrap();
        }
        assert_eq!(there(&dir), [true, true, true]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
