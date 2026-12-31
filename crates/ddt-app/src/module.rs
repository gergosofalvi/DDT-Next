//! The open ECU as a whole: its fault codes, and writing a backup back.

use std::collections::HashMap;

use ddt_core::dtc::{self, DtcState};
use ddt_transport::DiagSession;

use super::*;
use crate::restore::{self, Block, Change, Why, Written};

/// A restore, from picking the backup to its result.
#[derive(Default)]
pub struct RestoreRun {
    list: Vec<backup::Saved>,
    /// ECU file the dialog was opened for
    href: String,
    loaded: Option<backup::Loaded>,
    changes: Vec<Change>,
    chosen: Vec<bool>,
    results: Vec<Written>,
    /// answers of the module before anything was written
    now: Replies,
    blocks: Vec<Block>,
}

type Replies = HashMap<Vec<u8>, Vec<u8>>;

/// Select a module and open a diagnostic session. Some modules refuse one
/// of the sessions and work without; no answer at all is an error.
pub(crate) fn enter(s: &mut DiagSession, t: &Target, write: bool) -> Result<(), String> {
    s.select_can(&t.label, &t.tx, &t.rx, t.speed)
        .map_err(|e| e.to_string())?;
    let sessions: [&[u8]; 2] = if write {
        [&[0x10, 0x03], &[0x10, 0xC0]]
    } else {
        [&[0x10, 0xC0], &[0x10, 0x03]]
    };
    let mut answered = false;
    let mut last = String::new();
    for q in sessions {
        match s.request(q) {
            Ok(r) if r.first() == Some(&0x50) => return Ok(()),
            Ok(_) => answered = true,
            Err(e) => last = e.to_string(),
        }
    }
    if answered {
        Ok(())
    } else {
        Err(last)
    }
}

pub(crate) fn not_connected() -> String {
    tr("Not connected")
}

/// Vehicle numbers in an answer: 17 characters of the VIN alphabet.
fn vin_in(reply: &[u8]) -> Option<String> {
    let ok = |b: &u8| b.is_ascii_digit() || (b.is_ascii_uppercase() && !b"IOQ".contains(b));
    let run = reply
        .split(|b| !ok(b))
        .find(|r| r.len() >= 17 && r.iter().any(u8::is_ascii_uppercase))?;
    // letters right before it can belong to the echo of the request
    Some(String::from_utf8_lossy(&run[run.len() - 17..]).into_owned())
}

fn state_index(s: DtcState) -> i32 {
    match s {
        DtcState::Present => 0,
        DtcState::Stored => 1,
        DtcState::Inactive => 2,
    }
}

impl App {
    pub(crate) fn wire_module(self: &Rc<Self>) {
        let ui = self.ui();
        let f = Faults::get(&ui);
        let a = self.clone();
        f.on_read(move || a.read_faults());
        let a = self.clone();
        f.on_filter_changed(move || a.show_faults());
        let a = self.clone();
        f.on_ask_clear(move || a.ask_clear_faults());
        let a = self.clone();
        f.on_clear(move || a.clear_faults());
        let r = Restore::get(&ui);
        let a = self.clone();
        r.on_open(move || a.restore_open());
        let a = self.clone();
        r.on_read(move || a.restore_read());
        let a = self.clone();
        r.on_toggle(move |i, on| {
            if let Some(c) = a.st.borrow_mut().restore.chosen.get_mut(i as usize) {
                *c = on;
            }
            a.show_changes();
        });
        let a = self.clone();
        r.on_toggle_all(move |on| {
            a.st.borrow_mut().restore.chosen.fill(on);
            a.show_changes();
        });
        let a = self.clone();
        r.on_write(move || a.restore_write());
        let a = self.clone();
        r.on_stop(move || a.conn.stop_job());
        let a = self.clone();
        r.on_close(move || a.restore_close());
    }

    fn open_href(&self) -> Option<String> {
        let st = self.st.borrow();
        st.open.as_ref().map(|o| st.entries[o.entry].href.clone())
    }

