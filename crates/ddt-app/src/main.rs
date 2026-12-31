//! DDT4All desktop client.
//!
//! Browses the DDT database (`ecu.zip`): vehicles, ECUs, their screens, requests
//! and data definitions. Until the adapter layer lands, values are simulated
//! from each request's default reply, and every request still goes through the
//! core safety policy, exactly as it will with a real adapter.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backup;
mod clip;
mod clip_backup;
mod clip_demo;
mod clip_procedure;
mod config;
mod conn;
mod demo;
mod i18n;
mod journal;
mod library;
mod module;
mod names;
mod report;
mod restore;
mod shot;
mod update;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use conn::{Cmd, Conn, Evt};
use ddt_core::layout::{parse_color, Field, Layout, Screen};
use ddt_core::stored;
use ddt_core::vehicles::VehicleCatalog;
use ddt_core::IdentMatch;
use ddt_core::{
    Danger, EcuDatabase, EcuFile, EcuIdent, EcuRequest, Protocol, SafetyMode, SafetyPolicy,
    SafetyVerdict,
};
use ddt_transport::diag::Diagnostics;
use ddt_transport::link::{list_serial_ports, PortInfo};
use ddt_transport::scan::RawIdent;
use ddt_transport::session::{CanSpeed, SessionError};
use ddt_transport::{AdapterKind, AdapterProfile, BAUD_AUTO};
use i18n::{tr, trf};
use journal::Journal;
use slint::{Color, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

slint::include_modules!();

/// "a · b · c", leaving out empty parts.
fn join_parts(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

const UISCALE: f64 = 8.0;

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

fn proto_name(p: Protocol) -> &'static str {
    match p {
        Protocol::Can => "CAN",
        Protocol::Kwp2000 => "KWP2000",
        Protocol::Iso8 => "ISO8",
        Protocol::Doip => "DoIP",
        Protocol::Unknown => "?",
    }
}

fn spaced_hex(s: &str) -> String {
    let c: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    c.as_bytes()
        .chunks(2)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn color_of(s: &str, fallback: Color) -> (Color, bool) {
    match parse_color(s) {
        Some((r, g, b)) => (Color::from_rgb_u8(r, g, b), true),
        None => (fallback, false),
    }
}

fn decode_gif(bytes: &[u8]) -> Option<Image> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let buf =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());
    Some(Image::from_rgba8(buf))
}

/// One ECU file in the list (several identifications can share a file).
struct EcuEntry {
    href: String,
    name: String,
    group: String,
    addr: String,
    protocol: Protocol,
    idents: Vec<EcuIdent>,
    /// vehicle project codes (upper case)
    projects: BTreeSet<String>,
}

use config::{VehEcu, VehicleState};

/// What a reply from the adapter is for.
struct Pending {
    request: String,
    /// manual request from the Requests tab
    manual: bool,
    /// part of an ECU backup
    backup: bool,
}

/// A running ECU backup.
struct BackupRun {
    plan: backup::Plan,
    next: usize,
    results: Vec<backup::ReadResult>,
    started: chrono::DateTime<chrono::Local>,
    stop: bool,
    waiting: bool,
}

/// A send that waits for the user: for a backup of the module first, or for
/// the confirmation of a request that can damage it.
#[derive(Clone, Copy)]
enum Waiting {
    /// a button of the screen (item index)
    Button(usize),
    /// "Send" on the Requests tab (request index)
    Request(usize),
}

/// A parameter and its value as shown.
type Input = (String, String);

/// Present answers of the module, by the request that reads them.
type Present = HashMap<Vec<u8>, Vec<u8>>;

/// A request with its final bytes.
struct Ready {
    name: String,
    /// values the user typed
    typed: Vec<Input>,
    /// None: the ECU file has no such request
    stream: Option<String>,
}

/// Writes stored values, so the ones left alone must be kept.
fn keeps(r: &EcuRequest) -> bool {
    !r.sendbyte_dataitems.is_empty()
        && ddt_transport::parse_hex(&r.sentbytes).is_some_and(|b| stored::read_for(&b).is_some())
}

/// Read a value. Some modules answer only in the extended session, which the
/// buttons of their screens open first: `opened` tells that it was needed.
fn read_present(
    s: &mut ddt_transport::DiagSession,
    q: &[u8],
    opened: &mut bool,
) -> Result<Vec<u8>, String> {
    let first = s.request(q).map_err(|e| e.to_string());
    if *opened || matches!(&first, Ok(r) if r.first() != Some(&0x7F)) {
        return first;
    }
    match s.request(&[0x10, 0x03]) {
        Ok(r) if r.first() == Some(&0x50) => *opened = true,
        _ => return first,
    }
    s.request(q).map_err(|e| e.to_string())
}

/// How an ECU is reached on CAN.
#[derive(Clone)]
struct Target {
    label: String,
    tx: String,
    rx: String,
    speed: CanSpeed,
}

/// What a canvas item refers to.
enum ItemRef {
    Label,
    Display { request: String, data: String },
    Input { data: String },
    Button(usize),
}

struct OpenEcu {
    entry: usize,
    file: EcuFile,
    layout: Layout,
    /// request name -> decoded values of its (simulated) reply
    values: HashMap<String, BTreeMap<String, Option<String>>>,
    screen: Option<usize>,
    items: Vec<ItemRef>,
    /// data name -> value typed or picked on the current screen
    inputs: HashMap<String, String>,
    request_view: Vec<usize>,
    data_view: Vec<String>,
    /// requests the ECU did not answer (negative reply, timeout, bad reply):
    /// their fields are shown orange
    failed: HashSet<String>,
}

impl OpenEcu {
    /// Remember whether a read got a usable answer.
    fn mark(&mut self, request: &str, answered: bool) {
        if answered {
            self.failed.remove(request);
        } else {
            self.failed.insert(request.to_string());
        }
    }
}

struct State {
    db: Option<Rc<EcuDatabase>>,
    data_dir: Option<PathBuf>,
    catalog: VehicleCatalog,
    vehicle: Option<usize>,
    /// the brand open in the vehicle picker, lower case (Some(None): "Other")
    picker_brand: Option<Option<String>>,
    /// the ecu.zip last seen while waiting for one, and whether it was tried
    zip_seen: Option<(PathBuf, (u64, std::time::SystemTime))>,
    zip_tried: bool,
    /// names lists in use, and as last seen on the disk
    names_used: Vec<config::NameList>,
    names_seen: Vec<config::NameList>,
    entries: Vec<EcuEntry>,
    open: Option<OpenEcu>,
    policy: SafetyPolicy,
    settings: config::Settings,
    group_filter: Option<String>,
    vecus: Vec<VehEcu>,
    /// adapter session is open (demo included)
    connected: bool,
    /// the open session is the demo bus
    demo: bool,
    profile: AdapterProfile,
    /// the serial ports offered in the start dialog
    ports: Vec<PortInfo>,
    /// every serial port of the system, as last listed
    all_ports: Vec<PortInfo>,
    /// the port list is being read in the background
    listing_ports: bool,
    ble_devices: Vec<ddt_transport::ble::BleDevice>,
    /// names of the installed J2534 drivers, as shown in the port box
    j2534_drivers: Vec<String>,
    pending: HashMap<u64, Pending>,
    next_tag: u64,
    scanning: bool,
    /// when the scan started and how many addresses it asks
    scan_started: Option<(std::time::Instant, usize)>,
    backup: Option<BackupRun>,
    /// demo ECUs: plausible replies, simulated writes
    demo_ecu: demo::DemoEcu,
    /// Backup browser: a saved backup shown on the screens (nothing is sent)
    backup_view: Option<backup::Loaded>,
    /// the backups listed in the Backup browser
    backup_list: Vec<backup::Saved>,
    /// folder of the last backup
    backup_dir: Option<PathBuf>,
    /// the connected adapter: its own name, version, port and speed
    adapter_name: String,
    adapter_version: String,
    adapter_link: String,
    voltage: Option<f32>,
    /// voltage reads in a row without an answer
    voltage_misses: u32,
    /// a newer version, once found
    update: Option<update::Update>,
    /// the result shown in the diagnostics dialog
    diagnostics: Option<Diagnostics>,
    /// the send shown in the confirmation or "backup first" dialog
    waiting: Option<Waiting>,
    /// ECU files that have a backup, or whose user went on without one,
    /// since the adapter was connected
    backup_settled: HashSet<String>,
    /// newest lines shown in the backup dialog
    backup_feed: std::collections::VecDeque<String>,
    /// a job (fault codes, restore, CLIP) is running on the connection thread
    job: bool,
    /// fault codes of the open ECU, as last read
    dtcs: Vec<ddt_core::dtc::Dtc>,
    /// writing a backup back
    restore: module::RestoreRun,
    /// CLIP mode
    clip: clip::ClipState,
    /// Documentation mode: the repair sheets
    library: library::LibraryState,
    /// names of the CLIP folder for the open ECU
    names: names::NamesState,
}

struct App {
    ui: slint::Weak<AppWindow>,
    st: RefCell<State>,
    journal: RefCell<Journal>,
    conn: Conn,
}

impl App {
    fn ui(&self) -> AppWindow {
        self.ui.upgrade().expect("window alive")
    }

    /// Name of the open ECU, for the log.
    fn ecu_label(&self) -> String {
        let st = self.st.borrow();
        st.open
            .as_ref()
            .map(|o| st.entries[o.entry].name.clone())
            .unwrap_or_default()
    }

    fn log(&self, level: i32, text: String) {
        let ecu = self.ecu_label();
        for l in text.trim_start().lines() {
            self.journal.borrow_mut().line(level, &ecu, l);
        }
        self.log_changed();
    }

    /// Start a new block in the log (one user action).
    fn begin(&self, title: String) {
        let ecu = self.ecu_label();
        self.journal.borrow_mut().begin(&ecu, &title);
        self.log_changed();
    }

