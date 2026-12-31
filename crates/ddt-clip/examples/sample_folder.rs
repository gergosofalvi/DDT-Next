//! Make a small made-up CLIP folder for the sample `ecu.zip` of
//! `tools/make_sample_db.py`, for screenshots and for trying things out:
//! `cargo run -p ddt-clip --example sample_folder -- <folder with ecu.zip>`

#[path = "../tests/sample/mod.rs"]
mod sample;

use ddt_core::EcuDatabase;

fn main() {
    let dir = std::env::args().nth(1).expect("folder with ecu.zip");
    let ecus = EcuDatabase::load_dir(dir.as_ref()).expect("ecu.zip");
    let files: Vec<_> = ecus
        .targets
        .iter()
        .map(|t| (t.addr.clone(), ecus.open_ecu_file(&t.href).expect("file")))
        .collect();
    let ids: Vec<String> = (1..=files.len()).map(|i| format!("90{i}")).collect();
    let units: Vec<_> = files
        .iter()
        .zip(&ids)
        .map(|((address, file), id)| sample::Unit {
            id,
            address,
            version: 4,
            file,
            prefix: "",
        })
        .collect();
    sample::folder(dir.as_ref(), &units);
    let body = files.iter().position(|(a, _)| a == "26").unwrap_or(0);
    sample::docs(dir.as_ref(), &ids[body]);
}