    /// One request to the demo module, with the same lines in the log as on
    /// a car.
    pub(crate) fn demo_exchange(&self, q: &[u8]) -> Result<Vec<u8>, String> {
        let r = {
            let mut st = self.st.borrow_mut();
            let st = &mut *st;
            let o = st.open.as_ref().ok_or_else(not_connected)?;
            let href = &st.entries[o.entry].href;
            st.demo_ecu.exchange(href, &o.file, q)
        };
        let hex = ddt_transport::hex_spaced;
        self.log(journal::SENT, format!("→ {}", hex(q)));
        if let Ok(r) = &r {
            let t = format!("← {}  ({})", hex(r), tr("simulated"));
            self.log(journal::RECEIVED, t);
        }
        r
    }

    // ---------- fault codes ----------

    /// Another ECU was opened.
    pub(crate) fn reset_faults(&self) {
        let (read, clear) = {
            let mut st = self.st.borrow_mut();
            st.dtcs.clear();
            let Some(o) = &st.open else { return };
            (
                dtc::read_request(&o.file).is_some(),
                dtc::clear_request(&o.file),
            )
        };
        let ui = self.ui();
        let f = Faults::get(&ui);
        f.set_can_read(read);
        f.set_can_clear(clear.is_some());
        f.set_clear_request(ss(clear
            .map(|(_, b)| ddt_transport::hex_spaced(&b))
            .unwrap_or_default()));
        f.set_status(ss(if read {
            tr("The fault codes have not been read yet.")
        } else {
            tr("ecu.zip has no request for the fault codes of this module.")
        }));
        self.show_faults();
    }