    /// Keep the newest log line in view (after the list has been laid out).
    fn log_changed(&self) {
        for ms in [20, 120] {
            let w = self.ui.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || {
                if let Some(ui) = w.upgrade() {
                    ui.invoke_log_to_end();
                }
            });
        }
    }

    /// Requests go to the vehicle (not the demo bus, not simulated).
    fn live(&self) -> bool {
        let st = self.st.borrow();
        st.connected && !st.demo
    }

    // ---------- database ----------

    fn load_database(&self, dir: &Path) {
        match EcuDatabase::load_dir(dir) {
            Ok(db) if db.numecu > 0 => {
                let n = db.numecu;
                {
                    let mut st = self.st.borrow_mut();
                    st.db = Some(Rc::new(db));
                    st.data_dir = Some(dir.to_path_buf());
                    st.open = None;
                }
                self.log(
                    4,
                    trf(
                        "Database loaded: {} ECU files from {}",
                        &[&n, &dir.display()],
                    ),
                );
                self.rebuild_entries();
                self.apply_vehicle_names(dir);
            }
            Ok(_) => {
                self.log(3, trf("No ecu.zip found in {}", &[&dir.display()]));
            }
            Err(e) => self.log(3, trf("Database error: {}", &[&e])),
        }
        self.refresh_all();
    }

    /// The vehicle list comes from the loaded database itself: one entry per
    /// project code its ECU files name. The names are built in. The
    /// user's own `vehicles.json` next to ecu.zip comes before them, DDT4All's
    /// `projects.json` only names what they do not know. A code in no list is
    /// shown as it is.
    fn apply_vehicle_names(&self, dir: &Path) {
        let mut unreadable = Vec::new();
        let mut st = self.st.borrow_mut();
        let keep = st
            .vehicle
            .and_then(|i| st.catalog.vehicles.get(i))
            .map(|v| v.code.clone())
            .or_else(|| st.settings.last_vehicle.vehicle.clone());
        let codes: BTreeSet<String> = st
            .entries
            .iter()
            .flat_map(|e| e.projects.iter().cloned())
            .collect();
        st.catalog.vehicles = codes
            .into_iter()
            .map(|code| ddt_core::vehicles::Vehicle {
                name: code.clone(),
                code,
            })
            .collect();
        let lists = Self::name_lists(dir);
        let mut named = 0;
        let (own, stock): (Vec<_>, Vec<_>) = lists.iter().partition(|(p, ..)| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("vehicles"))
        });
        for list in own
            .into_iter()
            .map(Some)
            .chain([None])
            .chain(stock.into_iter().map(Some))
        {
            named += match list {
                None => st.catalog.apply_names(VEHICLE_NAMES),
                Some((path, ..)) => match std::fs::read(path) {
                    Ok(b) => st.catalog.apply_names(&b),
                    Err(e) => {
                        unreadable.push(format!("{}: {e}", path.display()));
                        0
                    }
                },
            };
        }
        st.names_used = lists.clone();
        st.names_seen = lists;
        st.catalog.sort_by_name();
        st.vehicle = keep.and_then(|c| {
            let c = c.to_uppercase();
            st.catalog.vehicles.iter().position(|v| v.code == c)
        });
        // the numbers of the brands may have changed
        st.picker_brand = None;
        let all = st.catalog.vehicles.len();
        drop(st);
        for e in unreadable {
            self.log(
                3,
                trf("The list of vehicle names cannot be read: {}", &[&e]),
            );
        }
        self.log(4, trf("Vehicles with a name: {} of {}", &[&named, &all]));
    }

    fn name_lists(dir: &Path) -> Vec<config::NameList> {
        config::name_lists(std::iter::once(dir.to_path_buf()).chain(config::database_dirs()))
    }

    /// A names list was copied next to a database that is already open, or
    /// changed: use it at once, the app does not have to be started again.
    fn watch_names(&self) {
        let dir = {
            let mut st = self.st.borrow_mut();
            let Some(dir) = st.data_dir.clone().filter(|_| st.db.is_some()) else {
                return;
            };
            let now = Self::name_lists(&dir);
            // the same twice in a row: the copy is finished
            let steady = st.names_seen == now;
            let new = steady && st.names_used != now;
            st.names_seen = now;
            if !new {
                return;
            }
            dir
        };
        self.apply_vehicle_names(&dir);
        self.refresh_vehicles();
        self.refresh_open_ecu();
    }

    fn rebuild_entries(&self) {
        let mut st = self.st.borrow_mut();
        let Some(db) = st.db.clone() else { return };
        let mut by_href: BTreeMap<String, EcuEntry> = BTreeMap::new();
        for t in &db.targets {
            let group = st
                .catalog
                .group_name(&t.addr)
                .map(str::to_string)
                .unwrap_or_else(|| t.group.clone());
            let e = by_href.entry(t.href.clone()).or_insert_with(|| EcuEntry {
                href: t.href.clone(),
                name: if t.name.is_empty() {
                    t.href.trim_end_matches(".json").to_string()
                } else {
                    t.name.clone()
                },
                group,
                addr: t.addr.clone(),
                protocol: t.protocol,
                idents: Vec::new(),
                projects: BTreeSet::new(),
            });
            e.projects
                .extend(project_codes(&t.projects).map(str::to_uppercase));
            if !t.diagversion.is_empty() && !e.idents.contains(t) {
                e.idents.push(t.clone());
            }
        }
        let mut entries: Vec<EcuEntry> = by_href.into_values().collect();
        entries.sort_by(|a, b| {
            a.group
                .to_lowercase()
                .cmp(&b.group.to_lowercase())
                .then(a.name.cmp(&b.name))
        });
        st.entries = entries;
    }

    // ---------- views ----------

    fn refresh_all(&self) {
        self.ui().set_db_loaded(self.st.borrow().db.is_some());
        self.refresh_vehicles();
        self.refresh_ecu_list();
        self.refresh_open_ecu();
    }

    fn refresh_vehicles(&self) {
        self.filter_vehicles("");
        let ui = self.ui();
        let st = self.st.borrow();
        ui.set_vehicle_name(ss(match st.vehicle {
            Some(i) => st.catalog.vehicles[i].label(),
            None => tr("All vehicles"),
        }));
    }

    /// The rows of the vehicle picker: the brands first, then the models of
    /// the chosen brand. A search looks through every vehicle, by name and code.
    fn filter_vehicles(&self, q: &str) {
        let q = q.trim();
        let st = self.st.borrow();
        let cat = &st.catalog;
        let brands = cat.brands();
        // without a names list there is nothing to group
        let grouped = brands.iter().any(|(b, _)| b.is_some());
        let brand_name = |b: Option<&str>| b.map_or_else(|| tr("Other"), str::to_string);

        let mut rows: Vec<VehicleRow> = Vec::new();
        if grouped && st.picker_brand.is_none() {
            rows.extend(
                brands
                    .iter()
                    .enumerate()
                    .map(|(i, (b, n))| VehicleRow {
                        name: ss(brand_name(*b)),
                        brand: true,
                        count: *n as i32,
                        index: i as i32,
                    })
                    .filter(|r| r.name.to_lowercase().contains(&q.to_lowercase())),
            );
        }
        if !grouped || st.picker_brand.is_some() || !q.is_empty() {
            rows.extend(
                cat.vehicles
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| match &st.picker_brand {
                        Some(b) if q.is_empty() => v.brand().map(str::to_lowercase) == *b,
                        _ => v.matches(q),
                    })
                    .map(|(i, v)| VehicleRow {
                        name: ss(match st.picker_brand {
                            Some(_) if q.is_empty() => v.model_label(),
                            _ => v.label(),
                        }),
                        brand: false,
                        count: 0,
                        index: i as i32,
                    }),
            );
        }
        let title = st.picker_brand.as_ref().map(|b| {
            let shown = brands
                .iter()
                .find(|(x, _)| x.map(str::to_lowercase) == *b)
                .and_then(|(x, _)| *x);
            brand_name(shown)
        });
        let ui = self.ui();
        ui.set_vehicle_brand(ss(title.unwrap_or_default()));
        ui.set_vehicles(ModelRc::new(VecModel::from(rows)));
    }

    /// Vehicle picker: show the models of a brand (its place in the list of
    /// brands), or the brands.
    fn pick_brand(&self, index: Option<usize>) {
        {
            let mut st = self.st.borrow_mut();
            let brand = index
                .and_then(|i| st.catalog.brands().get(i).copied())
                .map(|(b, _)| b.map(str::to_lowercase));
            st.picker_brand = brand;
        }
        self.filter_vehicles("");
    }

    /// While there is no database: load ecu.zip as soon as it is copied to
    /// the data folder.
    fn watch_database(&self) {
        if self.st.borrow().db.is_some() {
            return;
        }
        let found = config::database_dirs()
            .into_iter()
            .find_map(|d| config::zip_stamp(&d).map(|stamp| (d, stamp)));
        // the same size and time twice in a row: the copy is finished
        let steady = {
            let mut st = self.st.borrow_mut();
            let steady = found.is_some() && st.zip_seen == found;
            if !steady {
                st.zip_seen = found.clone();
                st.zip_tried = false;
            }
            steady && !std::mem::replace(&mut st.zip_tried, steady)
        };
        if let (true, Some((dir, _))) = (steady, found) {
            self.load_database(&dir);
        }
    }

    /// The entry belongs to the selected vehicle (or no vehicle is selected).
    fn for_vehicle(st: &State, e: &EcuEntry) -> bool {
        match st.vehicle {
            Some(v) => e
                .projects
                .contains(&st.catalog.vehicles[v].code.to_uppercase()),
            None => true,
        }
    }

    fn refresh_ecu_list(&self) {
        let ui = self.ui();
        let st = self.st.borrow();
        // categories (ECU groups) of the vehicle, for the filter
        let groups: BTreeSet<&str> = st
            .entries
            .iter()
            .filter(|e| Self::for_vehicle(&st, e))
            .map(|e| e.group.as_str())
            .collect();
        let mut gl: Vec<SharedString> = vec![ss(tr("All categories"))];
        gl.extend(groups.iter().map(ss));
        let gi = st
            .group_filter
            .as_deref()
            .and_then(|g| groups.iter().position(|x| *x == g))
            .map(|i| i as i32 + 1)
            .unwrap_or(0);
        ui.set_groups(ModelRc::new(VecModel::from(gl)));
        ui.set_group_index(gi);
        let in_vehicle: BTreeSet<&str> =
            st.vecus.iter().filter_map(|v| v.href.as_deref()).collect();
        let q = ui.get_ecu_filter().to_lowercase();
        let mut rows: Vec<EcuRow> = Vec::new();
        let mut last_group: Option<&str> = None;
        let mut header_at = 0usize;
        for (i, e) in st.entries.iter().enumerate() {
            if !Self::for_vehicle(&st, e) {
                continue;
            }
            if gi > 0 && st.group_filter.as_deref() != Some(e.group.as_str()) {
                continue;
            }
            let idents = match e.idents.first() {
                Some(f) => {
                    let mut s = format!(
                        "{} {} {}",
                        f.supplier.trim(),
                        f.soft.trim(),
                        f.version.trim()
                    );
                    if e.idents.len() > 1 {
                        s.push_str(&format!("  +{}", e.idents.len() - 1));
                    }
                    s
                }
                None => String::new(),
            };
            if !q.is_empty() {
                let hay = format!(
                    "{} {} {} {} {} {}",
                    e.name,
                    e.group,
                    e.addr,
                    idents,
                    e.href,
                    proto_name(e.protocol)
                )
                .to_lowercase();
                if !q.split_whitespace().all(|w| hay.contains(w)) {
                    continue;
                }
            }
            if last_group != Some(e.group.as_str()) {
                last_group = Some(e.group.as_str());
                header_at = rows.len();
                rows.push(EcuRow {
                    header: true,
                    group: ss(&e.group),
                    count: 0,
                    index: -1,
                    ..Default::default()
                });
            }
            rows[header_at].count += 1;
            rows.push(EcuRow {
                header: false,
                name: ss(&e.name),
                group: ss(&e.group),
                addr: ss(&e.addr),
                protocol: ss(proto_name(e.protocol)),
                idents: ss(idents),
                count: e.idents.len() as i32,
                index: i as i32,
                in_vehicle: in_vehicle.contains(e.href.as_str()),
            });
        }
        ui.set_ecus(ModelRc::new(VecModel::from(rows)));
        let vrows: Vec<VehicleEcu> = st
            .vecus
            .iter()
            .enumerate()
            .map(|(i, v)| VehicleEcu {
                name: ss(&v.name),
                group: ss(&v.group),
                addr: ss(&v.addr),
                detail: ss(&v.detail),
                status: v.status,
                index: i as i32,
                entry: v
                    .href
                    .as_deref()
                    .and_then(|h| st.entries.iter().position(|e| e.href == h))
                    .map(|x| x as i32)
                    .unwrap_or(-1),
            })
            .collect();
        ui.set_vehicle_ecus(ModelRc::new(VecModel::from(vrows)));
        ui.set_selected_ecu(st.open.as_ref().map(|o| o.entry as i32).unwrap_or(-1));
    }

    // ---------- opening an ECU ----------

    fn open_ecu(&self, index: usize) {
        let (db, href, name) = {
            let st = self.st.borrow();
            let Some(db) = st.db.clone() else { return };
            let Some(e) = st.entries.get(index) else {
                return;
            };
            (db, e.href.clone(), e.name.clone())
        };
        let file = match db.open_ecu_file(&href) {
            Ok(f) => f,
            Err(e) => {
                self.log(3, trf("Cannot open {}: {}", &[&href, &e]));
                return;
            }
        };
        let layout = db.open_layout(&href).unwrap_or_default();
        let live = self.live();
        let mut values = HashMap::new();
        let mut failed = HashSet::new();
        let from_backup = self
            .st
            .borrow()
            .backup_view
            .as_ref()
            .filter(|b| b.meta.ecu_file == href)
            .map(|b| (b.values.clone(), b.failed.clone()));
        // backup browser: the values saved in the backup, nothing else
        if let Some((v, f)) = from_backup {
            values = v;
            failed = f;
        } else if !live {
            // demo: plausible values for every read; live: filled by the ECU
            let st = self.st.borrow();
            for r in file
                .requests
                .iter()
                .filter(|r| r.sendbyte_dataitems.is_empty())
            {
                let reply = st.demo_ecu.reply(&href, &file, r);
                if let Ok(v) = file.decode_reply(r, &reply) {
                    values.insert(r.name.clone(), v);
                }
            }
        }
        self.st.borrow_mut().open = None;
        self.journal.borrow_mut().begin(
            &name,
            &trf(
                "Opened {}: {} screens, {} requests, {} data",
                &[
                    &name,
                    &layout.screens.len(),
                    &file.requests.len(),
                    &file.data.len(),
                ],
            ),
        );
        self.log_changed();
        {
            let mut st = self.st.borrow_mut();
            st.open = Some(OpenEcu {
                entry: index,
                file,
                layout,
                values,
                screen: None,
                items: Vec::new(),
                inputs: HashMap::new(),
                request_view: Vec::new(),
                data_view: Vec::new(),
                failed,
            });
        }
        let ui = self.ui();
        ui.set_selected_request(-1);
        ui.set_selected_data(-1);
        ui.set_request_filter(ss(""));
        ui.set_data_filter(ss(""));
        ui.set_focus_info(ss(""));
        // open the first screen, like DDT4All
        let first = self.st.borrow().open.as_ref().and_then(|o| {
            o.layout
                .categories
                .first()
                .and_then(|(_, s)| s.first().cloned())
        });
        self.refresh_open_ecu();
        self.reset_faults();
        self.find_names();
        self.refresh_ecu_list();
        if live {
            self.select_live_ecu();
        }
        if let Some(first) = first {
            let idx = self
                .st
                .borrow()
                .open
                .as_ref()
                .and_then(|o| o.layout.screens.iter().position(|s| s.name == first));
            if let Some(i) = idx {
                self.open_screen(i);
            }
        }
    }

    fn refresh_open_ecu(&self) {
        let ui = self.ui();
        let st = self.st.borrow();
        let Some(o) = &st.open else {
            ui.set_ecu_open(false);
            return;
        };
        let e = &st.entries[o.entry];
        ui.set_ecu_open(true);
        ui.set_ecu_title(ss(&e.name));
        let f = &o.file;
        let obd = f.obd.clone().unwrap_or_default();
        let mut sub = format!("{}  ·  {} @{}", e.group, proto_name(e.protocol), e.addr);
        if let (Some(s), Some(r)) = (&obd.send_id, &obd.recv_id) {
            sub.push_str(&format!("  ·  {s} → {r}"));
        }
        sub.push_str(&format!("  ·  {}", e.href));
        ui.set_ecu_subtitle(ss(sub));

        // navigation: categories and their screens, in file order
        let mut nav = Vec::new();
        let mut listed = vec![false; o.layout.screens.len()];
        for (cat, screens) in &o.layout.categories {
            nav.push(NavRow {
                header: true,
                text: ss(cat.to_uppercase()),
                screen: -1,
            });
            for s in screens {
                if let Some(i) = o.layout.screens.iter().position(|x| &x.name == s) {
                    listed[i] = true;
                    nav.push(NavRow {
                        header: false,
                        text: ss(s),
                        screen: i as i32,
                    });
                }
            }
        }
        if listed.iter().any(|l| !l) {
            nav.push(NavRow {
                header: true,
                text: ss(tr("OTHER SCREENS")),
                screen: -1,
            });
            for (i, s) in o.layout.screens.iter().enumerate() {
                if !listed[i] {
                    nav.push(NavRow {
                        header: false,
                        text: ss(&s.name),
                        screen: i as i32,
                    });
                }
            }
        }
        if o.layout.screens.is_empty() {
            nav.push(NavRow {
                header: true,
                text: ss(tr("This ECU has no screens")),
                screen: -1,
            });
        }
        ui.set_nav(ModelRc::new(VecModel::from(nav)));
        ui.set_ecu_info(ModelRc::new(VecModel::from(self.ecu_info_rows(&st, o))));
        drop(st);
        self.refresh_requests();
        self.refresh_data();
        self.render_screen();
    }

    fn ecu_info_rows(&self, st: &State, o: &OpenEcu) -> Vec<KeyValue> {
        let e = &st.entries[o.entry];
        let f = &o.file;
        let obd = f.obd.clone().unwrap_or_default();
        let kv = |k: String, v: String| KeyValue {
            key: ss(k),
            value: ss(v),
        };
        let mut rows = vec![
            kv(tr("Name"), e.name.clone()),
            kv(tr("File"), e.href.clone()),
            kv(
                tr("Group"),
                format!(
                    "{}{}",
                    e.group,
                    st.catalog
                        .group_long_name(&e.addr)
                        .map(|l| format!(" – {l}"))
                        .unwrap_or_default()
                ),
            ),
            kv(tr("Address"), e.addr.clone()),
            kv(
                tr("Protocol"),
                if obd.protocol.is_empty() {
                    proto_name(e.protocol).to_string()
                } else {
                    obd.protocol.clone()
                },
            ),
        ];
        if let Some(v) = &obd.send_id {
            rows.push(kv(tr("Send ID"), v.clone()));
        }
        if let Some(v) = &obd.recv_id {
            rows.push(kv(tr("Receive ID"), v.clone()));
        }
        if let Some(v) = obd.baudrate {
            rows.push(kv(tr("Baud rate"), v.to_string()));
        }
        if let Some(v) = &obd.funcaddr {
            rows.push(kv(
                tr("Function address"),
                format!("{v} {}", obd.funcname.clone().unwrap_or_default()),
            ));
        }
        if let (Some(a), Some(b)) = (&obd.kw1, &obd.kw2) {
            rows.push(kv("KW1 / KW2".into(), format!("{a} / {b}")));
        }
        if let Some(fi) = obd.fastinit {
            rows.push(kv(tr("Fast init"), if fi { tr("yes") } else { tr("no") }));
        }
        rows.push(kv(
            tr("Byte order"),
            if f.endianness.is_empty() {
                "Big".into()
            } else {
                f.endianness.clone()
            },
        ));
        rows.push(kv(
            tr("Contents"),
            trf(
                "{} screens, {} requests, {} data, {} devices",
                &[
                    &o.layout.screens.len(),
                    &f.requests.len(),
                    &f.data.len(),
                    &f.devices.len(),
                ],
            ),
        ));
        let vehicles: Vec<String> = e
            .idents
            .first()
            .map(|i| i.projects.clone())
            .or_else(|| {
                st.db.as_ref().and_then(|db| {
                    db.targets
                        .iter()
                        .find(|t| t.href == e.href)
                        .map(|t| t.projects.clone())
                })
            })
            .unwrap_or_default()
            .iter()
            .filter(|code| ddt_core::vehicles::is_project_code(code))
            .map(|code| {
                st.catalog
                    .vehicles
                    .iter()
                    .find(|v| v.code.eq_ignore_ascii_case(code))
                    .map(|v| v.label())
                    .unwrap_or_else(|| code.clone())
            })
            .collect();
        rows.push(kv(tr("Vehicles"), vehicles.join(", ")));
        rows.push(kv(tr("Identifications"), String::new()));
        for i in &e.idents {
            rows.push(kv(
                format!("  {} / {}", i.supplier.trim(), i.soft.trim()),
                trf("diag version {}, version {}", &[&i.diagversion, &i.version]),
            ));
        }
        if e.idents.is_empty() {
            rows.push(kv("  —".into(), tr("no identification in the database")));
        }
        rows
    }

    // ---------- screens ----------

    fn open_screen(&self, index: usize) {
        {
            let mut st = self.st.borrow_mut();
            let Some(o) = st.open.as_mut() else { return };
            if index >= o.layout.screens.len() {
                return;
            }
            o.screen = Some(index);
            o.inputs.clear();
        }
        let live = self.live();
        let (title, presend, reads): (String, Vec<String>, Vec<String>) = {
            let st = self.st.borrow();
            let o = st.open.as_ref().unwrap();
            let sc = &o.layout.screens[index];
            let mut reads: Vec<String> = Vec::new();
            for d in &sc.displays {
                let manual = o
                    .file
                    .request(&d.request)
                    .map(|r| r.manualsend)
                    .unwrap_or(true);
                if !manual && !reads.contains(&d.request) {
                    reads.push(d.request.clone());
                }
            }
            (
                sc.name.clone(),
                sc.presend.iter().map(|p| p.request_name.clone()).collect(),
                reads,
            )
        };
        self.begin(trf("Screen “{}”", &[&title]));
        // a backup is only shown: nothing is sent
        if !self.backup_view_open() {
            for r in presend {
                self.simulate_request(&r);
            }
        }
        if live {
            for r in reads {
                self.simulate_request(&r);
            }
        }
        self.render_screen();
        self.ui().set_focus_info(ss(""));
    }

    fn display_value(o: &OpenEcu, field: &Field) -> String {
        let Some(vals) = o.values.get(&field.request) else {
            return "—".into();
        };
        let v = vals.get(&field.text).cloned().flatten().or_else(|| {
            vals.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&field.text))
                .and_then(|(_, v)| v.clone())
        });
        v.unwrap_or_else(|| "—".into())
    }

    fn render_screen(&self) {
        let ui = self.ui();
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let db = st.db.clone();
        let Some(o) = st.open.as_mut() else { return };
        let Some(si) = o.screen else {
            ui.set_current_screen(-1);
            ui.set_screen_title(ss(""));
            ui.set_screen_items(ModelRc::new(VecModel::from(Vec::<ScreenItem>::new())));
            ui.set_screen_w(0.0);
            ui.set_screen_h(0.0);
            return;
        };
        let (items, refs, w, h, bg) = Self::screen_items(o, db.as_ref(), si, &o.inputs, &st.names);
        ui.set_screen_w(w);
        ui.set_screen_h(h);
        ui.set_screen_bg(bg);
        ui.set_screen_title(ss(&o.layout.screens[si].name));
        ui.set_current_screen(si as i32);
        ui.set_screen_items(ModelRc::new(VecModel::from(items)));
        o.items = refs;
    }

    /// Canvas items of a screen with the values read so far.
    fn screen_items(
        o: &OpenEcu,
        db: Option<&Rc<EcuDatabase>>,
        si: usize,
        inputs: &HashMap<String, String>,
        names: &names::NamesState,
    ) -> (Vec<ScreenItem>, Vec<ItemRef>, f32, f32, Color) {
        let screen: &Screen = &o.layout.screens[si];
        let mut items: Vec<ScreenItem> = Vec::new();
        let mut refs: Vec<ItemRef> = Vec::new();
        let black = Color::from_rgb_u8(0, 0, 0);
        let font_px = |f: &ddt_core::layout::Font| f.pixel_size(UISCALE) as f32;

        // value shown per data name (displays feed inputs of the same data, as in DDT4All)
        let mut shown: HashMap<String, String> = HashMap::new();
        // orange: the ECU did not answer, or the answer has no value for it
        let mut missing: HashSet<String> = HashSet::new();
        for d in &screen.displays {
            let v = Self::display_value(o, d);
            if o.failed.contains(&d.request) || (o.values.contains_key(&d.request) && v == "—") {
                missing.insert(d.text.clone());
            }
            shown.insert(d.text.clone(), v);
        }

        // big labels first so that frames sit behind fields
        let mut labels: Vec<&ddt_core::layout::Label> = screen.labels.iter().collect();
        labels.sort_by(|a, b| {
            (b.bbox.width * b.bbox.height).total_cmp(&(a.bbox.width * a.bbox.height))
        });
        for l in labels {
            let (bg, has_bg) = color_of(&l.color, Color::from_argb_u8(0, 0, 0, 0));
            let (fg, _) = color_of(&l.fontcolor, black);
            let mut item = ScreenItem {
                kind: 0,
                x: (l.bbox.left / UISCALE) as f32,
                y: (l.bbox.top / UISCALE) as f32,
                w: (l.bbox.width / UISCALE) as f32,
                h: (l.bbox.height / UISCALE) as f32,
                text: ss(&l.text),
                bg,
                fg,
                has_bg,
                font_px: font_px(&l.font),
                bold: l.font.bold,
                italic: l.font.italic,
                align: l.alignment.trim().parse().unwrap_or(0),
                index: refs.len() as i32,
                ..Default::default()
            };
            if let Some(pic) = l.picture() {
                if let Some(img) = db
                    .and_then(|db| db.read_graphic(&pic))
                    .and_then(|b| decode_gif(&b))
                {
                    item.kind = 4;
                    item.picture = img;
                } else {
                    item.text = ss("");
                }
            }
            items.push(item);
            refs.push(ItemRef::Label);
        }
        for d in &screen.displays {
            let (bg, has_bg) = color_of(&d.color, Color::from_rgb_u8(255, 255, 255));
            let (fg, _) = color_of(&d.fontcolor, black);
            items.push(ScreenItem {
                kind: 1,
                x: (d.rect.left / UISCALE) as f32,
                y: (d.rect.top / UISCALE) as f32,
                w: (d.rect.width / UISCALE) as f32,
                h: (d.rect.height / UISCALE) as f32,
                text: ss(&d.text),
                value: ss(shown.get(&d.text).cloned().unwrap_or_default()),
                caption_w: (d.width / UISCALE) as f32,
                bg,
                fg,
                has_bg,
                font_px: font_px(&d.font),
                bold: d.font.bold,
                index: refs.len() as i32,
                missing: missing.contains(&d.text),
                info: names.value(&d.text).is_some(),
                ..Default::default()
            });
            refs.push(ItemRef::Display {
                request: d.request.clone(),
                data: d.text.clone(),
            });
        }
        for inp in &screen.inputs {
            let (bg, has_bg) = color_of(&inp.color, Color::from_rgb_u8(255, 255, 255));
            let (fg, _) = color_of(&inp.fontcolor, black);
            let mut options: Vec<SharedString> = Vec::new();
            if let Some(data) = o.file.data.get(&inp.text) {
                let mut labels: Vec<&str> = data.lists.iter().map(|(_, v)| v.as_str()).collect();
                labels.sort_unstable();
                labels.dedup();
                options = labels.into_iter().map(ss).collect();
            }
            let read = shown.get(&inp.text).cloned().filter(|v| v != "—");
            let typed = inputs.get(&inp.text).cloned();
            // red: the value that will be written differs from the one read
            let changed = typed.as_ref().is_some_and(|t| Some(t) != read.as_ref());
            let value = typed.or(read).unwrap_or_default();
            items.push(ScreenItem {
                kind: 2,
                x: (inp.rect.left / UISCALE) as f32,
                y: (inp.rect.top / UISCALE) as f32,
                w: (inp.rect.width / UISCALE) as f32,
                h: (inp.rect.height / UISCALE) as f32,
                text: ss(&inp.text),
                value: ss(value),
                caption_w: (inp.width / UISCALE) as f32,
                bg,
                fg,
                has_bg,
                font_px: font_px(&inp.font),
                options: ModelRc::new(VecModel::from(options)),
                index: refs.len() as i32,
                changed,
                missing: !changed && missing.contains(&inp.text),
                info: names.value(&inp.text).is_some(),
                ..Default::default()
            });
            refs.push(ItemRef::Input {
                data: inp.text.clone(),
            });
        }
        for (bi, b) in screen.buttons.iter().enumerate() {
            items.push(ScreenItem {
                kind: 3,
                x: (b.rect.left / UISCALE) as f32,
                y: (b.rect.top / UISCALE) as f32,
                w: (b.rect.width / UISCALE) as f32,
                h: (b.rect.height / UISCALE) as f32,
                text: ss(&b.text),
                font_px: font_px(&b.font),
                bold: b.font.bold,
                index: refs.len() as i32,
                ..Default::default()
            });
            refs.push(ItemRef::Button(bi));
        }
        let (bg, _) = color_of(&screen.color, Color::from_rgb_u8(255, 255, 255));
        // some layouts are smaller than their content: grow to fit
        let maxw = items
            .iter()
            .map(|i| i.x + i.w)
            .fold((screen.width / UISCALE) as f32, f32::max);
        let maxh = items
            .iter()
            .map(|i| i.y + i.h)
            .fold((screen.height / UISCALE) as f32, f32::max);
        (items, refs, maxw + 8.0, maxh + 8.0, bg)
    }

    fn input_changed(&self, index: usize, value: String) {
        let changed = {
            let mut st = self.st.borrow_mut();
            let Some(o) = st.open.as_mut() else { return };
            let Some(ItemRef::Input { data, .. }) = o.items.get(index) else {
                return;
            };
            let data = data.clone();
            // what the ECU gave for this parameter on this screen
            let read = o.screen.and_then(|si| {
                o.layout.screens[si]
                    .displays
                    .iter()
                    .find(|d| d.text == data)
                    .map(|d| Self::display_value(o, d))
                    .filter(|v| v != "—")
            });
            o.inputs.insert(data, value.clone());
            read.as_deref() != Some(value.as_str())
        };
        // mark the field red without rebuilding the screen (keeps the cursor)
        let model = self.ui().get_screen_items();
        if let Some(mut row) = model.row_data(index) {
            if row.changed != changed || row.value != value.as_str() {
                row.changed = changed;
                row.value = ss(&value);
                model.set_row_data(index, row);
            }
        }
    }

    fn item_focused(&self, index: usize) {
        let st = self.st.borrow();
        let Some(o) = st.open.as_ref() else { return };
        let Some(ItemRef::Display { request, data }) = o.items.get(index) else {
            return;
        };
        let mut info = format!("{request}  ·  {data}");
        if let (Some(req), Some(d)) = (o.file.request(request), o.file.data.get(data)) {
            if let Some(di) = req.dataitems.get(data) {
                let endian = if di.endian.is_empty() {
                    o.file.endianness.clone()
                } else {
                    di.endian.clone()
                };
                info.push_str(&format!(
                    "\n{} {}   ManualRequest={}   NumBits={}   FirstByte={}   BitOffset={}   Endian={}",
                    tr("Request"),
                    spaced_hex(&req.sentbytes),
                    req.manualsend,
                    d.bitscount,
                    di.firstbyte,
                    di.bitoffset,
                    if endian.is_empty() { "Big".into() } else { endian }
                ));
            }
            if !d.comment.is_empty() {
                info.push_str(&format!("\n{}", d.comment.trim()));
            }
        }
        drop(st);
        self.ui().set_focus_info(ss(info));
    }

    fn button_clicked(&self, index: usize, confirmed: bool) {
        let (steps, messages, name) = {
            let st = self.st.borrow();
            let Some(o) = st.open.as_ref() else { return };
            let Some(ItemRef::Button(bi)) = o.items.get(index) else {
                return;
            };
            let Some(si) = o.screen else { return };
            let b = &o.layout.screens[si].buttons[*bi];
            (
                b.send
                    .iter()
                    .map(|s| (s.request_name.clone(), s.delay.clone()))
                    .collect::<Vec<_>>(),
                b.messages
                    .iter()
                    .filter(|m| !m.trim().is_empty())
                    .cloned()
                    .collect::<Vec<_>>(),
                b.text.clone(),
            )
        };
        let names: Vec<String> = steps.iter().map(|(r, _)| r.clone()).collect();
        self.with_present(&names, move |a, now| {
            a.press_button(
                &name,
                steps,
                messages,
                now,
                Waiting::Button(index),
                confirmed,
            )
        });
    }

    /// Send the requests of a button; `now` has the module's present values.
    fn press_button(
        &self,
        name: &str,
        steps: Vec<(String, String)>,
        messages: Vec<String>,
        now: Present,
        waiting: Waiting,
        confirmed: bool,
    ) {
        // all of them are built before the first one is sent, so the
        // sequence is sent whole or not at all
        let names = steps.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>();
        let Some(ready) = self.prepare(&names, now, |r| self.screen_inputs(r)) else {
            return;
        };
        if !confirmed && self.must_ask(waiting, &ready) {
            return;
        }
        self.begin(trf("Button “{}”: {} request(s)", &[&name, &steps.len()]));
        for m in messages {
            self.log(0, format!("  ℹ {m}"));
        }
        for (r, (_, delay)) in ready.iter().zip(steps) {
            for (k, v) in &r.typed {
                self.log(journal::INFO, format!("{}: {k} = {v}", r.name));
            }
            if delay.trim() != "0" && !delay.trim().is_empty() {
                self.log(0, trf("  wait {} ms", &[&delay]));
                if let Ok(ms) = delay.trim().parse::<u64>() {
                    if self.live() {
                        self.conn.send(Cmd::Sleep(ms));
                    }
                }
            }
            self.run_request(r, false, confirmed);
        }
        self.read_back(&ready);
        self.render_screen();
    }

    /// Read what the writes among `requests` would replace, then go on. The
    /// values shown on the screen can be old, and never have all of it.
    fn with_present(&self, requests: &[String], next: impl FnOnce(&App, Present) + Send + 'static) {
        let (reads, place) = {
            let st = self.st.borrow();
            let Some(o) = st.open.as_ref() else { return };
            let mut reads: Vec<Vec<u8>> = Vec::new();
            for r in requests.iter().filter_map(|r| o.file.request(r)) {
                if r.sendbyte_dataitems.is_empty()
                    || st.backup_view.is_some()
                    || st.policy.check(&r.sentbytes) != SafetyVerdict::Allowed
                {
                    continue;
                }
                let q = ddt_transport::parse_hex(&r.sentbytes)
                    .and_then(|b| stored::read_for(&b))
                    .map(|(q, _)| q);
                if let Some(q) = q.filter(|q| !reads.contains(q)) {
                    reads.push(q);
                }
            }
            (reads, (o.entry, o.screen))
        };
        if reads.is_empty() {
            return next(self, Present::new());
        }
        if !self.live() {
            let now = reads
                .into_iter()
                .filter_map(|q| Some((q.clone(), self.demo_exchange(&q).ok()?)))
                .collect();
            return next(self, now);
        }
        let started = self.job(
            move |s, _| {
                let s = s.ok_or_else(|| tr("Not connected"))?;
                let mut now = Present::new();
                let mut opened = false;
                for q in reads {
                    if let Ok(r) = read_present(s, &q, &mut opened) {
                        now.insert(q, r);
                    }
                }
                Ok(now)
            },
            move |a, now| {
                // another ECU or screen was opened meanwhile
                let same = a.st.borrow().open.as_ref().map(|o| (o.entry, o.screen)) == Some(place);
                match now {
                    Ok(now) if same => next(a, now),
                    Ok(_) => a.log(journal::INFO, tr("Cancelled, nothing was sent.")),
                    Err(e) => a.log(journal::ERROR, e),
                }
            },
        );
        if !started {
            self.log(journal::ERROR, tr("Another task is still running."));
        }
    }

    /// Read the written values again and compare them bit for bit.
    fn read_back(&self, sent: &[Ready]) {
        // the last write of a value counts
        let mut want: Vec<(String, Vec<u8>, Vec<u8>)> = Vec::new();
        {
            let st = self.st.borrow();
            let Some(o) = st.open.as_ref() else { return };
            for r in sent {
                let Some(stream) = self.stream_to_send(r) else {
                    continue;
                };
                if !o.file.request(&r.name).is_some_and(keeps) {
                    continue;
                }
                let Some(b) = ddt_transport::parse_hex(stream) else {
                    continue;
                };
                let Some((q, _)) = stored::read_for(&b) else {
                    continue;
                };
                want.retain(|(_, w, _)| w != &q);
                want.push((r.name.clone(), q, b));
            }
        }
        if want.is_empty() {
            return;
        }
        if !self.live() {
            for (name, q, b) in want {
                let now = self.demo_exchange(&q);
                self.compare_written(&name, &q, &b, now);
            }
            return;
        }
        let started = self.job(
            move |s, _| {
                let s = s.ok_or_else(|| tr("Not connected"))?;
                let mut opened = false;
                let read: Vec<_> = want
                    .into_iter()
                    .map(|(name, q, b)| {
                        let now = read_present(s, &q, &mut opened);
                        (name, q, b, now)
                    })
                    .collect();
                if opened {
                    // as the buttons of the screens do at their end
                    let _ = s.request(&[0x10, 0x01]);
                }
                Ok(read)
            },
            move |a, r| match r {
                Ok(l) => {
                    for (name, q, b, now) in l {
                        a.compare_written(&name, &q, &b, now);
                    }
                    a.render_screen();
                }
                Err(e) => a.log(journal::ERROR, e),
            },
        );
        if !started {
            self.log(journal::ERROR, tr("Another task is still running."));
        }
    }

    fn compare_written(&self, name: &str, q: &[u8], sent: &[u8], now: Result<Vec<u8>, String>) {
        let now = now
            .ok()
            .filter(|n| n.first() == Some(&(q[0] + 0x40)) && n.get(1..q.len()) == Some(&q[1..]));
        let Some(now) = now else {
            self.log(
                journal::ERROR,
                trf(
                    "  {}: could not be read back, so it is not known what the module holds now",
                    &[&name],
                ),
            );
            return;
        };
        if now.get(q.len()..sent.len()) == Some(&sent[q.len()..]) {
            self.log(
                journal::OK,
                trf(
                    "  ✓ {}: read back, the module holds exactly what was sent",
                    &[&name],
                ),
            );
        } else {
            let hex = ddt_transport::hex_spaced;
            self.log(
                journal::ERROR,
                trf(
                    "  ✗ {}: the module holds something else than was sent. Sent: {}  Now: {}",
                    &[&name, &hex(&sent[q.len()..]), &hex(&now[q.len()..])],
                ),
            );
        }
        // the screen shows what the module has now
        let hex = ddt_transport::hex_spaced(&now);
        let mut st = self.st.borrow_mut();
        let Some(o) = st.open.as_mut() else { return };
        let mut fresh = Vec::new();
        for r in &o.file.requests {
            if ddt_transport::parse_hex(&r.sentbytes).as_deref() == Some(q) {
                if let Ok(v) = o.file.decode_reply(r, &hex) {
                    fresh.push((r.name.clone(), v));
                }
            }
        }
        for (r, v) in fresh {
            o.mark(&r, true);
            o.values.insert(r, v);
        }
    }

    /// The bytes of each request. `inputs` gives the values typed for a
    /// request and those read earlier. None, with the reason in the log, when
    /// a write would replace a value nobody knows.
    fn prepare(
        &self,
        requests: &[String],
        mut now: Present,
        inputs: impl Fn(&str) -> (Vec<Input>, Vec<Input>),
    ) -> Option<Vec<Ready>> {
        let mut out = Vec::new();
        for name in requests {
            let (typed, known) = inputs(name);
            let made = {
                let st = self.st.borrow();
                let o = st.open.as_ref()?;
                match o.file.request(name) {
                    None => Ok(None),
                    Some(r) if keeps(r) => {
                        if st.policy.check(&r.sentbytes) != SafetyVerdict::Allowed
                            || st.backup_view.is_some()
                        {
                            // refused further on, with its own message
                            Ok(Some(spaced_hex(&r.sentbytes)))
                        } else {
                            let read = ddt_transport::parse_hex(&r.sentbytes)
                                .and_then(|b| stored::read_for(&b));
                            let answer = read.as_ref().and_then(|(q, _)| now.get(q));
                            let answer = answer.map(Vec::as_slice);
                            stored::build(&o.file, r, &typed, &known, answer).map(|b| {
                                // the next write of the button starts from here
                                if let Some((q, head)) = read {
                                    let a = now.entry(q.clone()).or_insert_with(|| {
                                        let mut a = q;
                                        a[0] += 0x40;
                                        a
                                    });
                                    if a.len() < b.len() {
                                        a.resize(b.len(), 0);
                                    }
                                    a[head..b.len()].copy_from_slice(&b[head..]);
                                }
                                Some(ddt_transport::hex_spaced(&b))
                            })
                        }
                    }
                    Some(r) => {
                        let all: Vec<(&str, &str)> = typed
                            .iter()
                            .chain(&known)
                            .map(|(k, v)| (k.as_str(), v.as_str()))
                            .collect();
                        o.file
                            .build_request_stream(r, &all)
                            .map(|s| Some(s.join(" ")))
                            .map_err(Into::into)
                    }
                }
            };
            match made {
                Ok(stream) => out.push(Ready {
                    name: name.clone(),
                    typed,
                    stream,
                }),
                Err(stored::WriteError::Unknown(l)) => {
                    self.log(
                        journal::ERROR,
                        trf(
                            "Nothing was sent: {} would also overwrite {}, and the module does not tell its present value. You can fill it in on the Requests tab and send it from there.",
                            &[&name, &l.join(", ")],
                        ),
                    );
                    return None;
                }
                Err(stored::WriteError::Unnamed) => {
                    self.log(
                        journal::ERROR,
                        trf(
                            "Nothing was sent: {} would also overwrite bits that have no name in the database, and it is not certain what the module holds there.",
                            &[&name],
                        ),
                    );
                    return None;
                }
                Err(stored::WriteError::Layout) => {
                    self.log(
                        journal::ERROR,
                        trf(
                            "Nothing was sent: the database describes {} differently for reading and for writing, so it is not certain what would be overwritten.",
                            &[&name],
                        ),
                    );
                    return None;
                }
                Err(stored::WriteError::Codec(e)) => {
                    self.log(
                        journal::ERROR,
                        trf("  ✗ {}: cannot build request: {}", &[&name, &e]),
                    );
                    self.log(journal::ERROR, tr("Nothing was sent."));
                    return None;
                }
            }
        }
        Some(out)
    }

    /// Values of the current screen that belong to a request: as typed, and
    /// as read from the ECU.
    fn screen_inputs(&self, request: &str) -> (Vec<Input>, Vec<Input>) {
        let st = self.st.borrow();
        st.open
            .as_ref()
            .map(|o| Self::inputs_on_screen(o, request))
            .unwrap_or_default()
    }

    fn inputs_on_screen(o: &OpenEcu, request: &str) -> (Vec<Input>, Vec<Input>) {
        let (mut typed, mut read): (Vec<Input>, Vec<Input>) = Default::default();
        let (Some(si), Some(req)) = (o.screen, o.file.request(request)) else {
            return (typed, read);
        };
        let screen = &o.layout.screens[si];
        for i in screen.inputs.iter().filter(|i| i.request == request) {
            let k = &i.text;
            if !req.sendbyte_dataitems.contains_key(k)
                || typed.iter().chain(&read).any(|(n, _)| n == k)
            {
                continue;
            }
            if let Some(v) = o.inputs.get(k) {
                typed.push((k.clone(), v.clone()));
                continue;
            }
            let shown = screen
                .displays
                .iter()
                .filter(|d| &d.text == k && !o.failed.contains(&d.request))
                .map(|d| Self::display_value(o, d))
                .find(|v| v != "—");
            read.extend(shown.map(|v| (k.clone(), v)));
        }
        (typed, read)
    }

    /// Bytes of a request that would be sent now; None when it is blocked.
    fn stream_to_send<'a>(&self, r: &'a Ready) -> Option<&'a str> {
        let st = self.st.borrow();
        if st.backup_view.is_some() {
            return None;
        }
        let stream = r.stream.as_deref()?;
        (st.policy.check(stream) == SafetyVerdict::Allowed).then_some(stream)
    }

    /// Before anything is sent: offer a backup if a write goes to a module
    /// that has none, then ask about requests that can damage it. True when a
    /// dialog opened; the send goes on from there.
    fn must_ask(&self, action: Waiting, requests: &[Ready]) -> bool {
        let streams: Vec<(&str, &str)> = requests
            .iter()
            .filter_map(|r| Some((r.name.as_str(), self.stream_to_send(r)?)))
            .collect();
        let ui = self.ui();
        let writes = streams.iter().any(|(_, s)| !SafetyPolicy::is_read_hex(s));
        if writes && self.backup_missing() {
            self.st.borrow_mut().waiting = Some(action);
            ui.set_show_backup_first(true);
            return true;
        }
        let risky: Vec<String> = streams
            .iter()
            .filter_map(|(name, stream)| {
                let why = match SafetyPolicy::danger_hex(stream)? {
                    Danger::VendorReset => tr("manufacturer reset, can clear the configuration"),
                    Danger::ShortRead => {
                        tr("incomplete read, resets some modules to factory state")
                    }
                    Danger::Programming => {
                        tr("programming mode, the module stops working normally")
                    }
                    Danger::MemoryWrite => tr("writes the memory or the software of the module"),
                    Danger::Erase => tr("erases the memory of the module"),
                };
                Some(format!("{name}  [{stream}]\n{why}"))
            })
            .collect();
        if risky.is_empty() {
            return false;
        }
        self.st.borrow_mut().waiting = Some(action);
        ui.set_risky_requests(ss(risky.join("\n\n")));
        ui.set_risky_accepted(false);
        ui.set_show_risky(true);
        true
    }

    /// The open ECU has no backup yet and the user was not asked about it.
    fn backup_missing(&self) -> bool {
        let mut st = self.st.borrow_mut();
        let Some(o) = st.open.as_ref().filter(|_| st.connected) else {
            return false;
        };
        let href = st.entries[o.entry].href.clone();
        if st.backup_settled.contains(&href) {
            return false;
        }
        let source = if st.demo { "demo" } else { "vehicle" };
        let vehicle = st
            .vehicle
            .and_then(|i| st.catalog.vehicles.get(i))
            .map(|v| v.name.clone())
            .unwrap_or_default();
        let list = backup::list_all();
        if backup::covers(&list, &href, source, &vehicle) {
            st.backup_settled.insert(href);
            return false;
        }
        true
    }

    /// The open ECU needs no more "backup first" question.
    fn settle_backup(&self) {
        let mut st = self.st.borrow_mut();
        let href = st.open.as_ref().map(|o| st.entries[o.entry].href.clone());
        st.backup_settled.extend(href);
    }

    /// Go on with the send that waited for a dialog.
    fn resume(&self, confirmed: bool) {
        let action = self.st.borrow_mut().waiting.take();
        match action {
            Some(Waiting::Button(i)) => self.button_clicked(i, confirmed),
            Some(Waiting::Request(i)) => self.send_request(i, confirmed),
            None => {}
        }
    }

    /// Forget the send that waits, and close its dialogs.
    fn drop_waiting(&self) {
        let ui = self.ui();
        ui.set_show_risky(false);
        ui.set_show_backup_first(false);
        ui.set_backup_then_send(false);
        if self.st.borrow_mut().waiting.take().is_some() {
            self.log(journal::INFO, tr("Cancelled, nothing was sent."));
        }
    }

    /// The answer of the dialog about risky requests.
    fn risky_answer(&self, send: bool) {
        if send {
            self.ui().set_show_risky(false);
            self.resume(true);
        } else {
            self.drop_waiting();
        }
    }

    /// The "backup first" dialog: 0 cancel, 1 make the backup, 2 go on
    /// without one.
    fn backup_first_answer(&self, answer: i32) {
        self.ui().set_show_backup_first(false);
        match answer {
            1 => self.start_backup(),
            2 => {
                self.settle_backup();
                self.resume(false);
            }
            _ => self.drop_waiting(),
        }
    }

    /// "Continue" in the backup dialog: the send that waited for the backup.
    fn send_after_backup(&self) {
        let ui = self.ui();
        ui.set_backup_then_send(false);
        ui.set_show_backup(false);
        self.resume(false);
    }

    /// "Send" on the Requests tab.
    fn send_request(&self, index: usize, confirmed: bool) {
        let name = self
            .st
            .borrow()
            .open
            .as_ref()
            .and_then(|o| o.file.requests.get(index).map(|r| r.name.clone()));
        let Some(n) = name else { return };
        self.with_present(std::slice::from_ref(&n.clone()), move |a, now| {
            let (typed, known, changes) = a.request_inputs(index);
            let inputs = |_: &str| (typed.clone(), known.clone());
            let Some(ready) = a.prepare(std::slice::from_ref(&n), now, inputs) else {
                return;
            };
            if !confirmed && a.must_ask(Waiting::Request(index), &ready) {
                return;
            }
            a.begin(trf("Manual request {}", &[&n]));
            for c in changes {
                a.log(journal::INFO, format!("  ✎ {c}"));
            }
            for r in &ready {
                a.run_request(r, true, confirmed);
            }
            a.read_back(&ready);
            a.refresh_request_detail();
            a.render_screen();
        });
    }

    /// Send a request the application chose itself, without values, such as
    /// the reads of a screen.
    fn simulate_request(&self, name: &str) {
        let stream = {
            let st = self.st.borrow();
            let r = st.open.as_ref().and_then(|o| o.file.request(name));
            r.map(|r| (r.formatted_sentbytes().join(" "), keeps(r)))
        };
        if stream.as_ref().is_some_and(|(s, keeps)| {
            *keeps && self.st.borrow().policy.check(s) == SafetyVerdict::Allowed
        }) {
            // it would write the defaults of the database
            self.log(
                journal::BLOCKED,
                trf(
                    "  ⛔ {} not sent: a screen does not write values by itself",
                    &[&name],
                ),
            );
            return;
        }
        let r = Ready {
            name: name.to_string(),
            typed: Vec::new(),
            stream: stream.map(|(s, _)| s),
        };
        self.run_request(&r, false, false)
    }

    /// Check a request against the safety policy, then send it: to the ECU,
    /// or to the simulated one (its default reply). `manual` marks a request
    /// sent from the Requests tab, `confirmed` one the user confirmed in the
    /// dialog for risky requests.
    fn run_request(&self, r: &Ready, manual: bool, confirmed: bool) {
        let (name, inputs) = (r.name.as_str(), r.typed.as_slice());
        let Some(stream) = r.stream.clone() else {
            self.log(3, trf("  request {} not found", &[&name]));
            return;
        };
        let verdict = {
            let st = self.st.borrow();
            let Some(req) = st.open.as_ref().and_then(|o| o.file.request(name)) else {
                return;
            };
            st.policy.check(&req.sentbytes)
        };
        match verdict {
            SafetyVerdict::Blocked { service } => self.log(
                2,
                trf(
                    "  ⛔ {} [{}] blocked: service {} writes to the ECU (read-only mode)",
                    &[&name, &stream, &format!("{service:02X}")],
                ),
            ),
            SafetyVerdict::Malformed => self.log(
                3,
                trf("  ✗ {} [{}] is not a valid request", &[&name, &stream]),
            ),
            SafetyVerdict::Allowed => {
                // the policy saw the template; check the final bytes too
                let verdict = self.st.borrow().policy.check(&stream);
                if verdict != SafetyVerdict::Allowed {
                    self.log(
                        2,
                        trf(
                            "  ⛔ {} [{}] blocked by the safety policy",
                            &[&name, &stream],
                        ),
                    );
                    return;
                }
                if self.backup_view_open() {
                    self.log(
                        journal::INFO,
                        trf(
                            "  {}: backup view, nothing is sent (values come from the backup)",
                            &[&name],
                        ),
                    );
                    return;
                }
                // e.g. a screen that sends it by itself when it opens
                if !confirmed && SafetyPolicy::danger_hex(&stream).is_some() {
                    self.log(
                        journal::BLOCKED,
                        trf(
                            "  ⛔ {} [{}] not sent: it can damage the module and needs its own confirmation",
                            &[&name, &stream],
                        ),
                    );
                    return;
                }
                if self.live() {
                    let Some(bytes) = ddt_transport::parse_hex(&stream) else {
                        return;
                    };
                    let mut st = self.st.borrow_mut();
                    st.next_tag += 1;
                    let tag = st.next_tag;
                    st.pending.insert(
                        tag,
                        Pending {
                            request: name.to_string(),
                            manual,
                            backup: false,
                        },
                    );
                    drop(st);
                    self.conn.send(Cmd::Request {
                        tag,
                        bytes,
                        confirmed,
                    });
                    return;
                }
                let is_write = !SafetyPolicy::is_read_hex(&stream);
                if is_write && self.demo_session() {
                    // expert mode in demo: still only simulated
                    self.demo_write(name, &stream, inputs);
                    return;
                }
                self.log(1, format!("  → {name}  {stream}"));
                let reply = {
                    let st = self.st.borrow();
                    let o = st.open.as_ref().unwrap();
                    let href = &st.entries[o.entry].href;
                    o.file
                        .request(name)
                        .map(|r| st.demo_ecu.reply(href, &o.file, r))
                        .unwrap_or_default()
                };
                self.log(
                    4,
                    format!("  ← {}  ({})", spaced_hex(&reply), tr("simulated")),
                );
                let mut st = self.st.borrow_mut();
                let o = st.open.as_mut().unwrap();
                if let Some(req) = o.file.request(name) {
                    if let Ok(v) = o.file.decode_reply(req, &reply) {
                        o.values.insert(name.to_string(), v);
                    }
                }
            }
        }
    }

    /// CLIP mode cannot write in this version, so it has no expert mode.
    fn no_expert(&self) -> bool {
        let no = self.st.borrow().clip.mode && !clip::CLIP_WRITES;
        if no {
            self.log(
                journal::BLOCKED,
                tr("CLIP mode is read-only in this version."),
            );
        }
        no
    }

    /// Back to read-only mode. True when expert mode was on.
    fn read_only_again(&self) -> bool {
        self.ui().set_expert_mode(false);
        let was = std::mem::replace(&mut self.st.borrow_mut().policy.mode, SafetyMode::ReadOnly)
            == SafetyMode::Expert;
        self.conn.send(Cmd::Mode(SafetyMode::ReadOnly));
        if was {
            if self.st.borrow().job {
                self.conn.stop_job();
            }
            self.log(4, tr("Read-only mode: write requests are blocked."));
            self.refresh_request_detail();
        }
        was
    }

    /// Run `work` on the connection thread, then `done` with its result here.
    /// Only one job runs at a time; false when it did not start.
    fn job<T: Send + 'static>(
        &self,
        work: impl FnOnce(Option<&mut ddt_transport::DiagSession>, &conn::JobEnv) -> Result<T, String>
            + Send
            + 'static,
        done: impl FnOnce(&App, Result<T, String>) + Send + 'static,
    ) -> bool {
        if std::mem::replace(&mut self.st.borrow_mut().job, true) {
            return false;
        }
        self.conn.job(move |s, env| {
            let r = work(s, env);
            post(move |a| {
                a.st.borrow_mut().job = false;
                done(a, r);
            });
        });
        true
    }

    // ---------- connection ----------

    /// How the open ECU is reached, or why it cannot be.
    fn live_target(&self) -> Result<Target, String> {
        let st = self.st.borrow();
        let o = st.open.as_ref().ok_or_else(|| tr("Open an ECU first."))?;
        let e = &st.entries[o.entry];
        let obd = o.file.obd.clone().unwrap_or_default();
        let proto = obd.protocol.to_uppercase();
        if !(proto.is_empty() || proto == "CAN") {
            return Err(trf(
                "{} ECUs are not supported by the adapter driver yet (CAN only in this version)",
                &[&obd.protocol],
            ));
        }
        let (tx, rx) = match (&obd.send_id, &obd.recv_id) {
            (Some(t), Some(r)) if !t.is_empty() && !r.is_empty() => Some((t.clone(), r.clone())),
            _ => st.catalog.can_ids(&e.addr),
        }
        .ok_or_else(|| tr("No CAN identifiers known for this ECU"))?;
        Ok(Target {
            label: e.name.clone(),
            tx,
            rx,
            speed: match obd.baudrate {
                Some(250000) => CanSpeed::K250,
                Some(10400) => CanSpeed::Auto,
                _ => CanSpeed::K500,
            },
        })
    }

    /// Select the open ECU on the adapter (`ecu_file.connect_to_hardware`).
    fn select_live_ecu(&self) {
        match self.live_target() {
            Err(e) => self.log(journal::ERROR, e),
            Ok(Target {
                label,
                tx,
                rx,
                speed,
            }) => {
                self.conn.send(Cmd::Select {
                    label,
                    tx,
                    rx,
                    speed,
                });
                // default diagnostic session, like DDT4All (10 C0)
                self.send_raw_request("10C0");
            }
        }
    }

    /// Send a request that is not in the ECU file (session start).
    fn send_raw_request(&self, hex: &str) {
        let Some(bytes) = ddt_transport::parse_hex(hex) else {
            return;
        };
        let mut st = self.st.borrow_mut();
        st.next_tag += 1;
        let tag = st.next_tag;
        drop(st);
        self.conn.send(Cmd::Request {
            tag,
            bytes,
            confirmed: false,
        });
    }

    fn profile_from_ui(&self) -> AdapterProfile {
        let ui = self.ui();
        let kind = AdapterKind::ALL
            .get(ui.get_adapter_index().max(0) as usize)
            .copied()
            .unwrap_or_default();
        let st = self.st.borrow();
        let port = if kind.uses_tcp() {
            ui.get_wifi_address().to_string()
        } else if kind.uses_j2534() {
            st.j2534_drivers
                .get(ui.get_port_index().max(0) as usize)
                .cloned()
                .unwrap_or_default()
        } else if kind.uses_ble() {
            st.ble_devices
                .get(ui.get_port_index().max(0) as usize)
                .map(|d| d.id.clone())
                .unwrap_or_default()
        } else {
            st.ports
                .get(ui.get_port_index().max(0) as usize)
                .map(|p| p.path.clone())
                .unwrap_or_default()
        };
        let baud = ui
            .get_bauds()
            .row_data(ui.get_baud_index().max(0) as usize)
            .and_then(|b| b.parse().ok())
            .unwrap_or(BAUD_AUTO);
        AdapterProfile {
            name: ui.get_profile_name().to_string(),
            kind,
            port,
            baud,
        }
    }

    fn refresh_adapters(&self) {
        let ui = self.ui();
        let rows: Vec<AdapterOption> = AdapterKind::ALL
            .iter()
            .map(|k| AdapterOption {
                label: ss(if *k == AdapterKind::Demo {
                    tr("Demo (no car)")
                } else {
                    k.label().to_string()
                }),
                hint: ss(match k {
                    AdapterKind::Demo => tr("simulated ECUs"),
                    AdapterKind::ElmWifi => tr("TCP, 192.168.0.10:35000"),
                    AdapterKind::VlinkerMc => tr("do not pair it in the system settings"),
                    AdapterKind::ElmBluetooth => tr("pair it first, then pick its port"),
                    AdapterKind::J2534 if !k.available() => tr("on Windows only"),
                    AdapterKind::J2534 => tr("install its driver first"),
                    _ => tr("USB serial port"),
                }),
                available: k.available(),
            })
            .collect();
        ui.set_adapters(ModelRc::new(VecModel::from(rows)));
        let st = self.st.borrow();
        let names: Vec<SharedString> = st.settings.profiles.iter().map(|p| ss(&p.name)).collect();
        ui.set_profiles(ModelRc::new(VecModel::from(names)));
    }

    /// After a successful BLE connection: keep the device for next time.
    fn remember_ble_device(&self) {
        let mut st = self.st.borrow_mut();
        let p = st.profile.clone();
        if !p.kind.uses_ble() || p.port.is_empty() {
            return;
        }
        let name = st
            .ble_devices
            .iter()
            .find(|d| d.id == p.port)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| p.port.clone());
        let dev = config::BleDevice {
            id: p.port.clone(),
            name: name.clone(),
        };
        st.settings
            .ble_devices
            .insert(p.kind.label().to_string(), dev);
        st.settings.save();
        drop(st);
        self.log(
            journal::INFO,
            trf("Bluetooth LE device remembered: {} ({})", &[&name, &p.port]),
        );
    }

    fn scan_ble(&self) {
        let ui = self.ui();
        ui.set_ports(ModelRc::new(VecModel::from(vec![ss(tr(
            "Searching for Bluetooth LE devices…",
        ))])));
        ui.set_port_index(0);
        self.st.borrow_mut().ble_devices.clear();
        self.conn.send(Cmd::BleScan);
    }

    /// A Bluetooth LE adapter: offer the device that connected last (or the
    /// profile's), without a new search. Refresh searches again.
    fn show_ble(&self, kind: AdapterKind) {
        let known = {
            let st = self.st.borrow();
            let saved = st.settings.ble_devices.get(kind.label()).cloned();
            let want = (st.profile.kind == kind && !st.profile.port.is_empty())
                .then(|| st.profile.port.clone());
            match (want, saved) {
                (Some(id), Some(s)) if s.id == id => Some(s),
                (Some(id), _) => Some(config::BleDevice {
                    name: id.clone(),
                    id,
                }),
                (None, s) => s,
            }
        };
        let Some(dev) = known else {
            self.scan_ble();
            return;
        };
        let ui = self.ui();
        ui.set_ports(ModelRc::new(VecModel::from(vec![ss(trf(
            "{} (last used)",
            &[&dev.name],
        ))])));
        ui.set_port_index(0);
        self.st.borrow_mut().ble_devices = vec![ddt_transport::ble::BleDevice {
            id: dev.id,
            name: dev.name,
            rssi: None,
        }];
    }

    fn refresh_ports(&self) {
        self.refresh_ports_with(false);
    }

    /// force: search for BLE devices again even if one is remembered.
    fn refresh_ports_with(&self, force: bool) {
        let kind = AdapterKind::ALL
            .get(self.ui().get_adapter_index().max(0) as usize)
            .copied()
            .unwrap_or_default();
        if kind.uses_ble() {
            if force {
                self.scan_ble();
            } else {
                self.show_ble(kind);
            }
            return;
        }
        if kind.uses_j2534() {
            self.show_j2534();
            return;
        }
        let ports = list_serial_ports();
        self.st.borrow_mut().all_ports = ports;
        self.show_ports(None);
    }

    /// The installed J2534 drivers; the profile's own is selected.
    fn show_j2534(&self) {
        let ui = self.ui();
        let drivers = ddt_transport::j2534::list_drivers();
        let mut st = self.st.borrow_mut();
        let index = drivers.iter().position(|d| *d == st.profile.port);
        let rows: Vec<SharedString> = if !AdapterKind::J2534.available() {
            vec![ss(tr("on Windows only"))]
        } else if drivers.is_empty() {
            vec![ss(tr("no J2534 driver is installed"))]
        } else {
            drivers.iter().map(ss).collect()
        };
        st.j2534_drivers = drivers;
        drop(st);
        ui.set_ports(ModelRc::new(VecModel::from(rows)));
        ui.set_port_index(index.unwrap_or(0) as i32);
    }

    /// While the start dialog is open: list the ports again in the
    /// background, so an adapter plugged in later shows up by itself.
    fn watch_ports(&self) {
        let ui = self.ui();
        let serial = AdapterKind::ALL
            .get(ui.get_adapter_index().max(0) as usize)
            .is_some_and(|k| k.uses_serial());
        if !ui.get_show_start() || ui.get_checking() || !serial {
            return;
        }
        if std::mem::replace(&mut self.st.borrow_mut().listing_ports, true) {
            return;
        }
        std::thread::spawn(|| {
            let ports = list_serial_ports();
            let _ = slint::invoke_from_event_loop(move || with_app(|a| a.ports_listed(ports)));
        });
    }

    fn ports_listed(&self, ports: Vec<PortInfo>) {
        let selected = {
            let mut st = self.st.borrow_mut();
            st.listing_ports = false;
            if st.all_ports == ports {
                return;
            }
            // the profile's own port was plugged in: take it, otherwise
            // leave the user's selection alone
            let want = &st.profile.port;
            let arrived = ports.iter().any(|p| p.path == *want)
                && !st.all_ports.iter().any(|p| p.path == *want);
            let current = st
                .ports
                .get(self.ui().get_port_index().max(0) as usize)
                .map(|p| p.path.clone());
            st.all_ports = ports;
            current.filter(|_| !arrived)
        };
        self.show_ports(selected);
    }

    /// Fill the port box: the ports that can be the chosen kind of adapter,
    /// or all of them. `selected` stays selected, else the profile's port.
    fn show_ports(&self, selected: Option<String>) {
        let ui = self.ui();
        let kind = AdapterKind::ALL
            .get(ui.get_adapter_index().max(0) as usize)
            .copied()
            .unwrap_or_default();
        if !kind.uses_serial() {
            return;
        }
        let all = ui.get_show_all_ports();
        let saved = self.st.borrow().profile.port.clone();
        let ports: Vec<PortInfo> = self
            .st
            .borrow()
            .all_ports
            .iter()
            .filter(|p| all || p.fits(kind) || p.path == saved)
            .cloned()
            .collect();
        let want = selected
            .filter(|s| ports.iter().any(|p| p.path == *s))
            .unwrap_or(saved);
        let rows: Vec<SharedString> = ports
            .iter()
            .map(|p| {
                if p.hint.is_empty() {
                    ss(&p.path)
                } else {
                    ss(format!("{}  ({})", p.path, p.hint))
                }
            })
            .collect();
        let idx = ports.iter().position(|p| p.path == want).unwrap_or(0);
        if rows.is_empty() {
            ui.set_ports(ModelRc::new(VecModel::from(vec![ss(tr(
                "no adapter found, plug it in",
            ))])));
        } else {
            ui.set_ports(ModelRc::new(VecModel::from(rows)));
        }
        ui.set_port_index(idx as i32);
        self.st.borrow_mut().ports = ports;
    }

    /// Put a profile's values into the start dialog.
    fn show_profile(&self, p: &AdapterProfile) {
        let ui = self.ui();
        let ki = AdapterKind::ALL
            .iter()
            .position(|k| *k == p.kind)
            .unwrap_or(0);
        ui.set_adapter_index(ki as i32);
        if p.kind.uses_tcp() && !p.port.is_empty() {
            ui.set_wifi_address(ss(&p.port));
        }
        let bi = (0..ui.get_bauds().row_count())
            .find(|i| {
                ui.get_bauds()
                    .row_data(*i)
                    .map(|b| b.as_str() == p.baud.to_string())
                    == Some(true)
            })
            .unwrap_or(0);
        ui.set_baud_index(bi as i32);
        ui.set_profile_name(ss(&p.name));
        self.st.borrow_mut().profile = p.clone();
        self.refresh_ports();
    }

    fn adapter_changed(&self, index: usize) {
        let kind = AdapterKind::ALL.get(index).copied().unwrap_or_default();
        let ui = self.ui();
        ui.set_baud_index(0); // Auto
        ui.set_check_result(ss(""));
        if kind.uses_serial() {
            self.refresh_ports();
        } else if kind.uses_ble() {
            self.show_ble(kind);
        } else if kind.uses_j2534() {
            self.show_j2534();
        }
    }

    fn update_connection_text(&self) {
        let ui = self.ui();
        let st = self.st.borrow();
        ui.set_connected(st.connected);
        ui.set_demo(st.demo);
        ui.set_connection_text(ss(if let Some(b) = &st.backup_view {
            trf(
                "Backup: {}",
                &[&join_parts(&[
                    &b.meta.ecu,
                    &b.meta.version,
                    &b.meta.started,
                ])],
            )
        } else if !st.connected {
            tr("Not connected")
        } else if st.demo {
            tr("Demo mode – no adapter connected")
        } else {
            let kind = st.profile.kind.label();
            let name = st.adapter_name.as_str();
            join_parts(&[kind, if name == kind { "" } else { name }])
        }));
        // a backup shows the voltage of the time it was made
        let live = st.backup_view.is_none() && st.connected && !st.demo;
        let v = match &st.backup_view {
            Some(b) => b.voltage().map(|v| v as f32),
            None if st.connected && st.demo => Some(demo::VOLTAGE),
            None => st.voltage.filter(|_| live),
        };
        ui.set_voltage(ss(v.map(|v| format!("{v:.1} V")).unwrap_or_default()));
        ui.set_voltage_low(live && v.is_some_and(low_voltage));
    }

    /// Every few seconds while a real adapter is connected. It also notices
    /// an adapter that went away while nothing else was sent.
    fn poll_voltage(&self) {
        let ask = {
            let st = self.st.borrow();
            st.connected
                && !st.demo
                && !st.scanning
                && !st.job
                && (st.pending.is_empty() || st.backup.is_some())
                // the adapter does not know the command
                && st.voltage_misses < 3
        };
        if ask {
            self.conn.send(Cmd::Voltage);
        }
    }

    // ---------- updates ----------

    /// Look for a newer version. `asked`: from the menu, so say what came out
    /// of it; at start only a found update is shown.
    fn check_updates(&self, asked: bool) {
        let ui = self.ui();
        if ui.get_update_busy() {
            ui.set_show_update(asked || ui.get_show_update());
            return;
        }
        ui.set_update_busy(true);
        ui.set_update_status(ss(tr("Looking for a new version…")));
        if asked {
            ui.set_show_update(true);
        }
        std::thread::spawn(move || {
            let r = update::check();
            let _ =
                slint::invoke_from_event_loop(move || with_app(|a| a.updates_checked(r, asked)));
        });
    }

    fn updates_checked(&self, r: Result<Option<update::Update>, String>, asked: bool) {
        let ui = self.ui();
        ui.set_update_busy(false);
        match r {
            Ok(Some(u)) => {
                self.log(
                    journal::INFO,
                    trf("New version available: {}", &[&u.version]),
                );
                ui.set_update_version(ss(u.version.to_string()));
                ui.set_update_notes(ss(&u.notes));
                ui.set_update_installable(u.installable());
                ui.set_update_status(ss(if u.installable() {
                    tr("The app downloads and checks the new version, then restarts.")
                } else {
                    tr("This copy cannot update itself. Download the new version from the release page.")
                }));
                self.st.borrow_mut().update = Some(u);
            }
            Ok(None) => {
                ui.set_update_version(ss(""));
                ui.set_update_status(ss(tr("You have the newest version.")));
            }
            Err(e) => {
                ui.set_update_status(ss(trf("Could not look for updates: {}", &[&e])));
                if asked {
                    self.log(journal::ERROR, trf("Could not look for updates: {}", &[&e]));
                }
            }
        }
    }

    fn install_update(&self) {
        let ui = self.ui();
        if self.busy() {
            ui.set_update_status(ss(tr("Disconnect from the vehicle first.")));
            return;
        }
        let Some(u) = self.st.borrow().update.clone() else {
            return;
        };
        ui.set_update_busy(true);
        ui.set_update_progress(0.0);
        ui.set_update_status(ss(trf("Downloading {}…", &[&u.version])));
        self.log(journal::INFO, trf("Downloading {}…", &[&u.version]));
        std::thread::spawn(move || {
            let shown = std::cell::Cell::new(0.0f32);
            let r = update::install(&u, &|p| {
                if p - shown.get() >= 0.01 {
                    shown.set(p);
                    let _ = slint::invoke_from_event_loop(move || {
                        with_app(|a| a.ui().set_update_progress(p))
                    });
                }
            });
            let _ = slint::invoke_from_event_loop(move || with_app(|a| a.update_installed(r)));
        });
    }

    /// Start the new version (or its setup program) and quit.
    fn update_installed(&self, r: Result<std::process::Command, String>) {
        let started = r.and_then(|mut c| c.spawn().map(|_| ()).map_err(|e| e.to_string()));
        match started {
            Ok(()) => {
                self.log(journal::OK, tr("Update installed, restarting…"));
                self.request_quit(true);
            }
            Err(e) => {
                let ui = self.ui();
                ui.set_update_busy(false);
                ui.set_update_status(ss(trf("Update failed: {}", &[&e])));
                self.log(journal::ERROR, trf("Update failed: {}", &[&e]));
            }
        }
    }

    fn open_release_page(&self) {
        let page = self.st.borrow().update.as_ref().map(|u| u.page.clone());
        let url = page.unwrap_or_else(|| format!("{}/releases", report::REPOSITORY));
        if let Err(e) = webbrowser::open(&url) {
            self.log(journal::ERROR, format!("{url}: {e}"));
        }
    }

    // ---------- diagnostics and problem reports ----------

    /// Tools > Adapter diagnostics: the connected adapter, or the one chosen
    /// in the start dialog.
    fn diagnose(&self) {
        let ui = self.ui();
        let profile = if self.live() {
            None
        } else {
            let p = self.profile_from_ui();
            if p.kind == AdapterKind::Demo {
                ui.set_show_diagnostics(true);
                ui.set_diag_rows(Default::default());
                ui.set_diag_status(ss(tr("Choose an adapter in the connection window first.")));
                return;
            }
            Some(p)
        };
        self.st.borrow_mut().diagnostics = None;
        ui.set_show_diagnostics(true);
        ui.set_diag_running(true);
        ui.set_diag_rows(Default::default());
        ui.set_diag_status(ss(tr("Asking the adapter…")));
        self.begin(tr("Adapter diagnostics"));
        self.conn.send(Cmd::Diagnose(profile));
    }

    fn show_diagnostics(&self, r: Result<Diagnostics, String>) {
        let ui = self.ui();
        ui.set_diag_running(false);
        match r {
            Ok(d) => {
                let rows: Vec<KeyValue> = Self::diag_rows(&d)
                    .into_iter()
                    .map(|(k, v)| KeyValue {
                        key: ss(k),
                        value: ss(v),
                    })
                    .collect();
                for r in &rows {
                    self.log(journal::INFO, format!("{}: {}", r.key, r.value));
                }
                ui.set_diag_rows(ModelRc::new(VecModel::from(rows)));
                ui.set_diag_status(ss(""));
                self.st.borrow_mut().diagnostics = Some(d);
            }
            Err(e) => {
                ui.set_diag_status(ss(format!("✗ {e}")));
                self.log(journal::ERROR, e);
            }
        }
    }

    fn diag_rows(d: &Diagnostics) -> Vec<(String, String)> {
        let none = || tr("not reported by this adapter");
        let voltage = match d.voltage {
            Some(v) if low_voltage(v) => format!("{v:.1} V  ({})", tr("low")),
            Some(v) => format!("{v:.1} V"),
            None => none(),
        };
        let can = match &d.can {
            Some(c) => match c.errors {
                Some((0, 0)) => format!("{}  ({})", c.raw, tr("no bus errors")),
                Some((t, r)) => format!(
                    "{}  ({})",
                    c.raw,
                    trf("bus errors: {} sending, {} receiving", &[&t, &r])
                ),
                None => c.raw.clone(),
            },
            None => none(),
        };
        let mut rows = vec![
            (tr("Port"), d.link.clone()),
            (tr("Version"), d.version.clone()),
            (tr("Device"), d.device.clone().unwrap_or_else(none)),
        ];
        if let Some(s) = &d.stn {
            rows.push((tr("Chip"), s.clone()));
        }
        rows.extend([
            (tr("Voltage"), voltage),
            (tr("Protocol"), d.protocol.clone().unwrap_or_else(none)),
            (tr("CAN status"), can),
        ]);
        rows
    }

    /// Version, system and adapter, for the export and the GitHub issue.
    fn facts(&self) -> Vec<(&'static str, String)> {
        let st = self.st.borrow();
        let live = st.connected && !st.demo;
        let d = st.diagnostics.as_ref();
        let mut v = vec![
            ("DDT-Next", update::VERSION.to_string()),
            ("System", report::os_name()),
            (
                "Adapter",
                if live {
                    format!("{}, {}", st.profile.kind.label(), st.adapter_name)
                } else {
                    "not connected".into()
                },
            ),
        ];
        if live || d.is_some() {
            let version = d.map(|d| d.version.as_str()).unwrap_or(&st.adapter_version);
            let link = d.map(|d| d.link.as_str()).unwrap_or(&st.adapter_link);
            v.push(("Adapter version", format!("{version} ({link})")));
        }
        if let Some(x) = d.and_then(|d| d.voltage).or(st.voltage) {
            v.push(("Voltage", format!("{x:.1} V")));
        }
        if let Some(p) = d.and_then(|d| d.protocol.clone()) {
            v.push(("Protocol", p));
        }
        if let Some(c) = d.and_then(|d| d.can.clone()) {
            v.push(("CAN status", c.raw));
        }
        v
    }

    /// Save the diagnostics and the log of this session to one text file.
    fn export_diagnostics(&self) {
        let name = format!(
            "ddt-next-diagnostics-{}.txt",
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
        );
        let Some(file) = rfd::FileDialog::new()
            .set_title(tr("Save diagnostics"))
            .set_file_name(name)
            .save_file()
        else {
            return;
        };
        let mut text = String::from("DDT-Next adapter diagnostics\n\n");
        for (k, v) in self.facts() {
            text.push_str(&format!("{k}: {v}\n"));
        }
        text.push_str("\n--- log of this session ---\n");
        let log = self.journal.borrow().path().cloned();
        if let Some(p) = log {
            text.push_str(&report::file_tail(&p, 5 * 1024 * 1024));
        }
        match std::fs::write(&file, text) {
            Ok(()) => self.log(
                journal::OK,
                trf("Diagnostics saved: {}", &[&file.display()]),
            ),
            Err(e) => self.log(journal::ERROR, format!("{}: {e}", file.display())),
        }
    }

    /// Help > Report a problem: a prefilled GitHub issue in the browser.
    fn report_problem(&self) {
        let log = self
            .journal
            .borrow()
            .path()
            .map(|p| report::file_tail(p, 64 * 1024))
            .unwrap_or_default();
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let url = report::issue_url(&self.facts(), &log, home.as_deref());
        match webbrowser::open(&url) {
            Ok(()) => self.log(
                journal::INFO,
                tr("The report opened in the browser. Check it, nothing is sent until you submit it."),
            ),
            Err(e) => self.log(journal::ERROR, format!("{}/issues: {e}", report::REPOSITORY)),
        }
    }

    /// Start (or restart) the session from the start dialog.
    fn start_session(&self, with_adapter: bool) {
        let profile = if with_adapter {
            self.profile_from_ui()
        } else {
            AdapterProfile::demo()
        };
        {
            let mut st = self.st.borrow_mut();
            st.profile = profile.clone();
            st.demo = !with_adapter;
            st.connected = false;
            st.backup_view = None;
        }
        self.ui().set_backup_view(false);
        self.update_connection_text();
        if with_adapter {
            self.journal.borrow_mut().begin(
                "",
                &trf("Connecting: {} {}", &[&profile.kind.label(), &profile.port]),
            );
            self.ui().set_checking(true);
            self.ui().set_check_result(ss(tr("Connecting…")));
        } else {
            self.journal.borrow_mut().begin("", &tr("Demo mode"));
            self.ui().set_show_start(false);
        }
        self.log_changed();
        self.conn.send(Cmd::Open(profile));
    }

    fn start_scan(&self) {
        let targets: Vec<(String, String, String)> = {
            let st = self.st.borrow();
            if !st.connected || st.scanning {
                return;
            }
            let mut addrs: BTreeSet<String> = BTreeSet::new();
            for e in st.entries.iter().filter(|e| Self::for_vehicle(&st, e)) {
                if e.protocol == Protocol::Can {
                    addrs.insert(e.addr.to_uppercase());
                }
            }
            addrs
                .into_iter()
                .filter_map(|a| st.catalog.can_ids(&a).map(|(t, r)| (a, t, r)))
                .collect()
        };
        let vehicle = self.ui().get_vehicle_name().to_string();
        let adapter = {
            let st = self.st.borrow();
            let p = &st.profile;
            let name = if p.name.is_empty() {
                "-".to_string()
            } else {
                p.name.clone()
            };
            format!("{} {} ({}: {name})", p.kind.label(), p.port, tr("profile"))
        };
        {
            let mut j = self.journal.borrow_mut();
            j.begin(
                "",
                &trf("Scan CAN: {} addresses ({})", &[&targets.len(), &vehicle]),
            );
            j.line(journal::INFO, "", &trf("Adapter: {}", &[&adapter]));
            let list: Vec<String> = targets
                .iter()
                .map(|(a, t, r)| format!("{a} ({t}/{r})"))
                .collect();
            j.line(
                journal::INFO,
                "",
                &trf("Addresses: {}", &[&list.join(", ")]),
            );
        }
        self.log_changed();
        {
            let mut st = self.st.borrow_mut();
            st.scanning = true;
            st.scan_started = Some((std::time::Instant::now(), targets.len()));
        }
        let ui = self.ui();
        ui.set_scanning(true);
        ui.set_scan_progress(0.0);
        ui.set_scan_status(ss(tr("Scanning…")));
        self.conn.send(Cmd::Scan(targets));
    }

    /// Turn scan answers into vehicle ECUs (`check_ecu2`).
    fn scan_done(&self, found: Vec<RawIdent>) {
        let db = self.st.borrow().db.clone();
        let mut exact = 0;
        let mut approx = 0;
        let mut unknown = 0;
        let answered = found.len();
        for f in found {
            let group = self
                .st
                .borrow()
                .catalog
                .group_name(&f.addr)
                .unwrap_or("?")
                .to_string();
            let detail = format!(
                "{} {} {} v{}",
                f.supplier.trim(),
                f.soft.trim(),
                f.version.trim(),
                f.diagversion
            );
            let m = db.as_ref().and_then(|db| {
                db.identify(
                    &f.bus,
                    &f.addr,
                    &f.diagversion,
                    &f.supplier,
                    &f.soft,
                    &f.version,
                )
            });
            let (status, name, href) = match m {
                Some(IdentMatch::Exact(t)) => {
                    exact += 1;
                    (0, t.name.clone(), Some(t.href.clone()))
                }
                Some(IdentMatch::Approximate(t)) => {
                    approx += 1;
                    (1, t.name.clone(), Some(t.href.clone()))
                }
                None => {
                    unknown += 1;
                    (3, format!("{group} ({})", tr("no ECU file")), None)
                }
            };
            let (lvl, what) = match status {
                0 => (journal::OK, tr("Identified ECU")),
                1 => (journal::INFO, tr("Found ECU (not perfect match)")),
                _ => (journal::ERROR, tr("Found ECU (no relevant ECU file found)")),
            };
            self.journal.borrow_mut().line(
                lvl,
                &f.addr,
                &format!(
                    "{what}: [{group}] {name}  DIAGVERSION [{}] SUPPLIER [{}] SOFT [{}] VERSION [{}]",
                    f.diagversion,
                    f.supplier.trim(),
                    f.soft.trim(),
                    f.version.trim()
                ),
            );
            let mut st = self.st.borrow_mut();
            st.vecus.retain(|v| v.addr != f.addr || v.status == 2);
            st.vecus.push(VehEcu {
                name,
                group,
                addr: f.addr.clone(),
                detail,
                status,
                href,
            });
        }
        let (secs, asked) = self
            .st
            .borrow_mut()
            .scan_started
            .take()
            .map(|(t, n)| (t.elapsed().as_secs_f32(), n))
            .unwrap_or((0.0, answered));
        let mut j = self.journal.borrow_mut();
        j.line(
            journal::OK,
            "",
            &trf(
                "Scan finished: {} exact, {} approximate, {} without ECU file",
                &[&exact, &approx, &unknown],
            ),
        );
        j.line(
            journal::INFO,
            "",
            &trf(
                "{} of {} addresses answered, {} silent, {} s",
                &[
                    &answered,
                    &asked,
                    &asked.saturating_sub(answered),
                    &format!("{secs:.1}"),
                ],
            ),
        );
        drop(j);
        self.log_changed();
        {
            let mut st = self.st.borrow_mut();
            st.scanning = false;
            st.vecus
                .sort_by(|a, b| a.group.cmp(&b.group).then(a.addr.cmp(&b.addr)));
        }
        let ui = self.ui();
        ui.set_scanning(false);
        ui.set_scan_status(ss(trf(
            "{} exact, {} approximate, {} without ECU file",
            &[&exact, &approx, &unknown],
        )));
        self.refresh_ecu_list();
        self.persist_vehicle();
        // the adapter still points at the last address of the scan: without
        // this the open ECU's next request would go to another module
        if self.live() && self.st.borrow().open.is_some() {
            self.select_live_ecu();
        }
    }

    fn add_to_vehicle(&self, index: usize) {
        {
            let mut st = self.st.borrow_mut();
            let Some(e) = st.entries.get(index) else {
                return;
            };
            if st
                .vecus
                .iter()
                .any(|v| v.href.as_deref() == Some(e.href.as_str()))
            {
                return;
            }
            let v = VehEcu {
                name: e.name.clone(),
                group: e.group.clone(),
                addr: e.addr.clone(),
                detail: proto_name(e.protocol).to_string(),
                status: 2,
                href: Some(e.href.clone()),
            };
            st.vecus.push(v);
        }
        self.refresh_ecu_list();
        self.persist_vehicle();
    }

    fn vehicle_ecu_selected(&self, index: usize) {
        let entry = {
            let st = self.st.borrow();
            st.vecus
                .get(index)
                .and_then(|v| v.href.as_deref())
                .and_then(|h| st.entries.iter().position(|e| e.href == h))
        };
        match entry {
            Some(e) => self.open_ecu(e),
            None => self.log(
                journal::ERROR,
                tr("No ECU file for this module in the database"),
            ),
        }
    }

    fn save_ecu_list(&self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title(tr("Save ECU list"))
            .set_file_name("mycar.ecus.json")
            .add_filter("ECU list", &["json", "ecu"])
            .save_file()
        else {
            return;
        };
        let list = self.st.borrow().vecus.clone();
        match serde_json::to_vec_pretty(&list).map(|b| std::fs::write(&path, b)) {
            Ok(Ok(())) => self.log(journal::OK, trf("ECU list saved: {}", &[&path.display()])),
            _ => self.log(journal::ERROR, trf("Cannot write {}", &[&path.display()])),
        }
    }

    fn load_ecu_list(&self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title(tr("Load ECU list"))
            .add_filter("ECU list", &["json", "ecu"])
            .pick_file()
        else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap_or_default();
        // our format, or DDT4All's .ecu ([[name, ecu file name], ...])
        let list: Option<Vec<VehEcu>> = serde_json::from_slice(&bytes).ok().or_else(|| {
            let old: Vec<(String, String)> = serde_json::from_slice(&bytes).ok()?;
            let st = self.st.borrow();
            Some(
                old.into_iter()
                    .map(|(label, name)| {
                        let e = st.entries.iter().find(|e| e.name == name);
                        VehEcu {
                            name: if name.is_empty() {
                                label.clone()
                            } else {
                                name.clone()
                            },
                            group: e.map(|e| e.group.clone()).unwrap_or_default(),
                            addr: e.map(|e| e.addr.clone()).unwrap_or_default(),
                            detail: label,
                            status: 2,
                            href: e.map(|e| e.href.clone()),
                        }
                    })
                    .collect(),
            )
        });
        match list {
            Some(l) => {
                self.log(journal::OK, trf("ECU list loaded: {} ECUs", &[&l.len()]));
                self.st.borrow_mut().vecus = l;
                self.ui().set_side_tab(0);
                self.refresh_ecu_list();
                self.persist_vehicle();
            }
            None => self.log(journal::ERROR, trf("Cannot read {}", &[&path.display()])),
        }
    }

    /// Handle what the connection thread reported.
    fn pump(&self) {
        while let Ok(ev) = self.conn.rx.try_recv() {
            match ev {
                Evt::Opened(Ok((version, link))) => {
                    // every connection starts without the right to write
                    self.read_only_again();
                    let demo = {
                        let mut st = self.st.borrow_mut();
                        st.connected = true;
                        // what the adapter calls itself: its Bluetooth or USB
                        // name, else the ELM version
                        let port = st.profile.port.clone();
                        let kind = st.profile.kind;
                        let name = if kind.uses_ble() {
                            st.ble_devices
                                .iter()
                                .find(|d| d.id == port)
                                .map(|d| d.name.clone())
                        } else if kind.uses_serial() {
                            st.all_ports
                                .iter()
                                .find(|p| p.path == port)
                                .map(|p| p.hint.clone())
                        } else if kind.uses_j2534() {
                            Some(port)
                        } else {
                            None
                        };
                        st.adapter_name = name
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| version.clone());
                        st.adapter_version = version.clone();
                        st.adapter_link = link.clone();
                        st.voltage = None;
                        st.voltage_misses = 0;
                        st.diagnostics = None;
                        // it can be another car
                        st.backup_settled.clear();
                        st.demo
                    };
                    self.update_connection_text();
                    self.clip_connection_changed();
                    let ui = self.ui();
                    ui.set_checking(false);
                    ui.set_check_result(ss(""));
                    ui.set_show_start(false);
                    if demo {
                        self.log(
                            journal::INFO,
                            tr("Demo mode: nothing is sent to a vehicle. Values come from the database's default replies."),
                        );
                    } else {
                        self.log(
                            journal::OK,
                            trf("Adapter ready: {}", &[&format!("{version} ({link})")]),
                        );
                        self.remember_ble_device();
                        self.conn.send(Cmd::Voltage);
                        // re-read the open ECU from the car
                        let open = self.st.borrow().open.as_ref().map(|o| o.entry);
                        if let Some(e) = open {
                            self.open_ecu(e);
                        }
                    }
                    if self.st.borrow().settings.profiles.is_empty() && !demo {
                        // remember a working connection
                        let mut p = self.st.borrow().profile.clone();
                        if p.name.is_empty() {
                            p.name = p.kind.label().to_string();
                        }
                        let mut st = self.st.borrow_mut();
                        st.settings.profiles.push(p);
                        st.settings.last_profile = Some(0);
                        st.settings.save();
                    }
                }
                Evt::Opened(Err(e)) => {
                    self.st.borrow_mut().connected = false;
                    self.update_connection_text();
                    let ui = self.ui();
                    ui.set_checking(false);
                    ui.set_check_result(ss(format!("✗ {e}")));
                    self.log(journal::ERROR, trf("Connection failed: {}", &[&e]));
                }
                Evt::Checked { ok, text } => {
                    let ui = self.ui();
                    ui.set_checking(false);
                    ui.set_check_result(ss(if ok {
                        format!("✓ {text}")
                    } else {
                        format!("✗ {text}")
                    }));
                    self.log(
                        if ok { journal::OK } else { journal::ERROR },
                        trf("Connection check: {}", &[&text]),
                    );
                }
                Evt::Voltage(v) => {
                    let was_low = {
                        let mut st = self.st.borrow_mut();
                        if v.is_none() {
                            st.voltage_misses += 1;
                        } else {
                            st.voltage_misses = 0;
                        }
                        std::mem::replace(&mut st.voltage, v).is_some_and(low_voltage)
                    };
                    if let Some(v) = v.filter(|v| low_voltage(*v) && !was_low) {
                        self.log(
                            journal::ERROR,
                            trf(
                                "Low battery voltage: {} V. Connect a charger before you go on.",
                                &[&format!("{v:.1}")],
                            ),
                        );
                    }
                    self.update_connection_text();
                }
                Evt::Diagnosed(r) => self.show_diagnostics(r),
                Evt::Trace(lines) => {
                    let mut j = self.journal.borrow_mut();
                    for t in &lines {
                        j.trace(t);
                    }
                    drop(j);
                    self.log_changed();
                }
                Evt::ScanProgress { done, total, addr } => {
                    let ui = self.ui();
                    ui.set_scan_progress(if total > 0 {
                        done as f32 / total as f32
                    } else {
                        1.0
                    });
                    let group = self
                        .st
                        .borrow()
                        .catalog
                        .group_name(&addr)
                        .unwrap_or("")
                        .to_string();
                    ui.set_scan_status(ss(trf(
                        "Scanning {}/{}: {} {}",
                        &[&done, &total, &addr, &group],
                    )));
                    if !addr.is_empty() {
                        self.journal.borrow_mut().line(
                            journal::INFO,
                            &addr,
                            &trf(
                                "Scanning {}/{}: {} {}",
                                &[&(done + 1), &total, &addr, &group],
                            ),
                        );
                        self.log_changed();
                    }
                }
                Evt::ScanDone(found) => self.scan_done(found),
                Evt::Reply { tag, result } => {
                    let pending = self.st.borrow_mut().pending.remove(&tag);
                    let Some(p) = pending else { continue };
                    if p.backup {
                        self.backup_reply(&p.request, result);
                        continue;
                    }
                    let blocked = matches!(result, Err(SessionError::Blocked { .. }));
                    if !blocked {
                        let mut st = self.st.borrow_mut();
                        if let Some(o) = st.open.as_mut() {
                            let answered = matches!(&result, Ok(r) if !r.is_empty() && r.first() != Some(&0x7F));
                            let mut decoded = false;
                            if let (true, Some(req), Ok(reply)) =
                                (answered, o.file.request(&p.request), &result)
                            {
                                let hex = ddt_transport::hex_spaced(reply);
                                if let Ok(v) = o.file.decode_reply(req, &hex) {
                                    o.values.insert(p.request.clone(), v);
                                    decoded = true;
                                }
                            }
                            o.mark(&p.request, decoded);
                        }
                    }
                    if !blocked {
                        self.render_screen();
                    }
                    match result {
                        Ok(reply) if reply.first() != Some(&0x7F) => {
                            if p.manual {
                                self.refresh_request_detail();
                            }
                        }
                        Ok(_) => {}
                        Err(SessionError::Blocked { service }) => self.log(
                            journal::BLOCKED,
                            trf(
                                "  ⛔ {} [{}] blocked: service {} writes to the ECU (read-only mode)",
                                &[&p.request, &"", &format!("{service:02X}")],
                            ),
                        ),
                        Err(e) => self.log(journal::ERROR, format!("{}: {e}", p.request)),
                    }
                }
                Evt::BleDevices(r) => {
                    let ui = self.ui();
                    match r {
                        Ok(list) if !list.is_empty() => {
                            let want = self.st.borrow().profile.port.clone();
                            let rows: Vec<SharedString> = list
                                .iter()
                                .map(|d| match d.rssi {
                                    Some(r) => ss(format!("{}  ({r} dBm)", d.name)),
                                    None => ss(&d.name),
                                })
                                .collect();
                            let idx = list.iter().position(|d| d.id == want).unwrap_or(0);
                            ui.set_ports(ModelRc::new(VecModel::from(rows)));
                            ui.set_port_index(idx as i32);
                            self.st.borrow_mut().ble_devices = list;
                        }
                        Ok(_) => {
                            ui.set_ports(ModelRc::new(VecModel::from(vec![ss(tr(
                                "no Bluetooth LE device found",
                            ))])));
                        }
                        Err(e) => {
                            ui.set_ports(ModelRc::new(VecModel::from(vec![ss(&e)])));
                            self.log(journal::ERROR, e);
                        }
                    }
                }
                Evt::Lost(why) => {
                    self.read_only_again();
                    self.st.borrow_mut().connected = false;
                    self.clip_connection_changed();
                    self.update_connection_text();
                    self.drop_waiting();
                    self.log(
                        journal::ERROR,
                        trf(
                            "Connection to the adapter lost: {}. Check it, then connect again.",
                            &[&why],
                        ),
                    );
                    // a running backup ends here, with what it has read
                    if self.st.borrow().backup.is_some() {
                        self.end_backup();
                    }
                }
                Evt::Closed => {
                    self.read_only_again();
                    self.st.borrow_mut().connected = false;
                    self.clip_connection_changed();
                    self.update_connection_text();
                    self.log(journal::INFO, tr("Disconnected"));
                }
            }
        }
    }

    // ---------- quitting ----------

    /// Something is going on with the vehicle: a live connection, a backup,
    /// or a request waiting for its answer.
    fn busy(&self) -> bool {
        let st = self.st.borrow();
        (st.connected && !st.demo) || st.backup.is_some() || st.job || !st.pending.is_empty()
    }

    /// File > Exit. With a live session, ask first; then close the adapter
    /// cleanly before the application ends.
    fn request_quit(&self, confirmed: bool) {
        if !confirmed && self.busy() {
            self.ui().set_show_quit_confirm(true);
            return;
        }
        self.ui().set_show_quit_confirm(false);
        let live = self.st.borrow().connected;
        if live {
            self.close_connection();
            self.log(journal::INFO, tr("Disconnecting before quitting…"));
            later(600, |a| a.quit_when_idle(150));
        } else {
            let _ = slint::quit_event_loop();
        }
    }

    /// Close the adapter. A running job is asked to stop first: it ends what
    /// it started and only then is the connection closed.
    fn close_connection(&self) {
        if self.st.borrow().job {
            self.conn.stop_job();
        }
        self.conn.send(Cmd::Close);
    }

    /// Never leave in the middle of a write or with something switched on.
    fn quit_when_idle(&self, tries: u32) {
        if tries > 0 && self.st.borrow().job {
            later(100, move |a| a.quit_when_idle(tries - 1));
        } else {
            let _ = slint::quit_event_loop();
        }
    }

    // ---------- Backup browser ----------

    /// Is the open ECU shown from a backup?
    fn backup_view_open(&self) -> bool {
        let st = self.st.borrow();
        match (&st.backup_view, &st.open) {
            (Some(b), Some(o)) => st
                .entries
                .get(o.entry)
                .is_some_and(|e| e.href == b.meta.ecu_file),
            _ => false,
        }
    }

    /// Backups are looked up off the UI thread: the folder may sit in a
    /// cloud-synced Documents folder, where a read can wait for a download
    /// or for the system's folder access prompt.
    fn refresh_has_backups(&self) {
        std::thread::spawn(move || {
            let any = backup::any(&backup::backup_root())
                || config::old_backup_folder().is_some_and(|d| backup::any(&d));
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|a| a.ui().set_has_backups(any));
            });
        });
    }

    fn show_backup_browser(&self) {
        let root = backup::backup_root();
        let ui = self.ui();
        ui.set_backup_rows(ModelRc::new(VecModel::from(Vec::<BackupRow>::new())));
        ui.set_backup_row(-1);
        ui.set_backup_root(ss(root.display().to_string()));
        ui.set_backup_loading(true);
        ui.set_show_backup_browser(true);
        self.st.borrow_mut().backup_list.clear();
        std::thread::spawn(move || {
            let list = backup::list_all();
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|a| a.fill_backup_browser(list));
            });
        });
    }

    fn fill_backup_browser(&self, list: Vec<backup::Saved>) {
        let rows: Vec<BackupRow> = list
            .iter()
            .map(|b| BackupRow {
                title: ss(join_parts(&[
                    if b.meta.source == "demo" { "DEMO" } else { "" },
                    &b.meta.ecu,
                    &b.meta.version,
                ])),
                detail: ss(join_parts(&[
                    &b.meta.vehicle,
                    &b.meta.group,
                    &b.meta.started,
                ])),
                counts: ss(trf(
                    "{} of {} parameters, {} screens",
                    &[&b.summary.saved, &b.summary.readable, &b.summary.screens],
                )),
                folder: ss(b
                    .folder
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()),
            })
            .collect();
        let ui = self.ui();
        ui.set_backup_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_backup_row(if list.is_empty() { -1 } else { 0 });
        ui.set_backup_loading(false);
        ui.set_has_backups(!list.is_empty());
        self.st.borrow_mut().backup_list = list;
    }

    /// Open a backup from the list (index) or from a folder picked by hand.
    /// The file is read off the UI thread.
    fn open_backup(&self, folder: PathBuf) {
        self.ui().set_backup_loading(true);
        std::thread::spawn(move || {
            let r = backup::load(&folder);
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|a| {
                    a.ui().set_backup_loading(false);
                    a.open_backup_loaded(folder, r);
                });
            });
        });
    }

    fn open_backup_loaded(&self, folder: PathBuf, r: Result<backup::Loaded, String>) {
        let loaded = match r {
            Ok(l) => l,
            Err(e) => {
                self.log(
                    journal::ERROR,
                    trf("Cannot open backup {}: {}", &[&folder.display(), &e]),
                );
                return;
            }
        };
        let (entry, has_db) = {
            let st = self.st.borrow();
            (
                st.entries
                    .iter()
                    .position(|e| e.href == loaded.meta.ecu_file),
                st.db.is_some(),
            )
        };
        let Some(entry) = entry else {
            self.log(
                journal::ERROR,
                if has_db {
                    trf(
                        "The ECU file of this backup is not in the database: {}",
                        &[&loaded.meta.ecu_file],
                    )
                } else {
                    tr("Load the database (ecu.zip) first.")
                },
            );
            return;
        };
        // the backup is shown without the car: close any connection
        let was_connected = self.st.borrow().connected;
        if was_connected {
            self.close_connection();
        }
        let meta = loaded.meta.clone();
        {
            let mut st = self.st.borrow_mut();
            st.connected = false;
            st.demo = false;
            st.backup_view = Some(loaded);
        }
        self.journal
            .borrow_mut()
            .begin(&meta.ecu, &trf("Backup opened: {}", &[&folder.display()]));
        self.log(
            journal::INFO,
            trf(
                "{} – nothing is sent to a vehicle.",
                &[&join_parts(&[
                    &meta.vehicle,
                    &meta.ecu,
                    &meta.version,
                    &meta.started,
                ])],
            ),
        );
        let ui = self.ui();
        ui.set_backup_view(true);
        ui.set_show_backup_browser(false);
        ui.set_show_start(false);
        self.update_connection_text();
        self.open_ecu(entry);
    }

    fn close_backup_view(&self) {
        self.st.borrow_mut().backup_view = None;
        self.ui().set_backup_view(false);
        self.update_connection_text();
        let open = self.st.borrow().open.as_ref().map(|o| o.entry);
        if let Some(e) = open {
            self.open_ecu(e);
        }
        self.ui().set_show_start(true);
    }

    // ---------- Settings: backup and log folders ----------

    fn show_folder(&self) {
        let ui = self.ui();
        ui.set_data_folder(ss(config::data_folder().display().to_string()));
        ui.set_data_folder_default(self.st.borrow().settings.folder.is_none());
    }

    /// The one folder of ecu.zip, backups and logs. pick: ask for another one,
    /// else back to the default.
    fn choose_folder(&self, pick: bool) {
        let chosen = if pick {
            match rfd::FileDialog::new()
                .set_title(tr("Folder for ecu.zip, backups and logs"))
                .set_directory(config::data_folder())
                .pick_folder()
            {
                Some(p) => Some(p),
                None => return,
            }
        } else {
            None
        };
        {
            let mut st = self.st.borrow_mut();
            st.settings.folder = chosen;
            config::set_folders(st.settings.folder.clone(), st.settings.backup_dir.clone());
            st.settings.save();
        }
        let path = {
            let mut j = self.journal.borrow_mut();
            j.move_to_log_dir();
            j.path().map(|p| p.display().to_string())
        };
        self.ui().set_log_file(ss(path.unwrap_or_default()));
        let dir = config::data_folder();
        self.log(journal::OK, trf("Data folder: {}", &[&dir.display()]));
        self.refresh_has_backups();
        self.show_folder();
        if config::has_database(&dir) {
            self.load_database(&dir);
        }
    }

    // ---------- vehicle and its ECUs, kept between runs ----------

    fn vehicle_state(&self) -> VehicleState {
        let st = self.st.borrow();
        VehicleState {
            vehicle: st
                .vehicle
                .and_then(|i| st.catalog.vehicles.get(i))
                .map(|v| v.code.clone()),
            ecus: st.vecus.clone(),
        }
    }

    /// Remember the vehicle and its ECUs: for the next start, and with the
    /// connection profile in use.
    fn persist_vehicle(&self) {
        let vs = self.vehicle_state();
        let mut st = self.st.borrow_mut();
        let profile = st
            .settings
            .last_profile
            .and_then(|i| st.settings.profiles.get(i))
            .map(|p| p.name.clone());
        if let Some(name) = profile {
            st.settings.profile_vehicles.insert(name, vs.clone());
        }
        st.settings.last_vehicle = vs;
        st.settings.save();
    }

    /// Put back a saved vehicle and its ECU list.
    fn apply_vehicle_state(&self, vs: &VehicleState) {
        {
            let mut st = self.st.borrow_mut();
            st.vehicle = vs
                .vehicle
                .as_ref()
                .and_then(|c| st.catalog.vehicles.iter().position(|v| &v.code == c));
            st.vecus = vs.ecus.clone();
            st.group_filter = None;
        }
        if vs.vehicle.is_some() || !vs.ecus.is_empty() {
            self.refresh_all();
            self.log(
                journal::INFO,
                trf(
                    "Vehicle restored: {} with {} ECUs",
                    &[&self.ui().get_vehicle_name(), &vs.ecus.len()],
                ),
            );
        }
    }

    // ---------- demo ----------

    /// Demo mode (or no adapter at all): nothing can reach a vehicle.
    fn demo_session(&self) -> bool {
        let st = self.st.borrow();
        st.demo || !st.connected
    }

    /// A write in demo mode: simulated, remembered, sometimes refused.
    fn demo_write(&self, name: &str, stream: &str, inputs: &[(String, String)]) {
        self.log(
            journal::SENT,
            format!("  → {name}  {stream}  ({})", tr("demo write, simulated")),
        );
        let result = {
            let mut st = self.st.borrow_mut();
            let st = &mut *st;
            let Some(o) = st.open.as_ref() else { return };
            let href = &st.entries[o.entry].href;
            st.demo_ecu.write(href, &o.file, stream, inputs)
        };
        match result {
            Ok(reply) => {
                self.log(journal::OK, format!("  ← {reply}  ({})", tr("simulated")));
                for (k, v) in inputs {
                    self.log(journal::OK, trf("  ✓ {} written: {} (demo)", &[k, v]));
                }
                // read back what the screen shows
                let reads: Vec<String> = {
                    let st = self.st.borrow();
                    let o = st.open.as_ref().unwrap();
                    o.file
                        .requests
                        .iter()
                        .filter(|r| r.sendbyte_dataitems.is_empty())
                        .filter(|r| inputs.iter().any(|(k, _)| r.dataitems.contains_key(k)))
                        .map(|r| r.name.clone())
                        .collect()
                };
                let mut st = self.st.borrow_mut();
                let href = st
                    .open
                    .as_ref()
                    .map(|o| st.entries[o.entry].href.clone())
                    .unwrap_or_default();
                let mut fresh = Vec::new();
                if let Some(o) = st.open.as_ref() {
                    for r in &reads {
                        if let Some(req) = o.file.request(r) {
                            let reply = st.demo_ecu.reply(&href, &o.file, req);
                            if let Ok(v) = o.file.decode_reply(req, &reply) {
                                fresh.push((r.clone(), v));
                            }
                        }
                    }
                }
                if let Some(o) = st.open.as_mut() {
                    o.values.extend(fresh);
                }
            }
            Err((code, reply)) => self.log(
                journal::ERROR,
                format!(
                    "  ← {reply}  ✗ {} {code:02X} {} ({})",
                    tr("refused:"),
                    ddt_transport::nrc::describe(code).unwrap_or(""),
                    tr("simulated")
                ),
            ),
        }
    }

    // ---------- ECU backup ----------

    fn start_backup(&self) {
        let ui = self.ui();
        let (connected, has_ecu, running) = {
            let st = self.st.borrow();
            (st.connected, st.open.is_some(), st.backup.is_some())
        };
        if running {
            ui.set_show_backup(true);
            return;
        }
        if !has_ecu {
            self.log(
                journal::ERROR,
                tr("Open an ECU first, then start the backup."),
            );
            return;
        }
        if !connected {
            self.log(
                journal::ERROR,
                tr("Connect to the vehicle (or start demo mode) before a backup."),
            );
            ui.set_show_start(true);
            return;
        }
        let plan = {
            let st = self.st.borrow();
            backup::plan(&st.open.as_ref().unwrap().file)
        };
        let n = plan.reads.len();
        self.begin(trf(
            "ECU backup (read-only): {} read requests, {} left out",
            &[&n, &plan.skipped.len()],
        ));
        self.st.borrow_mut().backup = Some(BackupRun {
            plan,
            next: 0,
            results: Vec::new(),
            started: chrono::Local::now(),
            stop: false,
            waiting: false,
        });
        self.st.borrow_mut().backup_feed.clear();
        ui.set_backup_report(ss(""));
        ui.set_backup_path(ss(""));
        ui.set_backup_progress(0.0);
        ui.set_backup_running(true);
        ui.set_backup_status(ss(trf("Reading {} requests…", &[&n])));
        ui.set_show_backup(true);
        self.backup_next();
    }

    /// Send the next read of the backup (demo: answer it at once).
    fn backup_next(&self) {
        let live = self.live();
        let step = {
            let mut st = self.st.borrow_mut();
            let Some(b) = st.backup.as_mut() else { return };
            if b.stop || b.next >= b.plan.reads.len() {
                None
            } else {
                let p = b.plan.reads[b.next].clone();
                b.next += 1;
                b.waiting = true;
                Some((p, b.next, b.plan.reads.len()))
            }
        };
        let Some((p, i, n)) = step else {
            self.finish_backup();
            return;
        };
        let ui = self.ui();
        ui.set_backup_progress(i as f32 / n.max(1) as f32 * 0.9);
        ui.set_backup_status(ss(trf("Reading {}/{}: {}", &[&i, &n, &p.request])));
        self.backup_feed(format!("→ {}  [{}]", p.request, p.sent));
        // the plan only holds reads; check each request once more
        if !backup::allowed(&p.sent) {
            self.backup_reply(
                &p.request,
                Err(SessionError::Blocked {
                    service: ddt_transport::parse_hex(&p.sent)
                        .and_then(|b| b.first().copied())
                        .unwrap_or(0),
                }),
            );
            return;
        }
        if live {
            let Some(bytes) = ddt_transport::parse_hex(&p.sent) else {
                self.backup_reply(&p.request, Err(SessionError::Malformed));
                return;
            };
            let mut st = self.st.borrow_mut();
            st.next_tag += 1;
            let tag = st.next_tag;
            st.pending.insert(
                tag,
                Pending {
                    request: p.request.clone(),
                    manual: false,
                    backup: true,
                },
            );
            drop(st);
            self.conn.send(Cmd::Request {
                tag,
                bytes,
                confirmed: false,
            });
            return;
        }
        // demo: the default reply of the database
        let reply = {
            let st = self.st.borrow();
            st.open
                .as_ref()
                .and_then(|o| {
                    let href = &st.entries[o.entry].href;
                    o.file
                        .request(&p.request)
                        .map(|r| st.demo_ecu.reply(href, &o.file, r))
                })
                .unwrap_or_default()
        };
        self.log(journal::SENT, format!("  → {}  {}", p.request, p.sent));
        let bytes = ddt_transport::parse_hex(&reply).unwrap_or_default();
        self.record_backup(&p.request, Ok(bytes), true);
        // next one on the next tick, so the window keeps drawing
        later(15, |a| a.backup_next());
    }

    /// Show the newest backup lines in the dialog.
    fn backup_feed(&self, line: String) {
        let text = {
            let mut st = self.st.borrow_mut();
            st.backup_feed.push_back(line);
            while st.backup_feed.len() > 16 {
                st.backup_feed.pop_front();
            }
            st.backup_feed
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        };
        self.ui().set_backup_report(ss(text));
    }

    /// A reply for the backup came from the adapter.
    fn backup_reply(&self, request: &str, result: Result<Vec<u8>, SessionError>) {
        self.record_backup(request, result, false);
        self.backup_next();
    }

    fn record_backup(&self, request: &str, result: Result<Vec<u8>, SessionError>, demo: bool) {
        let mut st = self.st.borrow_mut();
        let Some(sent) = st.backup.as_ref().and_then(|b| {
            b.plan
                .reads
                .iter()
                .find(|p| p.request == request)
                .map(|p| p.sent.clone())
        }) else {
            return;
        };
        let mut r = backup::ReadResult {
            request: request.to_string(),
            sent,
            reply: None,
            ok: false,
            status: String::new(),
            values: BTreeMap::new(),
        };
        let mut line = None;
        match result {
            Ok(bytes) if bytes.first() == Some(&0x7F) => {
                let code = bytes.get(2).copied().unwrap_or(0);
                r.reply = Some(ddt_transport::hex_spaced(&bytes));
                r.status = format!(
                    "NRC {code:02X} {}",
                    ddt_transport::nrc::describe(code).unwrap_or("")
                )
                .trim()
                .to_string();
                line = Some((journal::ERROR, format!("  ✗ {request}: {}", r.status)));
            }
            Ok(bytes) if bytes.is_empty() => {
                r.status = "no reply".into();
                line = Some((journal::ERROR, format!("  ✗ {request}: no reply")));
            }
            Ok(bytes) => {
                let hex = ddt_transport::hex_spaced(&bytes);
                r.reply = Some(hex.clone());
                if let Some(o) = st.open.as_mut() {
                    if let Some(req) = o.file.request(request) {
                        match o.file.decode_reply(req, &hex) {
                            Ok(v) => {
                                r.ok = true;
                                r.status = "OK".into();
                                r.values = v.clone();
                                o.values.insert(request.to_string(), v);
                            }
                            Err(e) => r.status = format!("decode: {e}"),
                        }
                    }
                }
                if demo {
                    line = Some((journal::OK, format!("  ← {hex}  ({})", tr("simulated"))));
                }
            }
            Err(e) => {
                r.status = e.to_string();
                line = Some((journal::ERROR, format!("  ✗ {request}: {e}")));
            }
        }
        if let Some(o) = st.open.as_mut() {
            o.mark(request, r.ok);
        }
        let feed = if r.ok {
            format!(
                "   ✓ {} {}",
                r.values.values().filter(|v| v.is_some()).count(),
                tr("values")
            )
        } else {
            format!("   ✗ {}", r.status)
        };
        if let Some(b) = st.backup.as_mut() {
            b.results.push(r);
            b.waiting = false;
        }
        drop(st);
        self.backup_feed(feed);
        if let Some((lvl, text)) = line {
            self.log(lvl, text);
        }
    }

    fn stop_backup(&self) {
        self.log(journal::INFO, tr("Backup stopped by the user"));
        self.end_backup();
    }

    /// Finish the backup with what has been read, once the last reply is in.
    fn end_backup(&self) {
        if let Some(b) = self.st.borrow_mut().backup.as_mut() {
            b.stop = true;
        }
        let waiting = self.st.borrow().backup.as_ref().is_some_and(|b| b.waiting);
        if !waiting {
            self.finish_backup();
        }
    }

    /// Facts about the open ECU for a backup.
    fn backup_meta(
        st: &State,
        o: &OpenEcu,
        started: &chrono::DateTime<chrono::Local>,
        finished: &chrono::DateTime<chrono::Local>,
    ) -> backup::Meta {
        let e = &st.entries[o.entry];
        let vehicle = st
            .vehicle
            .and_then(|i| st.catalog.vehicles.get(i))
            .map(|v| v.label())
            .unwrap_or_default();
        let group = if e.group.is_empty() {
            st.catalog.group_name(&e.addr).unwrap_or("").to_string()
        } else {
            e.group.clone()
        };
        // version: what the scan found for this ECU, else its only identification
        let version = st
            .vecus
            .iter()
            .find(|v| v.href.as_deref() == Some(e.href.as_str()) && !v.detail.is_empty())
            .map(|v| v.detail.clone())
            .or_else(|| match e.idents.as_slice() {
                [one] => Some(one.version.clone()),
                _ => None,
            })
            .unwrap_or_default();
        backup::Meta {
            vehicle,
            group,
            ecu: e.name.clone(),
            version,
            ecu_file: e.href.clone(),
            address: e.addr.clone(),
            protocol: proto_name(e.protocol).to_string(),
            adapter: if st.demo {
                "demo".into()
            } else {
                format!("{} {}", st.profile.kind.label(), st.profile.port)
            },
            voltage: if st.demo {
                Some(demo::VOLTAGE)
            } else {
                st.voltage
            }
            .map(|v| (f64::from(v) * 10.0).round() / 10.0),
            source: if st.demo {
                "demo (database default replies)"
            } else {
                "vehicle"
            }
            .into(),
            started: started.format("%Y-%m-%d %H:%M:%S").to_string(),
            finished: finished.format("%Y-%m-%d %H:%M:%S").to_string(),
            application: format!("DDT-Next {}", update::VERSION),
        }
    }

    /// Write the files, draw every screen and show the report.
    fn finish_backup(&self) {
        let Some(run) = self.st.borrow_mut().backup.take() else {
            return;
        };
        let ui = self.ui();
        ui.set_backup_progress(0.92);
        ui.set_backup_status(ss(tr("Saving screens and report…")));
        let finished = chrono::Local::now();
        let (meta, folder, mut rep, shots) = {
            let st = self.st.borrow();
            let o = st.open.as_ref().unwrap();
            let e = &st.entries[o.entry];
            let meta = Self::backup_meta(&st, o, &run.started, &finished);
            let (vehicle, version) = (meta.vehicle.clone(), meta.version.clone());
            let group = meta.group.clone();
            let mut parts: Vec<&str> = Vec::new();
            if st.demo {
                parts.push("DEMO");
            }
            parts.extend([
                vehicle.as_str(),
                group.as_str(),
                e.name.as_str(),
                version.as_str(),
            ]);
            let folder = backup::backup_root().join(backup::folder_name(&parts, &run.started));
            let rep = backup::summarize(&o.file, &run.plan, &run.results);
            // screen pictures: every screen with the values read
            let empty = HashMap::new();
            let title_base = [vehicle.as_str(), e.name.as_str()]
                .iter()
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" · ");
            let when = run.started.format("%Y-%m-%d %H:%M:%S").to_string();
            let mut shots = Vec::new();
            let order: Vec<usize> = {
                // category order, like the navigation
                let mut v = Vec::new();
                for (_, names) in &o.layout.categories {
                    for n in names {
                        if let Some(i) = o.layout.screens.iter().position(|s| &s.name == n) {
                            if !v.contains(&i) {
                                v.push(i);
                            }
                        }
                    }
                }
                for i in 0..o.layout.screens.len() {
                    if !v.contains(&i) {
                        v.push(i);
                    }
                }
                v
            };
            for (n, si) in order.into_iter().enumerate() {
                let (items, _, w, h, bg) =
                    Self::screen_items(o, st.db.as_ref(), si, &empty, &st.names);
                let name = &o.layout.screens[si].name;
                let title = format!("{title_base} · {name} · {when}");
                let svg = shot::screen_svg(&items, w, h, bg, &title);
                shots.push((format!("{:02}_{}", n + 1, backup::clean(name)), svg));
            }
            (meta, folder, rep, shots)
        };
        let total = shots.len();
        self.backup_feed(trf("Saving {} screen pictures…", &[&total]));
        // pictures and files on a worker thread: the window stays responsive
        let plan = run.plan;
        let results = run.results;
        std::thread::spawn(move || {
            let shots_dir = folder.join("screens");
            let _ = std::fs::create_dir_all(&shots_dir);
            for (i, (file, svg)) in shots.into_iter().enumerate() {
                // the vector picture (sharp at any zoom) and one long PNG
                let res = std::fs::write(shots_dir.join(format!("{file}.svg")), &svg)
                    .map_err(|e| e.to_string())
                    .and_then(|_| shot::svg_to_png(&svg))
                    .and_then(|png| {
                        std::fs::write(shots_dir.join(format!("{file}.png")), png)
                            .map_err(|e| e.to_string())
                    });
                match &res {
                    Ok(()) => rep.summary.screens += 1,
                    Err(_) => rep.summary.screens_failed += 1,
                }
                let _ = slint::invoke_from_event_loop(move || {
                    with_app(|a| a.backup_picture(i + 1, total, &file, res))
                });
            }
            let res = backup::write_files(&folder, &meta, &rep, &plan, &results)
                .map_err(|e| e.to_string());
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|a| a.backup_written(folder, rep.summary, res))
            });
        });
    }

    fn backup_picture(&self, i: usize, n: usize, file: &str, res: Result<(), String>) {
        let ui = self.ui();
        ui.set_backup_progress(0.9 + 0.09 * i as f32 / n.max(1) as f32);
        ui.set_backup_status(ss(trf("Screen picture {}/{}: {}", &[&i, &n, &file])));
        match res {
            Ok(()) => self.backup_feed(format!("🖼 {file}.png")),
            Err(e) => {
                self.backup_feed(format!("✗ {file}: {e}"));
                self.log(journal::ERROR, format!("{file}: {e}"));
            }
        }
    }

    fn backup_written(&self, folder: PathBuf, s: backup::Summary, res: Result<String, String>) {
        self.refresh_has_backups();
        let ui = self.ui();
        match res {
            Ok(text) => {
                self.log(
                    journal::OK,
                    trf(
                        "Backup saved: {} of {} readable parameters, {} could not be saved, {} screens → {}",
                        &[&s.saved, &s.readable, &s.failed, &s.screens, &folder.display()],
                    ),
                );
                ui.set_backup_status(ss(trf(
                    "Done: {} of {} parameters saved ({} readable, {} could not be saved), {} screen pictures.",
                    &[&s.saved, &s.parameters, &s.readable, &s.failed, &s.screens],
                )));
                ui.set_backup_report(ss(text));
                ui.set_backup_path(ss(folder.display().to_string()));
                self.st.borrow_mut().backup_dir = Some(folder);
                if s.saved > 0 {
                    self.settle_backup();
                    let waits = self.st.borrow().waiting.is_some();
                    ui.set_backup_then_send(waits);
                }
            }
            Err(e) => {
                self.log(
                    journal::ERROR,
                    trf("Backup could not be written: {}", &[&e]),
                );
                ui.set_backup_status(ss(trf("Backup could not be written: {}", &[&e])));
            }
        }
        ui.set_backup_progress(1.0);
        ui.set_backup_running(false);
        self.render_screen();
    }

    fn open_backup_folder(&self) {
        let dir = {
            let st = self.st.borrow();
            st.backup_view
                .as_ref()
                .map(|b| b.folder.clone())
                .or_else(|| st.backup_dir.clone())
                .unwrap_or_else(backup::backup_root)
        };
        let _ = std::fs::create_dir_all(&dir);
        open_path(&dir);
    }

    // ---------- requests tab ----------

    fn refresh_requests(&self) {
        let ui = self.ui();
        let q = ui.get_request_filter().to_lowercase();
        let mut st = self.st.borrow_mut();
        let Some(o) = st.open.as_mut() else { return };
        let mut view = Vec::new();
        let mut rows = Vec::new();
        for (i, r) in o.file.requests.iter().enumerate() {
            if !q.is_empty()
                && !r.name.to_lowercase().contains(&q)
                && !r.sentbytes.to_lowercase().contains(&q)
            {
                continue;
            }
            rows.push(RequestRow {
                name: ss(&r.name),
                sent: ss(spaced_hex(&r.sentbytes)),
                reply: ss(spaced_hex(&r.replybytes)),
                manual: r.manualsend,
                inputs: r.sendbyte_dataitems.len() as i32,
                outputs: r.dataitems.len() as i32,
                safe: SafetyPolicy::is_read_hex(&r.sentbytes),
                index: i as i32,
            });
            view.push(i);
        }
        o.request_view = view;
        ui.set_requests(ModelRc::new(VecModel::from(rows)));
        drop(st);
        self.refresh_request_detail();
    }

    fn refresh_request_detail(&self) {
        let ui = self.ui();
        let st = self.st.borrow();
        let Some(o) = st.open.as_ref() else { return };
        let sel = ui.get_selected_request();
        let Some(req): Option<&EcuRequest> = (sel >= 0)
            .then(|| o.file.requests.get(sel as usize))
            .flatten()
        else {
            ui.set_request_info(ModelRc::new(VecModel::from(Vec::<KeyValue>::new())));
            ui.set_request_items(ModelRc::new(VecModel::from(Vec::<ItemRow>::new())));
            return;
        };
        let kv = |k: String, v: String| KeyValue {
            key: ss(k),
            value: ss(v),
        };
        let verdict = match st.policy.check(&req.sentbytes) {
            SafetyVerdict::Allowed => tr("allowed"),
            SafetyVerdict::Blocked { .. } => tr("blocked in read-only mode (writes to the ECU)"),
            SafetyVerdict::Malformed => tr("not a valid request"),
        };
        let mut info = vec![
            kv(tr("Name"), req.name.clone()),
            kv(tr("Sent bytes"), spaced_hex(&req.sentbytes)),
            kv(tr("Default reply"), spaced_hex(&req.replybytes)),
            kv(tr("Min. reply bytes"), req.minbytes.to_string()),
            kv(tr("Safety"), verdict),
        ];
        if !req.sendbyte_dataitems.is_empty() {
            info.push(kv(
                tr("Inputs"),
                req.sendbyte_dataitems
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        if !req.deny_sds.is_empty() {
            info.push(kv(tr("Denied sessions"), req.deny_sds.join(", ")));
        }
        let items: Vec<ItemRow> = if req.sendbyte_dataitems.is_empty() {
            Self::reply_rows(o, req, &st.names)
        } else {
            Self::input_rows(o, req, &st.names)
        };
        ui.set_request_info(ModelRc::new(VecModel::from(info)));
        ui.set_request_items(ModelRc::new(VecModel::from(items)));
    }

    /// Data items of a read request's reply.
    fn reply_rows(o: &OpenEcu, req: &EcuRequest, names: &names::NamesState) -> Vec<ItemRow> {
        let vals = o.values.get(&req.name);
        req.dataitems
            .iter()
            .map(|(k, di)| {
                let bits = o.file.data.get(k).map(|d| d.bitscount).unwrap_or(0);
                let unit = o
                    .file
                    .data
                    .get(k)
                    .map(|d| d.unit.clone())
                    .unwrap_or_default();
                let v = vals
                    .and_then(|m| m.get(k).cloned().flatten())
                    .unwrap_or_else(|| "—".into());
                ItemRow {
                    name: ss(k),
                    value: ss(if unit.is_empty() {
                        v
                    } else {
                        format!("{v} {unit}")
                    }),
                    detail: ss(trf(
                        "byte {}, bit {}, {} bits",
                        &[&di.firstbyte, &di.bitoffset, &bits],
                    )),
                    also: ss(names.also(k)),
                    ..Default::default()
                }
            })
            .collect()
    }

    /// The value of a parameter as last read from the ECU (any request).
    fn read_value(o: &OpenEcu, data: &str) -> Option<String> {
        o.values
            .iter()
            .filter(|(r, _)| !o.failed.contains(*r))
            .find_map(|(_, m)| m.get(data).cloned().flatten())
    }

    /// What a write request would send for `data` if left alone: the value
    /// read from the ECU, else the database default in its template.
    fn current_input(o: &OpenEcu, req: &EcuRequest, data: &str) -> String {
        Self::read_value(o, data)
            .or_else(|| {
                let d = o.file.data.get(data)?;
                let item = req.sendbyte_dataitems.get(data)?;
                d.display_value(&spaced_hex(&req.sentbytes), item, o.file.endian())
            })
            .unwrap_or_default()
    }

    /// Editable rows for the inputs of a write request.
    fn input_rows(o: &OpenEcu, req: &EcuRequest, names: &names::NamesState) -> Vec<ItemRow> {
        req.sendbyte_dataitems
            .iter()
            .map(|(k, di)| {
                let d = o.file.data.get(k);
                let bits = d.map(|d| d.bitscount).unwrap_or(0);
                let unit = d.map(|d| d.unit.clone()).unwrap_or_default();
                let mut options: Vec<SharedString> = Vec::new();
                if let Some(d) = d {
                    let mut labels: Vec<&str> = d.lists.iter().map(|(_, v)| v.as_str()).collect();
                    labels.sort_unstable();
                    labels.dedup();
                    options = labels.into_iter().map(ss).collect();
                }
                let read = Self::current_input(o, req, k);
                let value = o.inputs.get(k).cloned().unwrap_or_else(|| read.clone());
                let mut detail = trf(
                    "byte {}, bit {}, {} bits",
                    &[&di.firstbyte, &di.bitoffset, &bits],
                );
                if !unit.is_empty() {
                    detail.push_str(&format!(", {unit}"));
                }
                ItemRow {
                    name: ss(k),
                    changed: value != read,
                    value: ss(value),
                    detail: ss(detail),
                    editable: true,
                    also: ss(names.also(k)),
                    options: ModelRc::new(VecModel::from(options)),
                    read: ss(if read.is_empty() { "—".into() } else { read }),
                }
            })
            .collect()
    }

    /// A value was edited on the Requests tab.
    fn request_input_changed(&self, row: usize, value: String) {
        let changed = {
            let mut st = self.st.borrow_mut();
            let sel = self.ui().get_selected_request();
            let Some(o) = st.open.as_mut() else { return };
            let Some(req) = (sel >= 0)
                .then(|| o.file.requests.get(sel as usize))
                .flatten()
            else {
                return;
            };
            let Some(key) = req.sendbyte_dataitems.keys().nth(row).cloned() else {
                return;
            };
            let read = Self::current_input(o, req, &key);
            o.inputs.insert(key, value.clone());
            value != read
        };
        let model = self.ui().get_request_items();
        if let Some(mut r) = model.row_data(row) {
            if r.changed != changed || r.value != value.as_str() {
                r.changed = changed;
                r.value = ss(&value);
                model.set_row_data(row, r);
            }
        }
    }

    /// Inputs for a manual request: the edited values, the others as read
    /// earlier, and what changes.
    fn request_inputs(&self, index: usize) -> (Vec<Input>, Vec<Input>, Vec<String>) {
        let (mut typed, mut known, mut changes) = (Vec::new(), Vec::new(), Vec::new());
        let st = self.st.borrow();
        let Some(o) = st.open.as_ref() else {
            return (typed, known, changes);
        };
        let Some(req) = o.file.requests.get(index) else {
            return (typed, known, changes);
        };
        for k in req.sendbyte_dataitems.keys() {
            let read = Self::current_input(o, req, k);
            match o.inputs.get(k) {
                Some(v) => {
                    if v != &read {
                        changes.push(format!("{k}: {read} → {v}"));
                    }
                    if !v.is_empty() {
                        typed.push((k.clone(), v.clone()));
                    }
                }
                None => known.extend(Self::read_value(o, k).map(|v| (k.clone(), v))),
            }
        }
        (typed, known, changes)
    }

    // ---------- data tab ----------

    fn refresh_data(&self) {
        let ui = self.ui();
        let q = ui.get_data_filter().to_lowercase();
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let Some(o) = st.open.as_mut() else { return };
        let mut rows = Vec::new();
        let mut view = Vec::new();
        for (name, d) in &o.file.data {
            let also = st.names.value(name).map_or("", |n| n.label.as_str());
            if !q.is_empty()
                && !name.to_lowercase().contains(&q)
                && !d.comment.to_lowercase().contains(&q)
                && !also.to_lowercase().contains(&q)
            {
                continue;
            }
            let kind = if d.bytesascii {
                "ASCII"
            } else if !d.lists.is_empty() {
                "LIST"
            } else if d.scaled {
                "SCALED"
            } else {
                "HEX"
            };
            let detail = if d.scaled {
                format!(
                    "{} bits · x×{} {:+} / {}",
                    d.bitscount, d.step, d.offset, d.divideby
                )
            } else if !d.lists.is_empty() {
                trf("{} bits · {} values", &[&d.bitscount, &d.lists.len()])
            } else {
                format!("{} bits", d.bitscount)
            };
            rows.push(DataRow {
                name: ss(name),
                kind: ss(kind),
                detail: ss(detail),
                unit: ss(&d.unit),
                comment: ss(&d.comment),
                also: ss(also),
                index: view.len() as i32,
            });
            view.push(name.clone());
        }
        o.data_view = view;
        ui.set_data_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_selected_data(-1);
        ui.set_data_info(ModelRc::new(VecModel::from(Vec::<KeyValue>::new())));
    }

    fn data_selected(&self, index: usize) {
        let ui = self.ui();
        let st = self.st.borrow();
        let Some(o) = st.open.as_ref() else { return };
        let Some(name) = o.data_view.get(index) else {
            return;
        };
        let Some(d) = o.file.data.get(name) else {
            return;
        };
        let kv = |k: String, v: String| KeyValue {
            key: ss(k),
            value: ss(v),
        };
        let yes = |b: bool| if b { tr("yes") } else { tr("no") };
        let mut rows = vec![
            kv(tr("Name"), name.clone()),
            kv(
                tr("Bits / bytes"),
                format!("{} / {}", d.bitscount, d.bytescount),
            ),
            kv(tr("Scaled"), yes(d.scaled)),
            kv(tr("Signed"), yes(d.signed)),
            kv(tr("ASCII"), yes(d.bytesascii)),
        ];
        if d.scaled {
            rows.push(kv(
                tr("Formula"),
                format!("(x × {} {:+}) / {}", d.step, d.offset, d.divideby),
            ));
            if !d.format.is_empty() {
                rows.push(kv(tr("Format"), d.format.clone()));
            }
        }
        if !d.unit.is_empty() {
            rows.push(kv(tr("Unit"), d.unit.clone()));
        }
        if !d.comment.trim().is_empty() {
            rows.push(kv(tr("Comment"), d.comment.trim().to_string()));
        }
        if !d.description.trim().is_empty() {
            rows.push(kv(tr("Description"), d.description.trim().to_string()));
        }
        let used: Vec<String> = o
            .file
            .requests
            .iter()
            .filter(|r| r.dataitems.contains_key(name) || r.sendbyte_dataitems.contains_key(name))
            .map(|r| r.name.clone())
            .collect();
        rows.push(kv(tr("Used by"), used.join("\n")));
        if !d.lists.is_empty() {
            rows.push(kv(tr("Values"), String::new()));
            for (k, v) in &d.lists {
                rows.push(kv(format!("  {k} (0x{k:X})"), v.clone()));
            }
        }
        drop(st);
        ui.set_selected_data(index as i32);
        ui.set_data_info(ModelRc::new(VecModel::from(rows)));
    }
}

/// CRC-16/X-25 of the VIN, byte-swapped like DDT4All's `vin_crc` plugin.
/// Open a folder in Finder / Explorer / the file manager.
fn open_path(dir: &Path) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(dir).spawn();
}

/// Names of the known project codes, based on DDT4All's `projects.json`.
const VEHICLE_NAMES: &[u8] = include_bytes!("../resources/vehicle_names.json");

/// The project codes of a database entry, without placeholders ("#TEXT").
fn project_codes(projects: &[String]) -> impl Iterator<Item = &str> {
    projects
        .iter()
        .map(String::as_str)
        .filter(|p| ddt_core::vehicles::is_project_code(p))
}

/// Under this the car's battery is weak: writing gets risky.
fn low_voltage(v: f32) -> bool {
    v < 12.0
}

fn vin_crc(vin: &str) -> String {
    let mut crc: u16 = 0xFFFF;
    for b in vin.trim().to_uppercase().bytes() {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    let crc = !crc;
    format!("{:02X}{:02X}", crc & 0xFF, crc >> 8)
}

#[cfg(test)]
mod tests {
    use super::{VehicleCatalog, VEHICLE_NAMES};

    #[test]
    fn built_in_names_fill_the_gaps() {
        let vehicle = |code: &str| ddt_core::vehicles::Vehicle {
            name: code.to_string(),
            code: code.to_string(),
        };
        let mut c = VehicleCatalog {
            vehicles: ["XJA", "XHN", "X0"].map(vehicle).into(),
            ..Default::default()
        };
        // the user's own list comes first
        c.apply_names(br#"{"vehicles":[{"code":"XHN","name":"My Car"}]}"#);
        assert_eq!(c.apply_names(VEHICLE_NAMES), 1);
        let labels: Vec<String> = c.vehicles.iter().map(|v| v.label()).collect();
        assert_eq!(labels, ["Renault Clio V / XJA", "My Car / XHN", "X0"]);
        assert!(c.vehicles[0].matches("clio 5"));
    }

    #[test]
    fn vin_crc_matches_ddt4all() {
        // CRC-16/X-25 check value 0x906E, byte-swapped like the Python plugin
        assert_eq!(super::vin_crc("123456789"), "6E90");
        assert_eq!(super::vin_crc("VF1BG0F0638123456"), "F8E1");
    }
}

/// Run `f` on the app (UI thread only).
fn with_app(f: impl FnOnce(&App)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        f(&app);
    }
}

/// Run `f` on the app, from another thread.
fn post(f: impl FnOnce(&App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

/// Run `f` on the app after `ms` milliseconds.
fn later(ms: u64, f: impl FnOnce(&App) + 'static) {
    slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || with_app(f));
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // started by itself to run the driver of a J2534 interface
    if let Some(dll) = ddt_transport::j2534::host_requested() {
        ddt_transport::j2534::run_host(&dll);
        return Ok(());
    }
    let ui = AppWindow::new()?;
    let settings = config::Settings::load();
    config::set_folders(settings.folder.clone(), settings.backup_dir.clone());
    Theme::get(&ui).set_dark(settings.dark);
    ui.set_app_version(ss(update::VERSION));
    if let Some(f) = settings.text_scale {
        Theme::get(&ui).set_text_scale(f.clamp(0.8, 2.0));
    }
    if let Some(w) = settings.side_width {
        ui.set_side_wanted(w.clamp(280.0, 900.0));
    }
    if let Some(h) = settings.log_height {
        ui.set_log_height(h.clamp(80.0, 900.0));
    }
    ui.invoke_apply_theme();

    // language: saved choice, else the system's
    let lang_index = settings
        .language
        .as_deref()
        .and_then(|c| i18n::LANGUAGES.iter().position(|(code, _)| *code == c))
        .unwrap_or_else(|| {
            sys_locale::get_locale()
                .map(|l| i18n::index_for_locale(&l))
                .unwrap_or(0)
        });
    i18n::set_language(lang_index);
    ui.set_language_index(lang_index as i32);

    let catalog =
        VehicleCatalog::from_json(include_bytes!("../resources/vehicles.json")).unwrap_or_default();
    let journal = Journal::open();
    ui.set_log(ModelRc::from(journal.model.clone()));
    ui.set_log_file(ss(journal
        .path()
        .map(|p| p.display().to_string())
        .unwrap_or_default()));
    let conn = Conn::spawn(
        catalog.dnat.clone(),
        catalog.snat.clone(),
        std::sync::Arc::new(|| {
            let _ = slint::invoke_from_event_loop(|| {
                APP.with(|a| {
                    if let Some(app) = a.borrow().as_ref() {
                        app.pump();
                    }
                })
            });
        }),
    );

    let app = Rc::new(App {
        ui: ui.as_weak(),
        st: RefCell::new(State {
            db: None,
            data_dir: None,
            catalog,
            vehicle: None,
            picker_brand: None,
            zip_seen: None,
            zip_tried: false,
            names_used: Vec::new(),
            names_seen: Vec::new(),
            entries: Vec::new(),
            open: None,
            policy: SafetyPolicy::read_only(),
            settings,
            group_filter: None,
            vecus: Vec::new(),
            connected: false,
            demo: true,
            profile: AdapterProfile::demo(),
            ports: Vec::new(),
            all_ports: Vec::new(),
            listing_ports: false,
            ble_devices: Vec::new(),
            j2534_drivers: Vec::new(),
            pending: HashMap::new(),
            next_tag: 0,
            scanning: false,
            scan_started: None,
            backup: None,
            demo_ecu: demo::DemoEcu::default(),
            backup_view: None,
            backup_list: Vec::new(),
            backup_dir: None,
            adapter_name: String::new(),
            adapter_version: String::new(),
            adapter_link: String::new(),
            voltage: None,
            voltage_misses: 0,
            update: None,
            diagnostics: None,
            waiting: None,
            backup_settled: HashSet::new(),
            backup_feed: Default::default(),
            job: false,
            dtcs: Vec::new(),
            restore: Default::default(),
            clip: Default::default(),
            library: Default::default(),
            names: Default::default(),
        }),
        journal: RefCell::new(journal),
        conn,
    });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    app.begin(tr("DDT-Next started"));
    app.refresh_adapters();
    let last = {
        let st = app.st.borrow();
        st.settings
            .last_profile
            .and_then(|i| st.settings.profiles.get(i).cloned())
    };
    match last {
        Some(p) => {
            let i = app.st.borrow().settings.last_profile.unwrap_or(0);
            ui.set_profile_index(i as i32);
            app.show_profile(&p);
        }
        None => app.refresh_ports(),
    }
    app.update_connection_text();

    // ---- callbacks ----
    ui.on_open_data_folder(|| {
        let dir = config::data_folder();
        let _ = std::fs::create_dir_all(&dir);
        open_path(&dir);
    });
    let a = app.clone();
    ui.on_vehicle_selected(move |i| {
        {
            let mut st = a.st.borrow_mut();
            st.vehicle = Some(i as usize);
            st.group_filter = None;
        }
        a.refresh_all();
        a.persist_vehicle();
    });
    let a = app.clone();
    ui.on_vehicle_search(move |q| a.filter_vehicles(&q));
    let a = app.clone();
    ui.on_vehicle_brand_selected(move |i| a.pick_brand(usize::try_from(i).ok()));
    let a = app.clone();
    ui.on_vehicle_all(move || {
        a.st.borrow_mut().vehicle = None;
        a.refresh_all();
        a.persist_vehicle();
    });
    let a = app.clone();
    ui.on_ecu_filter_changed(move |_| a.refresh_ecu_list());
    let a = app.clone();
    ui.on_ecu_selected(move |i| a.open_ecu(i as usize));
    let a = app.clone();
    ui.on_screen_selected(move |i| a.open_screen(i as usize));
    let a = app.clone();
    ui.on_refresh_screen(move || {
        let cur = a.st.borrow().open.as_ref().and_then(|o| o.screen);
        if let Some(i) = cur {
            a.open_screen(i);
        }
    });
    let a = app.clone();
    ui.on_button_clicked(move |i| a.button_clicked(i as usize, false));
    let a = app.clone();
    ui.on_input_changed(move |i, v| a.input_changed(i as usize, v.to_string()));
    let a = app.clone();
    ui.on_item_focused(move |i| a.item_focused(i as usize));
    let a = app.clone();
    ui.on_request_selected(move |i| {
        a.ui().set_selected_request(i);
        a.refresh_request_detail();
    });
    let a = app.clone();
    ui.on_request_filter_changed(move |_| a.refresh_requests());
    let a = app.clone();
    ui.on_request_input_changed(move |row, v| a.request_input_changed(row as usize, v.to_string()));
    let a = app.clone();
    ui.on_send_request(move |i| a.send_request(i as usize, false));
    let a = app.clone();
    ui.on_risky_answer(move |send| a.risky_answer(send));
    let a = app.clone();
    ui.on_backup_first_answer(move |n| a.backup_first_answer(n));
    let a = app.clone();
    ui.on_send_after_backup(move || a.send_after_backup());
    let a = app.clone();
    ui.on_backup_closed(move || a.drop_waiting());
    let a = app.clone();
    ui.on_data_selected(move |i| a.data_selected(i as usize));
    let a = app.clone();
    ui.on_data_filter_changed(move |_| a.refresh_data());
    let a = app.clone();
    ui.on_language_changed(move |i| {
        i18n::set_language(i as usize);
        {
            let mut st = a.st.borrow_mut();
            st.settings.language = Some(i18n::LANGUAGES[i as usize].0.to_string());
            st.settings.save();
        }
        a.refresh_all();
    });
    let a = app.clone();
    ui.on_request_expert(move |on| {
        if on && a.no_expert() {
            return;
        }
        // a job that writes ends too
        let was = a.read_only_again();
        if on {
            a.ui().invoke_ask_expert();
        } else if !was {
            a.log(4, tr("Read-only mode: write requests are blocked."));
        }
    });
    let a = app.clone();
    ui.on_expert_changed(move |on| {
        let on = on && !a.no_expert();
        a.ui().set_expert_mode(on);
        let mode = if on {
            SafetyMode::Expert
        } else {
            SafetyMode::ReadOnly
        };
        a.st.borrow_mut().policy.mode = mode;
        a.conn.send(Cmd::Mode(mode));
        if on {
            a.log(2, tr("Expert mode enabled: write requests are allowed."));
        }
        a.refresh_request_detail();
    });
    let a = app.clone();
    ui.on_clear_log(move || a.journal.borrow_mut().clear_view());
    let a = app.clone();
    ui.on_start_backup(move || a.start_backup());
    let a = app.clone();
    ui.on_stop_backup(move || a.stop_backup());
    let a = app.clone();
    ui.on_open_backup_folder(move || a.open_backup_folder());
    let a = app.clone();
    ui.on_layout_changed(move |side, log| {
        let mut st = a.st.borrow_mut();
        st.settings.side_width = Some(side);
        st.settings.log_height = Some(log);
        st.settings.save();
    });
    let a = app.clone();
    ui.on_text_scale_changed(move |f| {
        Theme::get(&a.ui()).set_text_scale(f);
        let mut st = a.st.borrow_mut();
        st.settings.text_scale = Some(f);
        st.settings.save();
    });
    // ---------- Backup browser ----------
    app.refresh_has_backups();
    let a = app.clone();
    ui.on_show_backup_browser_clicked(move || a.show_backup_browser());
    let a = app.clone();
    ui.on_open_backup_row(move |i| {
        let folder =
            a.st.borrow()
                .backup_list
                .get(i.max(0) as usize)
                .map(|b| b.folder.clone());
        if let Some(f) = folder {
            a.open_backup(f);
        }
    });
    let a = app.clone();
    ui.on_open_backup_elsewhere(move || {
        if let Some(f) = rfd::FileDialog::new()
            .set_title(tr("Choose a backup folder"))
            .set_directory(backup::backup_root())
            .pick_folder()
        {
            a.open_backup(f);
        }
    });
    let a = app.clone();
    ui.on_close_backup_view(move || a.close_backup_view());

    // ---------- Settings: the folder ----------
    app.show_folder();
    let a = app.clone();
    ui.on_choose_folder(move || a.choose_folder(true));
    let a = app.clone();
    ui.on_reset_folder(move || a.choose_folder(false));
    ui.on_open_log_folder(|| {
        let dir = journal::log_dir();
        let _ = std::fs::create_dir_all(&dir);
        open_path(&dir);
    });
    let a = app.clone();
    ui.on_group_changed(move |i| {
        let g = a
            .ui()
            .get_groups()
            .row_data(i.max(0) as usize)
            .map(|s| s.to_string());
        a.st.borrow_mut().group_filter = if i <= 0 { None } else { g };
        a.refresh_ecu_list();
    });
    let a = app.clone();
    ui.on_add_to_vehicle(move |i| a.add_to_vehicle(i as usize));
    let a = app.clone();
    ui.on_vehicle_ecu_selected(move |i| a.vehicle_ecu_selected(i as usize));
    let a = app.clone();
    ui.on_vehicle_ecu_remove(move |i| {
        {
            let mut st = a.st.borrow_mut();
            if (i as usize) < st.vecus.len() {
                st.vecus.remove(i as usize);
            }
        }
        a.refresh_ecu_list();
        a.persist_vehicle();
    });
    let a = app.clone();
    ui.on_clear_vehicle_ecus(move || {
        a.st.borrow_mut().vecus.clear();
        a.ui().set_scan_status(ss(""));
        a.refresh_ecu_list();
        a.persist_vehicle();
    });
    let a = app.clone();
    ui.on_scan_ecus(move || a.start_scan());
    let a = app.clone();
    ui.on_stop_scan(move || {
        a.conn
            .stop_scan
            .store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let a = app.clone();
    ui.on_save_ecu_list(move || a.save_ecu_list());
    let a = app.clone();
    ui.on_load_ecu_list(move || a.load_ecu_list());
    let a = app.clone();
    ui.on_theme_changed(move |dark| {
        let ui = a.ui();
        Theme::get(&ui).set_dark(dark);
        ui.invoke_apply_theme();
        let mut st = a.st.borrow_mut();
        st.settings.dark = dark;
        st.settings.save();
    });
    let a = app.clone();
    ui.on_adapter_changed(move |i| a.adapter_changed(i as usize));
    let a = app.clone();
    ui.on_refresh_ports(move || a.refresh_ports_with(true));
    let a = app.clone();
    ui.on_show_all_ports_changed(move || {
        let current =
            a.st.borrow()
                .ports
                .get(a.ui().get_port_index().max(0) as usize)
                .map(|p| p.path.clone());
        a.show_ports(current);
    });
    let a = app.clone();
    ui.on_diagnose(move || a.diagnose());
    let a = app.clone();
    ui.on_export_diagnostics(move || a.export_diagnostics());
    let a = app.clone();
    ui.on_report_problem(move || a.report_problem());
    let a = app.clone();
    ui.on_check_updates(move || a.check_updates(true));
    let a = app.clone();
    ui.on_install_update(move || a.install_update());
    let a = app.clone();
    ui.on_open_release_page(move || a.open_release_page());
    let look = !app.st.borrow().settings.no_update_check;
    ui.set_auto_update_check(look);
    let a = app.clone();
    ui.on_auto_update_check_changed(move |on| {
        let mut st = a.st.borrow_mut();
        st.settings.no_update_check = !on;
        st.settings.save();
    });
    if look {
        later(1500, |a| a.check_updates(false));
    }
    let voltage_timer = slint::Timer::default();
    voltage_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(5),
        || with_app(|a| a.poll_voltage()),
    );
    let database_timer = slint::Timer::default();
    database_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(2),
        || {
            with_app(|a| {
                a.watch_database();
                a.watch_names();
            })
        },
    );
    let port_timer = slint::Timer::default();
    port_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(1500),
        || with_app(|a| a.watch_ports()),
    );
    let a = app.clone();
    ui.on_profile_selected(move |i| {
        let p =
            a.st.borrow()
                .settings
                .profiles
                .get(i.max(0) as usize)
                .cloned();
        if let Some(p) = p {
            a.show_profile(&p);
            let vs = {
                let mut st = a.st.borrow_mut();
                st.settings.last_profile = Some(i as usize);
                st.settings.save();
                st.settings.profile_vehicles.get(&p.name).cloned()
            };
            // the profile's vehicle and ECUs
            if let Some(vs) = vs {
                a.apply_vehicle_state(&vs);
                a.persist_vehicle();
            }
        }
    });
    let a = app.clone();
    ui.on_save_profile(move || {
        let p = a.profile_from_ui();
        let idx = {
            let mut st = a.st.borrow_mut();
            let idx = match st.settings.profiles.iter().position(|x| x.name == p.name) {
                Some(i) => {
                    st.settings.profiles[i] = p.clone();
                    i
                }
                None => {
                    st.settings.profiles.push(p.clone());
                    st.settings.profiles.len() - 1
                }
            };
            st.settings.last_profile = Some(idx);
            st.settings.save();
            idx
        };
        // the profile keeps the current vehicle and its ECUs
        a.persist_vehicle();
        a.refresh_adapters();
        a.ui().set_profile_index(idx as i32);
        a.log(journal::OK, trf("Profile saved: {}", &[&p.name]));
    });
    let a = app.clone();
    ui.on_delete_profile(move || {
        let i = a.ui().get_profile_index();
        {
            let mut st = a.st.borrow_mut();
            if i >= 0 && (i as usize) < st.settings.profiles.len() {
                let gone = st.settings.profiles.remove(i as usize);
                st.settings.profile_vehicles.remove(&gone.name);
                st.settings.last_profile = None;
                st.settings.save();
            }
        }
        a.refresh_adapters();
        a.ui().set_profile_index(-1);
        a.ui().set_profile_name(ss(""));
    });
    let a = app.clone();
    ui.on_check_connection(move || {
        let p = a.profile_from_ui();
        let ui = a.ui();
        ui.set_checking(true);
        ui.set_check_result(ss(tr("Checking…")));
        a.journal.borrow_mut().begin(
            "",
            &trf("Connection check: {} {}", &[&p.kind.label(), &p.port]),
        );
        a.log_changed();
        a.conn.send(Cmd::Check(p));
    });
    let a = app.clone();
    ui.on_start_session(move |with_adapter| a.start_session(with_adapter));
    let a = app.clone();
    ui.on_disconnect(move || a.close_connection());
    let a = app.clone();
    ui.on_crc_changed(move |vin| {
        a.ui().set_crc_result(ss(if vin.trim().is_empty() {
            String::new()
        } else {
            vin_crc(&vin)
        }));
    });
    app.wire_module();
    app.wire_clip();
    app.wire_library();
    app.wire_names();
    // closing the window only puts it in the Dock / taskbar: a running
    // session (or a write) is never cut off by a stray click
    let a = app.clone();
    ui.window().on_close_requested(move || {
        a.ui().window().set_minimized(true);
        a.log(
            journal::INFO,
            tr("The window was minimized. Use File > Exit to quit."),
        );
        slint::CloseRequestResponse::KeepWindowShown
    });
    let a = app.clone();
    ui.on_quit(move || a.request_quit(false));
    let a = app.clone();
    ui.on_confirm_quit(move || a.request_quit(true));

    app.refresh_all();
    let last_vehicle = app.st.borrow().settings.last_vehicle.clone();
    app.apply_vehicle_state(&last_vehicle);

    // load the database once the window is up
    let a = app.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
        let arg = std::env::args_os().nth(1).map(PathBuf::from);
        let dir = arg
            .into_iter()
            .chain(config::database_dirs())
            .find(|d| config::has_database(d));
        match dir {
            Some(d) => a.load_database(&d),
            None => a.log(
                3,
                trf(
                    "No ecu.zip found yet. Copy it to {}",
                    &[&config::data_folder().display()],
                ),
            ),
        }
    });

    ui.run()?;
    Ok(())
}

