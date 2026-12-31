//! Names of the CLIP folder for ecu.zip files:
//! `cargo run --release -p ddt-clip --example names_check -- <ecu.zip folder> <folder with CLIP> <language> <file>...`

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use ddt_clip::db::ClipDb;
use ddt_clip::docs::Docs;
use ddt_clip::expected::Expected;
use ddt_clip::names::Names;
use ddt_core::EcuDatabase;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let ecus = EcuDatabase::load_dir(a[0].as_ref()).expect("ecu.zip");
    let root = ClipDb::find(a[1].as_ref()).expect("CLIP");
    let db = ClipDb::open(&root, &a[2]).expect("CLIP");
    let docs = Docs::find(a[1].as_ref()).map(|r| Docs::open(&r).expect("sheets"));
    let now = Instant::now();
    let expected = docs.as_ref().map(Expected::read).unwrap_or_default();
    println!("{} expected values, {:?}", expected.len(), now.elapsed());
    for name in &a[3..] {
        let Some(t) = ecus.targets.iter().find(|t| t.href.contains(name)) else {
            println!("{name}: not in ecu.zip");
            continue;
        };
        let f = ecus.open_ecu_file(&t.href).expect("file");
        let now = Instant::now();
        let n = Names::find(&db, &f, &t.addr, &AtomicBool::new(false)).expect("not stopped");
        println!(
            "{} @{}: units {:?}, faults {} of {}, values {} of {}, {:?}",
            t.href,
            t.addr,
            n.units,
            n.faults.len(),
            f.devices.len(),
            n.values.len(),
            f.data.len(),
            now.elapsed()
        );
        let mut l: Vec<_> = n.faults.iter().collect();
        l.sort_by_key(|x| x.0);
        for (c, note) in l.iter().step_by((l.len() / 6).max(1)) {
            let d = f.devices.iter().find(|d| d.dtc == i64::from(**c));
            let d = d.map(|d| d.name.as_str());
            println!("    {c:04X} {} = {}", d.unwrap_or(""), note.label);
        }
        let mut l: Vec<_> = n.values.iter().collect();
        l.sort_by_key(|x| x.0);
        for (c, note) in l.iter().step_by((l.len() / 8).max(1)) {
            println!("    {c} = {} [{}] {}", note.label, note.code, note.unit);
        }
        let known: Vec<_> = l
            .iter()
            .map(|(c, n)| (c, n, expected.get(&n.code, &n.original, None)))
            .filter(|x| !x.2.is_empty())
            .collect();
        println!("  expected: {} of {}", known.len(), l.len());
        for (c, n, r) in known.iter().step_by((known.len() / 5).max(1)) {
            println!("    {c} [{}] {}", n.code, n.original);
            for r in r.iter().take(3) {
                println!("        {} | {} | {}", r.name, r.condition, r.value);
            }
        }
    }
}
