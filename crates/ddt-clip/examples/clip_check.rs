//! Read a whole CLIP folder and report what could not be understood.
//!
//! `cargo run --release -p ddt-clip --example clip_check -- <folder> [language]`
//!
//! It only reads files. Nothing of their content is printed besides names
//! and counts.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use ddt_clip::command::PlanError;
use ddt_clip::db::{ClipDb, FaultKind};
use ddt_clip::ecu::{Input, Item, Kind};

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("folder"));
    let lang = args.next().unwrap_or_default();
    let root = ClipDb::find(&root).unwrap_or(root);
    let t = std::time::Instant::now();
    let db = ClipDb::open(&root, &lang).expect("open");
    println!(
        "index: {} units, {} vehicles, languages {:?}, {:.2} s",
        db.unit_count(),
        db.vehicles.len(),
        db.languages,
        t.elapsed().as_secs_f32()
    );
    let mut units = BTreeMap::new();
    for v in &db.vehicles {
        match db.vehicle(v) {
            Ok(x) => {
                let no_ids = x
                    .units
                    .iter()
                    .filter(|f| !x.ids.contains_key(&f.unit.address))
                    .count();
                println!(
                    "{:4} {:32} {:4} units, {} CAN ids, {} units without ids, {} one-wire only{}",
                    v.code,
                    v.name,
                    x.units.len(),
                    x.ids.len(),
                    no_ids,
                    x.one_wire,
                    if x.slow { ", 250 kbit/s" } else { "" }
                );
                for f in x.units {
                    units.insert(f.unit.id.clone(), f.unit);
                }
            }
            Err(e) => println!("{}: {e}", v.name),
        }
    }
    let fitted = units.len();
    for u in db.units().filter(|u| db.complete(u)) {
        units.insert(u.id.clone(), u.clone());
    }
    println!(
        "{fitted} units in vehicles on CAN, {} with files",
        units.len()
    );
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut slowest = (0.0f32, String::new());
    let mut shown = 0;
    let mut why: BTreeMap<String, usize> = BTreeMap::new();
    let mut scripts: BTreeMap<String, usize> = BTreeMap::new();
    let all = std::env::var("CLIP_ALL").is_ok();
    for u in units.values() {
        let mut add = |k, n| *count.entry(k).or_default() += n;
        if !u.start.is_empty() && ddt_clip::command::session_start(u).is_none() {
            add("units with a session read-only mode does not open", 1);
        }
        let t = std::time::Instant::now();
        let e = match db.load(u) {
            Ok(e) => e,
            Err(x) => {
                println!("{}: {x}", u.id);
                add("units that failed", 1);
                continue;
            }
        };
        let s = t.elapsed().as_secs_f32();
        if s > slowest.0 {
            slowest = (s, u.id.clone());
        }
        add("units read", 1);
        add("problems", e.problems.len());
        for p in e.problems.iter() {
            if shown < 40 || all {
                shown += 1;
                println!("  {}: {}", u.id, p.chars().take(200).collect::<String>());
            }
        }
        add("faults", e.faults.len());
        if e.fault_requests().is_empty() && e.faults_as != FaultKind::None && !e.faults.is_empty() {
            add("units with faults but no way to read them", 1);
            println!("  {}: no fault request ({:?})", u.id, e.faults_as);
        }
        for (i, q) in &e.values {
            add("values", 1);
            let on_screen = e
                .screens
                .iter()
                .any(|s| s.groups.iter().any(|g| g.items.contains(i)));
            if on_screen
                && matches!(q.calc, Some(Ok(_)))
                && e.requests(std::slice::from_ref(i), None).is_empty()
            {
                add("values on a screen without a read request", 1);
            }
        }
        for s in &e.screens {
            for i in s.groups.iter().flat_map(|g| &g.items) {
                let there = match i.kind {
                    Kind::Command => e.commands.contains_key(&i.name),
                    Kind::Fault => e.faults.contains_key(&i.name),
                    _ => e.values.contains_key(&Item::clone(i)),
                };
                if !there {
                    add("screen items without data", 1);
                }
            }
        }
        for c in e.commands.values() {
            add("commands", 1);
            if let Some(w) = &c.vin {
                add("commands: writing the VIN, resolved", 1);
                if w.now.is_none() {
                    add("commands: writing the VIN, present one not readable", 1);
                }
                let v = e.encode(c, ddt_clip::command::Format::Vin, "VF1BG0F0638123456");
                if v.and_then(|v| e.plan(c, Some(&v), &HashMap::new()))
                    .is_err()
                {
                    add("commands: writing the VIN, not possible", 1);
                    println!("  {}: {} VIN cannot be written", u.id, c.code);
                }
            } else if let Some(f) = &c.form {
                add("guided: forms", 1);
                let mut now = HashMap::new();
                for r in e.plan_reads(c) {
                    // as long as the value, with every bit the other way
                    for len in 3..90 {
                        let mut a = r.clone();
                        a[0] += 0x40;
                        a.resize(len, 0xFF);
                        now.insert(r.clone(), a);
                        if e.form_now(f, &now).iter().any(Option::is_some) {
                            break;
                        }
                    }
                }
                let picks: Vec<_> = f.fields.iter().map(|_| Some(0)).collect();
                let zero = vec![Some(1); picks.len()];
                let r = e.plan_form(c, &picks, &now);
                if let Err(x) = r.or_else(|_| e.plan_form(c, &zero, &now)) {
                    add("guided: forms that cannot be sent", 1);
                    println!("  {}: {} form: {x}", u.id, c.code);
                }
            } else if let Some(s) = &c.script {
                add("guided: scripts", 1);
                *scripts.entry(s.name.clone()).or_default() += 1;
            } else if !c.why_not.is_empty() {
                add("guided: found but not usable", 1);
                let kind = c.scenario.split('&').next().unwrap_or("").to_lowercase();
                *why.entry(format!("{} | {kind}", c.why_not)).or_default() += 1;
            } else if c.scenario.to_lowercase().contains("vin") {
                add("commands: writing the VIN, not resolved", 1);
                println!("  {}: {} {}", u.id, c.code, c.scenario);
            }
            if c.form.is_some() || c.script.is_some() {
                continue;
            }
            // the current values as zeros, the first choice as value
            let replies: HashMap<_, _> = e
                .plan_reads(c)
                .into_iter()
                .map(|r| {
                    let mut a = r.clone();
                    a[0] += 0x40;
                    a.extend([0; 80]);
                    (r, a)
                })
                .collect();
            let value = match &c.input {
                Input::None => None,
                Input::Choice(l) => ddt_clip::hex_bytes(&l[0].0),
                Input::Free => Some(vec![0; e.input_len(c).unwrap_or(1)]),
            };
            match e.plan(c, value.as_deref(), &replies) {
                Ok(_) => add("commands that can be sent", 1),
                Err(PlanError::Scenario) => add("commands: guided procedures", 1),
                Err(PlanError::Nothing) => add("commands without a request", 1),
                Err(PlanError::Length { .. }) => add("commands: length not clear", 1),
                Err(PlanError::Unsupported) => add("commands: security code or other parameter", 1),
                Err(PlanError::NoCurrent) => add("commands: current value missing", 1),
                Err(PlanError::NoValue) => add("commands: no value", 1),
                Err(PlanError::TooBig) => add("commands: choice does not fit", 1),
                Err(PlanError::BadInput(_)) => add("commands: bad choice", 1),
            }
        }
    }
    println!();
    for (k, n) in count {
        println!("{n:8}  {k}");
    }
    println!("\nscripts:");
    for (k, n) in scripts {
        println!("{n:8}  {k}");
    }
    println!("\nprocedures found but not usable:");
    for (k, n) in why {
        println!("{n:8}  {k}");
    }
    println!("slowest unit: {} {:.2} s", slowest.1, slowest.0);
}
