//! Runs against a real `ecu.zip` when DDT_NEXT_DATA points at its folder:
//!   DDT_NEXT_DATA=/path/to/dir cargo test -p ddt-core --release --test real_ecu_zip -- --nocapture

use ddt_core::EcuDatabase;

#[test]
fn every_ecu_file_and_layout_parses() {
    let Ok(dir) = std::env::var("DDT_NEXT_DATA") else {
        eprintln!("DDT_NEXT_DATA not set, skipping");
        return;
    };
    let db = EcuDatabase::load_dir(std::path::Path::new(&dir)).expect("load db");
    let mut hrefs: Vec<&str> = db.targets.iter().map(|t| t.href.as_str()).collect();
    hrefs.sort();
    hrefs.dedup();
    let (mut ecus, mut layouts, mut screens, mut decoded) = (0, 0, 0, 0usize);
    let mut errors = Vec::new();
    for href in &hrefs {
        match db.open_ecu_file(href) {
            Ok(ecu) => {
                ecus += 1;
                for r in &ecu.requests {
                    if let Ok(v) = ecu.decode_reply(r, &r.replybytes) {
                        decoded += v.len();
                    }
                }
            }
            Err(e) => errors.push(format!("{href}: {e}")),
        }
        match db.open_layout(href) {
            Ok(l) => {
                layouts += 1;
                screens += l.screens.len();
            }
            Err(ddt_core::DatabaseError::NotFound(_)) => {}
            Err(e) => errors.push(format!("{href}.layout: {e}")),
        }
    }
    eprintln!(
        "{} hrefs, {ecus} ECU files, {layouts} layouts, {screens} screens, {decoded} values decoded, {} errors",
        hrefs.len(),
        errors.len()
    );
    assert!(
        errors.is_empty(),
        "{}",
        errors[..errors.len().min(20)].join("\n")
    );
}
