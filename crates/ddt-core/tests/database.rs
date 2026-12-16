use std::io::Write;

use ddt_core::{EcuDatabase, IdentMatch, Protocol, SafetyPolicy, SafetyVerdict};

fn make_zip(dir: &std::path::Path) {
    let ecu = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/dummy_ecu_can.json"
    ))
    .unwrap();
    let db = r#"{
      "JSON_ECU.json": {"group":"Injection","protocol":"CAN","projects":["X61","X95"],"address":"7A",
        "ecuname":"JSON_ECU","autoidents":[{"diagnostic_version":"10","supplier_code":"ABC","soft_version":"1234","version":"01"},
                                           {"diagnostic_version":"10","supplier_code":"ABC","soft_version":"1234","version":"05"}]},
      "DOIP_ECU.json": {"group":"Gateway","protocol":"","projects":["XJK"],"address":"E0","ecuname":"DOIP","autoidents":[]}
    }"#;
    let f = std::fs::File::create(dir.join("ecu.zip")).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let o = zip::write::SimpleFileOptions::default();
    z.start_file("db.json", o).unwrap();
    z.write_all(db.as_bytes()).unwrap();
    z.start_file("JSON_ECU.json", o).unwrap();
    z.write_all(&ecu).unwrap();
    // a hostile entry name must never matter: we never extract
    z.start_file("../../evil.json", o).unwrap();
    z.write_all(b"{}").unwrap();
    z.finish().unwrap();
}

fn tmpdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ddt-core-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn loads_zip_identifies_and_decodes() {
    let dir = tmpdir("zip");
    make_zip(&dir);
    let db = EcuDatabase::load_dir(&dir).unwrap();
    assert_eq!(db.numecu, 2);
    assert_eq!(db.available_addr_can, vec!["7A".to_string()]);
    assert_eq!(
        db.addr_group_mapping.get("7A").map(String::as_str),
        Some("Injection")
    );
    assert!(db.targets.iter().any(|t| t.protocol == Protocol::Doip));

    match db.identify("CAN", "7A", "10", "ABC", "1234", "01").unwrap() {
        IdentMatch::Exact(t) => assert_eq!(t.href, "JSON_ECU.json"),
        m => panic!("expected exact, got {m:?}"),
    }
    match db.identify("CAN", "7A", "10", "ABC", "1234", "04").unwrap() {
        IdentMatch::Approximate(t) => assert_eq!(t.version, "05"),
        m => panic!("expected approximate, got {m:?}"),
    }
    assert!(db
        .identify("KWP", "7A", "10", "ABC", "1234", "01")
        .is_none());

    let ecu = db.open_ecu_file("JSON_ECU.json").unwrap();
    assert_eq!(ecu.ecuname, "JSON_ECU");
    assert_eq!(ecu.protocol(), "CAN");
    let req = ecu.request("ReadVIN").unwrap();
    let vin_hex: String = "VF1RFB00X12345678"
        .bytes()
        .map(|b| format!("{b:02X} "))
        .collect();
    let values = ecu
        .decode_reply(req, &format!("62 F1 90 {vin_hex}"))
        .unwrap();
    // firstbyte 1 => decodes from the start of the reply, as in Python
    assert!(values["VIN"].is_some());

    // the built request still goes through the safety policy
    let stream = ecu.build_request_stream(req, &[]).unwrap().join(" ");
    assert_eq!(
        SafetyPolicy::read_only().check(&stream),
        SafetyVerdict::Allowed
    );

    assert!(!std::env::temp_dir().join("evil.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
