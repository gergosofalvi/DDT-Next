//! Repair sheets, names for `ecu.zip` files and expected values, with a
//! made-up folder.

mod sample;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ddt_clip::db::ClipDb;
use ddt_clip::docs::{
    obd_code, read_sheet, typed_fault, BlockKind, Docs, FaultNames, Group, Hint, Sheet, Target,
};
use ddt_clip::expected::Expected;
use ddt_clip::names::Names;
use ddt_core::model::EcuFile;

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A module with five readings and five faults, made for version 4.
fn module() -> EcuFile {
    let reads: Vec<String> = (1..=5)
        .map(|i| {
            format!(r#"{{"name":"R{i}","sentbytes":"22100{i}","receivebyte_dataitems":{{"Value {i}":{{"firstbyte":4}}}}}}"#)
        })
        .collect();
    let data: Vec<String> = (1..=5)
        .map(|i| format!(r#""Value {i}":{{"bitscount":8,"scaled":true,"step":1,"unit":"V"}}"#))
        .collect();
    let faults: Vec<String> = (0..5)
        .map(|i| format!(r#"{{"name":"Lamp {i}","dtc":{},"dtctype":2}}"#, 0x9510 + i))
        .collect();
    let json = format!(
        r#"{{"ecuname":"Body","autoidents":[{{"diagversion":"4"}}],"devices":[{}],"requests":[{}],"data":{{{}}}}}"#,
        faults.join(","),
        reads.join(","),
        data.join(",")
    );
    EcuFile::from_json(json.as_bytes()).unwrap()
}

/// Two control units at address 26: the right one, and the same with other
/// names for another diagnostic version.
fn folder(name: &str) -> (Folder, EcuFile) {
    let root = std::env::temp_dir().join(format!("ddt-docs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let f = module();
    let unit = |id, version, prefix| sample::Unit {
        id,
        address: "26",
        version,
        file: &f,
        prefix,
    };
    sample::folder(&root, &[unit("901", 4, ""), unit("902", 9, "OTHER ")]);
    sample::docs(&root, "901");
    (Folder(root), f)
}

fn all(_: &Sheet) -> bool {
    true
}

#[test]
fn sheets_are_grouped_and_found() {
    let (f, _) = folder("find");
    let d = Docs::open(&Docs::find(&f.0).unwrap()).unwrap();
    let numbers: Vec<_> = d.vehicles.iter().map(|v| v.number.as_str()).collect();
    assert_eq!(numbers, ["001", "002"]);
    let parts: Vec<_> = d
        .components
        .iter()
        .map(|c| (c.name.as_str(), c.group))
        .collect();
    assert_eq!(
        parts,
        [
            ("Body computer", Group::Module),
            ("Headlight", Group::Part),
            ("Lights do not work", Group::Symptom)
        ]
    );
    // both vehicles have it: one sheet
    assert_eq!(d.sheets.len(), 6);
    assert_eq!(d.component_of("901"), Some(0));
    assert_eq!(d.component_of("902"), None);

    let nothing = |_: &Sheet| String::new();
    let find = |q: &str| {
        let l = d.search(q, &all, &nothing);
        l.iter()
            .map(|e| (e.component, e.fault.clone(), e.sheets.len()))
            .collect::<Vec<_>>()
    };
    let fault = (0, "951111".to_string(), 2);
    for q in ["9511", "9511-11", "b1511", "computer 9511"] {
        assert_eq!(find(q), std::slice::from_ref(&fault), "{q}");
    }
    assert_eq!(find("HEAD"), [(1, String::new(), 1)]);
    assert_eq!(find("9512"), []);
    assert_eq!(find("headlight 9511"), []);
    // what the application knows about a sheet counts as well
    let l = d.search("door lamp", &all, &|s| {
        if s.fault == "951111" {
            "Door lamp".into()
        } else {
            String::new()
        }
    });
    assert_eq!(l.len(), 1);
    // confirming comes before the diagnosis
    let kinds: Vec<_> = l[0].sheets.iter().map(|i| d.sheets[*i].kind).collect();
    assert_eq!(kinds, [104, 106]);

    // in the texts, one vehicle only, and stopped
    let done = AtomicUsize::new(0);
    let go = AtomicBool::new(false);
    let found = d
        .search_texts("moisture housing", &all, &go, &done)
        .unwrap();
    assert_eq!((found.len(), done.load(Ordering::Relaxed)), (1, 6));
    let second = |s: &Sheet| s.vehicles.contains(&1);
    let found = d.search_texts("happens", &second, &go, &done).unwrap();
    assert_eq!(found, []);
    let stop = AtomicBool::new(true);
    assert_eq!(d.search_texts("happens", &all, &stop, &done), None);
}

#[test]
fn fault_codes_in_any_spelling() {
    for (typed, code) in [
        ("5050", Some("5050")),
        ("5050-04", Some("505004")),
        ("c1050", Some("5050")),
        ("C1050-04", Some("505004")),
        ("P0120", Some("0120")),
        ("U0100", Some("C100")),
        ("C100", Some("C100")),
        ("P4000", None),
        ("door", None),
        ("face", None),
        ("ő123", None),
        ("12", None),
    ] {
        assert_eq!(typed_fault(typed).as_deref(), code, "{typed}");
    }
    assert_eq!(obd_code("951111"), "B1511");
    assert_eq!(obd_code(""), "");
}

#[test]
fn a_sheet_with_its_steps_and_links() {
    let (f, _) = folder("sheet");
    let d = Docs::open(&Docs::find(&f.0).unwrap()).unwrap();
    let at = d.sheets.iter().position(|s| s.kind == 106).unwrap();
    assert_eq!(d.applies(at), ["X00/A1/001", "X00/B2/002"]);
    let hint = |h: Hint| match h {
        Hint::Value(code, name, unit) => format!("[{code} {name} {unit}]"),
        _ => String::new(),
    };
    let b = read_sheet(&d.text(at).unwrap(), &hint).unwrap();
    let see: Vec<_> = b.iter().map(|b| (b.kind, b.text.as_str())).collect();
    assert_eq!(
        see,
        [
            (BlockKind::Title, "Passenger door lock: diagnosis"),
            (BlockKind::Step, "1. Check the supply"),
            (
                BlockKind::Text,
                "Connect the tool and look at [PR001 BATTERY VOLTAGE BODY]."
            ),
            (
                BlockKind::Caution,
                "Do not unplug the computer with the ignition on."
            ),
            (BlockKind::Item, "1. Clean the plug."),
            (BlockKind::Item, "2. Measure the resistance & note it."),
            (BlockKind::Question, "Is the supply correct?"),
            (BlockKind::Yes, "YES"),
            (BlockKind::Text, "Go to 2. Check the lamp"),
            (BlockKind::No, "NO"),
            (
                BlockKind::Text,
                "Repair the wiring, see Headlight · Checking the part"
            ),
            (BlockKind::Step, "2. Check the lamp"),
            (BlockKind::TableHead, ""),
            (BlockKind::TableRow, ""),
            (BlockKind::Text, "Not there: Relay · Checking the part"),
        ]
        .map(|(k, t)| (k, t))
    );
    assert_eq!(b[13].cells, ["1 and 2", "12 V"]);
    assert_eq!(b[8].links[0].1, Target::Step(11));
    let sheets = |i: usize| match &b[i].links[0].1 {
        Target::Sheet(n) => d.linked(n, &all).len(),
        _ => 99,
    };
    assert_eq!((sheets(10), sheets(14)), (1, 0));
    assert!(read_sheet("<servinfo><title>", &hint).is_err());
}

#[test]
fn names_only_from_the_right_control_unit() {
    let (f, file) = folder("names");
    let db = ClipDb::open(&ClipDb::find(&f.0).unwrap(), "GB").unwrap();
    let go = AtomicBool::new(false);
    let n = Names::find(&db, &file, "26", &go).unwrap();
    assert_eq!(n.units, ["901"]);
    assert_eq!(n.faults[&0x9511].label, "LAMP 1 CIRCUIT");
    let v = &n.values["Value 2"];
    assert_eq!(
        (v.label.as_str(), v.unit.as_str(), v.code.as_str()),
        ("VALUE 2", "V", "PR002")
    );
    assert_eq!(v.limits, Some((0.0, 200.0)));
    assert_eq!((n.faults.len(), n.values.len()), (5, 5));

    // no version to go by: both fit, they do not agree, so no names
    let mut open = file.clone();
    open.autoidents.clear();
    let n = Names::find(&db, &open, "26", &go).unwrap();
    assert_eq!((n.units.len(), n.is_empty()), (2, true));
    // most faults and values of the units are not in the file
    let mut other = file.clone();
    other
        .devices
        .iter_mut()
        .skip(2)
        .for_each(|d| d.dtc += 0x100);
    other.requests.truncate(2);
    assert_eq!(Names::find(&db, &other, "26", &go), Some(Names::default()));
    assert_eq!(Names::find(&db, &file, "27", &go), Some(Names::default()));
    assert_eq!(Names::find(&db, &file, "26", &AtomicBool::new(true)), None);

    let d = Docs::open(&Docs::find(&f.0).unwrap()).unwrap();
    let names = FaultNames::read(&d, &db);
    assert_eq!(names.get(0, "951111", &|v| v == 0), "LAMP 1 CIRCUIT");
    // the folder has no list for the second vehicle
    assert_eq!(names.get(0, "951111", &|v| v == 1), "");
}

#[test]
fn expected_values_need_the_number_and_the_name() {
    let (f, _) = folder("expected");
    let d = Docs::open(&Docs::find(&f.0).unwrap()).unwrap();
    let e = Expected::read(&d);
    assert_eq!(e.len(), 2);
    let l = e.get("PR005", "LOCK SPEED LIMIT", Some("001"));
    assert_eq!(l.len(), 1);
    assert_eq!(
        (l[0].value.as_str(), l[0].condition.as_str()),
        ("5 < X < 20 km/h", "Ignition on")
    );
    assert!(e
        .get("PR005", "ENGINE SPEED OF THE GEARBOX INPUT", None)
        .is_empty());
    assert!(e.get("PR005", "LEFT DOOR", None).is_empty());
    assert!(e.get("PR006", "LOCK SPEED", None).is_empty());
}