    pub(crate) fn show_faults(&self) {
        let ui = self.ui();
        let f = Faults::get(&ui);
        let st = self.st.borrow();
        let all = f.get_show_inactive();
        let rows: Vec<FaultRow> = st
            .dtcs
            .iter()
            .filter(|d| all || d.state != DtcState::Inactive)
            .map(|d| FaultRow {
                number: ss(d.number()),
                obd: ss(d.obd()),
                title: ss(if d.device.is_empty() {
                    tr("Code without a name in ecu.zip")
                } else {
                    d.device.clone()
                }),
                detail: ss(join_parts(&[&d.failure, &d.flags.join(", ")])),
                also: ss(st.names.fault(d.code).map_or("", |n| &n.label)),
                state: state_index(d.state),
            })
            .collect();
        let hidden = st.dtcs.iter().filter(|d| d.state == DtcState::Inactive);
        f.set_hidden(hidden.count() as i32);
        f.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn read_faults(&self) {
        let request = {
            let st = self.st.borrow();
            let Some(o) = st.open.as_ref().filter(|_| st.connected) else {
                return;
            };
            dtc::read_request(&o.file)
        };
        let (Some((name, bytes)), Some(href)) = (request, self.open_href()) else {
            return;
        };
        self.begin(tr("Reading fault codes"));
        if !self.live() {
            let r = self.demo_exchange(&bytes);
            self.faults_read(&href, &name, r);
            return;
        }
        let target = match self.live_target() {
            Ok(t) => t,
            Err(e) => return self.log(journal::ERROR, e),
        };
        let started = self.job(
            move |s, _| {
                let s = s.ok_or_else(not_connected)?;
                enter(s, &target, false)?;
                s.request(&bytes).map_err(|e| e.to_string())
            },
            move |a, r| a.faults_read(&href, &name, r),
        );
        Faults::get(&self.ui()).set_busy(started);
    }

    fn faults_read(&self, href: &str, request: &str, reply: Result<Vec<u8>, String>) {
        let ui = self.ui();
        let f = Faults::get(&ui);
        f.set_busy(false);
        if self.open_href().as_deref() != Some(href) {
            return; // another ECU was opened meanwhile
        }
        let decoded = {
            let st = self.st.borrow();
            let Some(o) = &st.open else { return };
            reply.and_then(|r| dtc::decode(&o.file, request, &r))
        };
        let text = match decoded {
            Ok(list) => {
                let n = |s| list.iter().filter(|d| d.state == s).count();
                let (now, stored) = (n(DtcState::Present), n(DtcState::Stored));
                let text = if now + stored == 0 {
                    tr("The module reports no fault.")
                } else {
                    trf("{} present and {} stored faults", &[&now, &stored])
                };
                self.log(journal::OK, text.clone());
                for d in &list {
                    let line = join_parts(&[&d.number(), &d.device, &d.failure]);
                    self.log(journal::INFO, format!("  {line}"));
                }
                self.st.borrow_mut().dtcs = list;
                text
            }
            Err(e) => {
                // an old list must not look like the answer
                self.st.borrow_mut().dtcs.clear();
                let text = trf("The fault codes could not be read: {}", &[&e]);
                self.log(journal::ERROR, text.clone());
                text
            }
        };
        let when = chrono::Local::now().format("%H:%M:%S");
        f.set_status(ss(format!("{when}  ·  {text}")));
        self.show_faults();
    }

    fn expert(&self) -> bool {
        self.st.borrow().policy.mode == SafetyMode::Expert
    }

    fn ask_clear_faults(&self) {
        if self.expert() && self.st.borrow().connected {
            Faults::get(&self.ui()).set_show_clear(true);
        }
    }

    fn clear_faults(&self) {
        let request = {
            let st = self.st.borrow();
            let Some(o) = st.open.as_ref().filter(|_| st.connected) else {
                return;
            };
            dtc::clear_request(&o.file)
        };
        let (Some((_, bytes)), Some(href), true) = (request, self.open_href(), self.expert())
        else {
            return;
        };
        self.begin(tr("Clearing fault codes"));
        if !self.live() {
            let r = self.demo_exchange(&bytes);
            self.faults_cleared(&href, r);
            return;
        }
        let target = match self.live_target() {
            Ok(t) => t,
            Err(e) => return self.log(journal::ERROR, e),
        };
        let started = self.job(
            move |s, _| {
                let s = s.ok_or_else(not_connected)?;
                enter(s, &target, true)?;
                s.request(&bytes).map_err(|e| e.to_string())
            },
            move |a, r| a.faults_cleared(&href, r),
        );
        Faults::get(&self.ui()).set_busy(started);
    }

    fn faults_cleared(&self, href: &str, r: Result<Vec<u8>, String>) {
        let ui = self.ui();
        let f = Faults::get(&ui);
        f.set_busy(false);
        if self.open_href().as_deref() != Some(href) {
            return;
        }
        let bad = match &r {
            Ok(b) if b.first() == Some(&0x54) => None,
            Ok(b) => Some(refusal(b)),
            Err(e) => Some(e.clone()),
        };
        match bad {
            None => {
                self.log(journal::OK, tr("Fault codes cleared, reading them again"));
                self.read_faults();
            }
            Some(e) => {
                let t = trf("The fault codes were not cleared: {}", &[&e]);
                self.log(journal::ERROR, t.clone());
                f.set_status(ss(t));
            }
        }
    }

    // ---------- restore ----------

    fn restore_open(&self) {
        let (ok, demo) = {
            let st = self.st.borrow();
            let ok = st.connected
                && st.open.is_some()
                && st.backup_view.is_none()
                && st.backup.is_none()
                && !st.job
                && !st.clip.mode;
            (ok, st.demo)
        };
        let Some(href) = self.open_href().filter(|_| ok) else {
            return;
        };
        if !demo {
            if let Err(e) = self.live_target() {
                return self.log(journal::ERROR, e);
            }
        }
        self.st.borrow_mut().restore = RestoreRun {
            href: href.clone(),
            ..Default::default()
        };
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_backups(ModelRc::default());
        r.set_backup(-1);
        r.set_from(ss(""));
        r.set_warning(ss(""));
        r.set_note(ss(tr("Reading backups…")));
        r.set_step(1);
        std::thread::spawn(move || {
            let all = backup::list_all();
            post(move |a| a.restore_list(&href, all, demo));
        });
    }

    fn restore_list(&self, href: &str, all: Vec<backup::Saved>, demo: bool) {
        if self.st.borrow().restore.href != href {
            return;
        }
        let usable = |b: &backup::Saved| {
            b.meta.ecu_file == href && b.summary.saved > 0 && (demo || b.meta.source == "vehicle")
        };
        let total = all.len();
        let list: Vec<_> = all.into_iter().filter(usable).collect();
        let rows: Vec<RestoreBackup> = list
            .iter()
            .map(|b| RestoreBackup {
                title: ss(join_parts(&[
                    &b.meta.started,
                    &b.meta.vehicle,
                    if b.meta.source == "vehicle" {
                        ""
                    } else {
                        "DEMO"
                    },
                ])),
                detail: ss(join_parts(&[
                    &trf("{} values", &[&b.summary.saved]),
                    &b.meta.version,
                    &b.folder
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default(),
                ])),
            })
            .collect();
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_note(ss(if list.is_empty() {
            tr("There is no backup of this module yet.")
        } else {
            trf(
                "{} backups fit this module, {} belong to other modules or to the demo mode and are not offered.",
                &[&list.len(), &(total - list.len())],
            )
        }));
        r.set_backups(ModelRc::new(VecModel::from(rows)));
        r.set_backup(if list.len() == 1 { 0 } else { -1 });
        self.st.borrow_mut().restore.list = list;
    }

    fn restore_read(&self) {
        let ui = self.ui();
        let r = Restore::get(&ui);
        let folder = {
            let st = self.st.borrow();
            let i = r.get_backup().max(0) as usize;
            st.restore.list.get(i).map(|b| b.folder.clone())
        };
        let Some(folder) = folder else { return };
        r.set_progress(0.0);
        r.set_status(ss(tr("Reading the backup…")));
        r.set_step(2);
        std::thread::spawn(move || {
            let l = backup::load(&folder);
            post(move |a| a.restore_loaded(l));
        });
    }

    fn restore_failed(&self, text: String) {
        self.log(journal::ERROR, text.clone());
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_ok(false);
        r.set_status(ss(text));
        r.set_rows(ModelRc::default());
        r.set_step(7);
    }

    fn restore_loaded(&self, loaded: Result<backup::Loaded, String>) {
        let loaded = match loaded {
            Ok(l) => l,
            Err(e) => return self.restore_failed(trf("Cannot read the backup: {}", &[&e])),
        };
        let live = self.live();
        let fits = {
            let st = self.st.borrow();
            st.connected
                && loaded.meta.ecu_file == st.restore.href
                && (!live || loaded.meta.source == "vehicle")
        };
        if !fits || self.open_href().as_deref() != Some(&loaded.meta.ecu_file) {
            return self.restore_failed(tr("This backup does not belong to the open module."));
        }
        let (blocks, left) = {
            let st = self.st.borrow();
            restore::blocks(&st.open.as_ref().unwrap().file, &loaded.raw)
        };
        self.begin(trf(
            "Restore, preview: {} ({} values can be written)",
            &[&loaded.folder.display(), &blocks.len()],
        ));
        let from = join_parts(&[&loaded.meta.started, &loaded.meta.vehicle]);
        Restore::get(&self.ui()).set_from(ss(from));
        // what the writes replace, and the vehicle number for comparison
        let mut reads: Vec<Vec<u8>> = blocks.iter().map(|b| b.read.clone()).collect();
        let vin = loaded.raw.iter().find_map(|(_, q, a)| {
            let q = ddt_transport::parse_hex(q)?;
            vin_in(&ddt_transport::parse_hex(a)?)?;
            SafetyPolicy::is_read_request(&q).then_some(q)
        });
        reads.extend(vin);
        let mut seen = HashSet::new();
        reads.retain(|q| seen.insert(q.clone()));
        {
            let mut st = self.st.borrow_mut();
            st.restore.loaded = Some(loaded);
            st.restore.blocks = blocks;
        }
        if !live {
            let now = reads
                .into_iter()
                .filter_map(|q| Some((q.clone(), self.demo_exchange(&q).ok()?)))
                .collect();
            return self.restore_preview(Ok(now), left);
        }
        let target = match self.live_target() {
            Ok(t) => t,
            Err(e) => return self.restore_failed(e),
        };
        let started = self.job(
            move |s, env| {
                let s = s.ok_or_else(not_connected)?;
                enter(s, &target, false)?;
                let mut now = Replies::new();
                let n = reads.len();
                for (i, q) in reads.into_iter().enumerate() {
                    if env.stopped() {
                        return Err(tr("Stopped. Nothing was written."));
                    }
                    if let Some(why) = s.lost() {
                        return Err(why.to_string());
                    }
                    if let Ok(r) = s.request(&q) {
                        now.insert(q, r);
                    }
                    env.flush(s);
                    progress(i + 1, n, "Reading the present value {} of {}");
                }
                Ok(now)
            },
            move |a, r| a.restore_preview(r, left),
        );
        if !started {
            self.restore_failed(tr("Another task is still running."));
        }
    }

    fn restore_preview(&self, now: Result<Replies, String>, left: Vec<(String, Why)>) {
        let now = match now {
            Ok(n) => n,
            Err(e) => return self.restore_failed(e),
        };
        let mut why: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, w) in &left {
            *why.entry(reason(*w)).or_default() += 1;
        }
        let (mut same, mut changes) = (0, Vec::new());
        let mut warning = Vec::new();
        {
            let st = self.st.borrow();
            let Some(o) = &st.open else { return };
            for b in &st.restore.blocks {
                let answer = now.get(&b.read).map(Vec::as_slice).unwrap_or(&[]);
                match b.compare(&o.file, answer) {
                    Ok(Some(c)) => changes.push(c),
                    Ok(None) => same += 1,
                    Err(w) => *why.entry(reason(w)).or_default() += 1,
                }
            }
            let old = st.restore.loaded.iter().flat_map(|l| &l.raw);
            for (_, q, a) in old {
                let parse = ddt_transport::parse_hex;
                let (Some(q), Some(a)) = (parse(q), parse(a)) else {
                    continue;
                };
                if let (Some(was), Some(is)) = (vin_in(&a), now.get(&q).and_then(|r| vin_in(r))) {
                    if was != is && warning.is_empty() {
                        warning.push(trf(
                            "The backup is of another vehicle: {} in the backup, {} in the module.",
                            &[&was, &is],
                        ));
                    }
                }
            }
            if let Some(v) = st.voltage.filter(|v| !st.demo && low_voltage(*v)) {
                warning.push(trf(
                    "Low battery voltage: {} V. Connect a charger before you go on.",
                    &[&format!("{v:.1}")],
                ));
            }
        }
        let left: Vec<String> = why.iter().map(|(w, n)| format!("{}: {n}", tr(w))).collect();
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_warning(ss(warning.join(" ")));
        r.set_left_out(ss(if left.is_empty() {
            String::new()
        } else {
            format!("{} {}", tr("Not offered:"), left.join("; "))
        }));
        r.set_status(ss(if changes.is_empty() {
            trf(
                "The module already has the values of the backup ({} compared). There is nothing to write.",
                &[&same],
            )
        } else {
            trf(
                "{} values differ from the backup, {} are the same. Choose what to write back. Each line shows the present value and the one of the backup.",
                &[&changes.len(), &same],
            )
        }));
        {
            let mut st = self.st.borrow_mut();
            let run = &mut st.restore;
            run.chosen = changes.iter().map(|c| !c.block.sensitive).collect();
            run.changes = changes;
            run.results = Vec::new();
            run.now = now;
        }
        self.show_changes();
        r.set_step(3);
    }