#[cfg(test)]
mod write_tests {
    use super::*;

    #[test]
    fn untouched_fields_keep_their_value() {
        let file = EcuFile::from_json(
            br#"{"requests":[
          {"name":"R","sentbytes":"220201","receivebyte_dataitems":{"A":{"firstbyte":4},"B":{"firstbyte":5}}},
          {"name":"W","sentbytes":"2E02010000","sendbyte_dataitems":{"A":{"firstbyte":4},"B":{"firstbyte":5}}}],
          "data":{"A":{"bitscount":8,"lists":{"0":"off","1":"on"}},"B":{"bitscount":8,"scaled":true}}}"#,
        )
        .unwrap();
        let field = |t: &str, r: &str| Field {
            text: t.into(),
            request: r.into(),
            ..Default::default()
        };
        let screen = Screen {
            displays: vec![field("A", "R"), field("B", "R")],
            inputs: vec![field("A", "W"), field("B", "W")],
            ..Default::default()
        };
        let read = file
            .decode_reply(file.request("R").unwrap(), "62 02 01 01 90")
            .unwrap();
        let mut o = OpenEcu {
            entry: 0,
            file,
            layout: Layout {
                categories: Vec::new(),
                screens: vec![screen],
            },
            values: HashMap::from([("R".to_string(), read)]),
            screen: Some(0),
            items: Vec::new(),
            inputs: HashMap::from([("B".to_string(), "99".to_string())]),
            request_view: Vec::new(),
            data_view: Vec::new(),
            failed: HashSet::new(),
        };
        let own = |k: &str, v: &str| (k.to_string(), v.to_string());
        let (typed, read) = App::inputs_on_screen(&o, "W");
        assert_eq!(
            (&typed, &read),
            (&vec![own("B", "99")], &vec![own("A", "on")])
        );
        // A stays "on", also when only the screen knows it
        let w = o.file.request("W").unwrap();
        for now in [None, Some(&[0x62, 2, 1, 1, 0x90][..])] {
            let b = stored::build(&o.file, w, &typed, &read, now).unwrap();
            assert_eq!(b, [0x2E, 2, 1, 1, 99]);
        }
        // an old value is no value
        o.failed.insert("R".into());
        assert!(App::inputs_on_screen(&o, "W").1.is_empty());
    }
}
