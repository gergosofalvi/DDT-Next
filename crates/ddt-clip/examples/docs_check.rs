//! Check the repair sheets of a whole CLIP folder:
//! `cargo run --release -p ddt-clip --example docs_check -- <folder with CLIP> [search words]`
//! Prints only counts and names, and writes nothing.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use ddt_clip::db::ClipDb;
use ddt_clip::docs::{fault_number, obd_code, read_sheet, Docs, FaultNames, Group, Hint, Target};

fn words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn main() {
    let mut args = std::env::args().skip(1);
    let data = std::path::PathBuf::from(args.next().expect("folder"));
    let query = args.collect::<Vec<_>>().join(" ");
    let root = Docs::find(&data).unwrap_or(data.clone());
    let t = Instant::now();
    let d = Docs::open(&root).expect("open");
    println!("opened in {:?}: {} vehicles", t.elapsed(), d.vehicles.len());
    let of = |g| d.components.iter().filter(|c| c.group == g).count();
    println!(
        "{} sheets, {} modules, {} parts, {} symptoms, {} methods, links {}",
        d.sheets.len(),
        of(Group::Module),
        of(Group::Part),
        of(Group::Symptom),
        of(Group::Method),
        d.has_links()
    );
    let odd: Vec<_> = d.components.iter().filter(|c| c.name == c.id).collect();
    println!("components without a name: {}", odd.len());

    if let Some(Ok(db)) = ClipDb::find(&data).map(|r| ClipDb::open(&r, "GB")) {
        for (b, n) in db.brands() {
            let with = n.iter().filter(|n| d.vehicle(n).is_some()).count();
            println!("brand {b}: {} vehicles, {with} with sheets", n.len());
        }
        let t = Instant::now();
        let names = FaultNames::read(&d, &db);
        let faults = d.entries(0..d.sheets.len());
        let faults: Vec<_> = faults.iter().filter(|e| !e.fault.is_empty()).collect();
        let named = |e: &&&ddt_clip::docs::Entry| {
            let v = &d.sheets[e.sheets[0]].vehicles;
            !names.get(e.component, &e.fault, &|x| x == v[0]).is_empty()
        };
        println!(
            "{} fault names in {:?}: {} of {} faults have one",
            names.len(),
            t.elapsed(),
            faults.iter().filter(named).count(),
            faults.len()
        );
        let known = |n: &str| db.vehicles.iter().find(|v| v.number() == n);
        for v in &d.vehicles {
            let t = Instant::now();
            let r = known(&v.number);
            let (mut linked, mut names) = (0, 0);
            if let Some(car) = r.and_then(|r| db.vehicle(r).ok()) {
                for f in &car.units {
                    if d.component_of(&f.unit.id).is_some() {
                        linked += 1;
                        names += db.fault_names(&f.unit).map_or(0, |n| n.len());
                    }
                }
            }
            println!(
                "  {} {:?} units linked {linked}, fault names {names}, {:?}",
                v.number,
                r.map(|r| (&r.name, &r.code)),
                t.elapsed()
            );
        }
    }

    // every sheet can be read, and nothing it says is lost
    let t = Instant::now();
    let next = AtomicUsize::new(0);
    let found: Mutex<BTreeMap<&str, (usize, String)>> = Mutex::default();
    let note = |what: &'static str, s: &str| {
        let mut f = found.lock().unwrap();
        let e = f.entry(what).or_insert_with(|| (0, s.to_string()));
        e.0 += 1;
    };
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(sheet) = d.sheets.get(i) else { break };
                let Ok(xml) = d.text(i) else {
                    note("not readable", &sheet.name);
                    continue;
                };
                let blocks = match read_sheet(&xml, &|h: Hint| format!("[{h:?}]")) {
                    Ok(b) => b,
                    Err(e) => {
                        note("broken", &format!("{} {e}", sheet.name));
                        continue;
                    }
                };
                note("sheets read", "");
                if blocks.len() < 2 {
                    note("empty", &sheet.name);
                }
                let all: Vec<String> = blocks
                    .iter()
                    .map(|b| format!("{} {}", b.text, b.cells.join(" ")))
                    .collect();
                let all = words(&all.join(" "));
                let doc = roxmltree::Document::parse(&xml).unwrap();
                for n in doc.descendants().filter(|n| n.is_text()) {
                    let t = words(n.text().unwrap_or(""));
                    if !all.contains(&t) {
                        note("text lost", &format!("{} {t}", sheet.name));
                    }
                }
                for (_, to) in blocks.iter().flat_map(|b| &b.links) {
                    match to {
                        Target::Step(_) => note("links to steps", ""),
                        Target::Sheet(n) => {
                            let near = d.linked(n, &|s| {
                                s.vehicles.iter().any(|v| sheet.vehicles.contains(v))
                            });
                            if near.is_empty() {
                                note("links to nothing", &format!("{} -> {n}", sheet.name));
                            } else {
                                note("links to sheets", "");
                            }
                        }
                    }
                }
            });
        }
    });
    for (what, (n, first)) in found.lock().unwrap().iter() {
        println!("{what}: {n}  {first}");
    }
    println!("all sheets in {:?}", t.elapsed());

    if !query.is_empty() {
        let t = Instant::now();
        let hits = d.search(&query, &|_| true, &|_| String::new());
        println!("\"{query}\": {} entries in {:?}", hits.len(), t.elapsed());
        for e in hits.iter().take(12) {
            println!(
                "  {} {} {}  {} sheets",
                d.components[e.component].name,
                fault_number(&e.fault),
                obd_code(&e.fault),
                e.sheets.len()
            );
        }
        let t = Instant::now();
        let done = AtomicUsize::new(0);
        let hits = d.search_texts(&query, &|_| true, &AtomicBool::new(false), &done);
        println!(
            "in the texts: {:?} entries in {:?}",
            hits.map(|h| h.len()),
            t.elapsed()
        );
    }
}