    fn show_changes(&self) {
        let st = self.st.borrow();
        let run = &st.restore;
        let rows: Vec<RestoreRow> = run
            .changes
            .iter()
            .enumerate()
            .map(|(i, c)| RestoreRow {
                name: ss(&c.block.name),
                fields: ss(c
                    .fields
                    .iter()
                    .map(|f| format!("{}:  {}  →  {}", f.name, f.now, f.saved))
                    .collect::<Vec<_>>()
                    .join("\n")),
                lines: c.fields.len() as i32,
                bytes: ss(ddt_transport::hex_spaced(&c.write)),
                sensitive: c.block.sensitive,
                chosen: run.chosen[i],
                result: match run.results.get(i) {
                    Some(Written::Done) => 1,
                    None | Some(Written::NotSent) => 0,
                    Some(_) => 2,
                },
            })
            .collect();
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_chosen(run.chosen.iter().filter(|c| **c).count() as i32);
        // keep the rows, so the list does not jump back to its start
        let model = r.get_rows();
        if model.row_count() == rows.len() && !rows.is_empty() {
            for (i, row) in rows.into_iter().enumerate() {
                model.set_row_data(i, row);
            }
        } else {
            r.set_rows(ModelRc::new(VecModel::from(rows)));
        }
    }

    /// The present values as a normal backup, written before anything else:
    /// the way back.
    fn save_before(&self) -> impl FnOnce() -> Result<PathBuf, String> + Send + 'static {
        let when = chrono::Local::now();
        let st = self.st.borrow();
        let o = st.open.as_ref().expect("open ECU");
        let meta = Self::backup_meta(&st, o, &when, &when);
        let mut plan = backup::Plan::default();
        let mut results = Vec::new();
        for b in &st.restore.blocks {
            let Some(reply) = st.restore.now.get(&b.read) else {
                continue;
            };
            let (sent, hex) = (
                ddt_transport::hex_spaced(&b.read),
                ddt_transport::hex_spaced(reply),
            );
            let values = o
                .file
                .request(&b.read_name)
                .and_then(|r| o.file.decode_reply(r, &hex).ok());
            plan.reads.push(backup::PlannedRead {
                request: b.read_name.clone(),
                sent: sent.clone(),
            });
            results.push(backup::ReadResult {
                request: b.read_name.clone(),
                sent,
                ok: values.is_some(),
                status: if values.is_some() { "OK" } else { "decode" }.into(),
                values: values.unwrap_or_default(),
                reply: Some(hex),
            });
        }
        let rep = backup::summarize(&o.file, &plan, &results);
        let demo = if st.demo { "DEMO" } else { "" };
        let folder = backup::backup_root().join(backup::folder_name(
            &[demo, "before_restore", &meta.vehicle, &meta.ecu],
            &when,
        ));
        move || {
            backup::write_files(&folder, &meta, &rep, &plan, &results)
                .map_err(|e| e.to_string())?;
            // trust it only after reading it again
            let back = backup::load(&folder)?;
            if back.raw.len() != results.iter().filter(|r| r.ok).count() {
                return Err("incomplete".into());
            }
            Ok(folder)
        }
    }

    fn restore_write(&self) {
        let ui = self.ui();
        let r = Restore::get(&ui);
        let (chosen, changes) = {
            let st = self.st.borrow();
            let run = &st.restore;
            let i: Vec<usize> = (0..run.changes.len()).filter(|i| run.chosen[*i]).collect();
            let c: Vec<Change> = i.iter().map(|i| run.changes[*i].clone()).collect();
            (i, c)
        };
        let same = self.open_href().as_deref() == Some(self.st.borrow().restore.href.as_str());
        let sure = r.get_step() == 5 && r.get_understood();
        if !self.expert() || !same || !sure || chosen.is_empty() {
            return;
        }
        r.set_step(6);
        r.set_progress(0.0);
        r.set_status(ss(tr("Saving the present values first…")));
        self.begin(trf("Restore: writing {} values", &[&changes.len()]));
        for c in &changes {
            for f in &c.fields {
                let t = format!("{}: {} → {}", f.name, f.now, f.saved);
                self.log(journal::INFO, t);
            }
        }
        let save = self.save_before();
        if !self.live() {
            let done = match save() {
                Ok(folder) => {
                    let w = restore::run(&changes, &mut |q| self.demo_exchange(q), &mut |_| true);
                    Ok((folder, w))
                }
                Err(e) => Err(not_saved(&e)),
            };
            return self.restore_written(&chosen, done);
        }
        let target = match self.live_target() {
            Ok(t) => t,
            Err(e) => return self.restore_failed(e),
        };
        let started = self.job(
            move |s, env| {
                let s = s.ok_or_else(not_connected)?;
                let folder = save().map_err(|e| not_saved(&e))?;
                enter(s, &target, true)?;
                let n = changes.len();
                let w = restore::run(
                    &changes,
                    &mut |q| {
                        let r = s.request(q).map_err(|e| e.to_string());
                        env.flush(s);
                        r
                    },
                    &mut |i| {
                        progress(i + 1, n, "Writing and checking value {} of {}");
                        !env.stopped()
                    },
                );
                Ok((folder, w))
            },
            move |a, r| a.restore_written(&chosen, r),
        );
        if !started {
            self.restore_failed(tr("Another task is still running."));
        }
    }

    fn restore_written(&self, chosen: &[usize], r: Result<(PathBuf, Vec<Written>), String>) {
        let (folder, w) = match r {
            Ok(x) => x,
            Err(e) => {
                let t = format!("{} {}", e, tr("Nothing was written."));
                return self.restore_failed(t);
            }
        };
        let done = w.iter().filter(|w| **w == Written::Done).count();
        let trouble = {
            let st = self.st.borrow();
            w.iter()
                .zip(chosen)
                .find(|(w, _)| !matches!(w, Written::Done | Written::NotSent))
                .map(|(w, i)| {
                    let name = &st.restore.changes[*i].block.name;
                    let what = match w {
                        Written::Refused(b) => trf("the module refused it: {}", &[&refusal(b)]),
                        Written::NoAnswer(e) => trf(
                            "no answer, so it is not known whether it was written: {}",
                            &[e],
                        ),
                        Written::Differs => {
                            tr("the module accepted it but does not have the value")
                        }
                        _ => tr("the value changed since the preview, it was not written"),
                    };
                    format!("{name}: {what}.")
                })
        };
        let mut text = trf("{} of {} values written and checked.", &[&done, &w.len()]);
        if let Some(t) = &trouble {
            text = format!("{text}\n{t} {}", tr("The restore stopped there."));
        } else if done < w.len() {
            text = format!("{text} {}", tr("It was stopped."));
        }
        if done > 0 {
            text = format!(
                "{text}\n{}",
                tr("Some modules use new values only after the ignition was switched off and on.")
            );
        }
        text = format!(
            "{text}\n{}",
            trf(
                "The values from before are saved in {}",
                &[&folder.display()]
            )
        );
        let ok = done == w.len();
        self.log(if ok { journal::OK } else { journal::ERROR }, text.clone());
        {
            let mut st = self.st.borrow_mut();
            let n = st.restore.changes.len();
            st.restore.results = vec![Written::NotSent; n];
            for (i, w) in chosen.iter().zip(w) {
                st.restore.results[*i] = w;
            }
        }
        self.show_changes();
        self.refresh_has_backups();
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_ok(ok);
        r.set_status(ss(text));
        r.set_step(7);
    }

    fn restore_close(&self) {
        if self.st.borrow().job {
            return;
        }
        let run = std::mem::take(&mut self.st.borrow_mut().restore);
        let ui = self.ui();
        let r = Restore::get(&ui);
        r.set_step(0);
        r.set_rows(ModelRc::default());
        // the screens still show the values from before
        if !run.results.is_empty() {
            let open = self.st.borrow().open.as_ref().map(|o| o.entry);
            if let Some(e) = open {
                self.open_ecu(e);
            }
        }
    }
}

fn not_saved(e: &str) -> String {
    trf(
        "The present values could not be saved, so the restore did not start: {}.",
        &[&e],
    )
}

/// "7F 2E 31 requestOutOfRange"
pub(crate) fn refusal(b: &[u8]) -> String {
    let why = match b {
        [0x7F, _, c, ..] => ddt_transport::nrc::describe(*c).unwrap_or(""),
        _ => "",
    };
    format!("{} {why}", ddt_transport::hex_spaced(b))
        .trim()
        .to_string()
}

fn reason(w: Why) -> &'static str {
    match w {
        Why::NotSaved => "not in the backup",
        Why::Layout => "cannot be written back safely",
        Why::NoAnswer => "the module does not give it now",
        Why::Length => "the module gives another length now",
    }
}

/// Texts of [`reason`] and [`progress`], for the translation tables.
#[allow(dead_code)]
fn texts() -> [String; 6] {
    [
        tr("not in the backup"),
        tr("cannot be written back safely"),
        tr("the module does not give it now"),
        tr("the module gives another length now"),
        tr("Reading the present value {} of {}"),
        tr("Writing and checking value {} of {}"),
    ]
}

/// Progress of a restore, from the connection thread.
fn progress(i: usize, n: usize, text: &'static str) {
    post(move |a| {
        let ui = a.ui();
        let r = Restore::get(&ui);
        r.set_progress(i as f32 / n.max(1) as f32);
        r.set_status(ss(trf(text, &[&i, &n])));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicle_numbers() {
        let mut r = vec![0x62, 0xF1, 0x90];
        r.extend(b"VF1AB000012345678");
        r.extend([0, 0]);
        assert_eq!(vin_in(&r).as_deref(), Some("VF1AB000012345678"));
        // the echo of the request can look like a letter
        let mut r = vec![0x61, 0x81];
        r.extend(b"VF1AB000012345678");
        assert_eq!(vin_in(&r).as_deref(), Some("VF1AB000012345678"));
        assert_eq!(vin_in(&[0x62, 0xF1, 0x90, 0xFF, 0xFF]), None);
        assert_eq!(vin_in(&[b'1'; 20]), None);
    }

    /// The whole way in the demo module: other values, preview, write, same.
    #[test]
    fn demo_restore() {
        let f = EcuFile::from_json(
            br#"{"requests":[
          {"name":"R","sentbytes":"22A1A1","replybytes":"62A1A1000000","receivebyte_dataitems":{"L":{"firstbyte":5}}},
          {"name":"W","sentbytes":"2EA1A1000000","sendbyte_dataitems":{"L":{"firstbyte":5}}}],
          "data":{"L":{"bitscount":8}}}"#,
        )
        .unwrap();
        let mut demo = demo::DemoEcu::default();
        let q = [0x22, 0xA1, 0xA1];
        let saved = demo.exchange("x", &f, &q).unwrap();
        let hex = ddt_transport::hex_spaced;
        let raw = vec![("R".to_string(), hex(&q), hex(&saved))];
        let (blocks, _) = restore::blocks(&f, &raw);
        let b = blocks.iter().find(|b| b.name == "W").unwrap();
        // something else is written
        let other = [0x2E, 0xA1, 0xA1, 0, saved[4] ^ 0xFF, 0];
        assert_eq!(demo.exchange("x", &f, &other).unwrap(), [0x6E, 0xA1, 0xA1]);
        let now = demo.exchange("x", &f, &q).unwrap();
        let c = b.compare(&f, &now).unwrap().unwrap();
        let r = restore::run(&[c], &mut |q| demo.exchange("x", &f, q), &mut |_| true);
        assert_eq!(r, [Written::Done]);
        assert_eq!(demo.exchange("x", &f, &q).unwrap(), saved);

        // faults: there, cleared, gone
        let ask = |d: &mut demo::DemoEcu| {
            let r = d.exchange("x", &f, &[0x19, 0x02, 0xFF]).unwrap();
            dtc::decode(&f, "", &r).unwrap().len()
        };
        assert!(ask(&mut demo) > 0);
        demo.exchange("x", &f, &[0x14, 0xFF, 0xFF, 0xFF]).unwrap();
        assert_eq!(ask(&mut demo), 0);
    }
}
