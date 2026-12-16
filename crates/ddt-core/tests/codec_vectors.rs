//! Codec regression vectors: fixed inputs and the expected encoded and
//! decoded results (tests/fixtures/codec_vectors.json).

use ddt_core::codec::{get_display_value, set_value};
use ddt_core::{DataItem, EcuData, Endian};
use serde_json::Value;

fn load() -> Value {
    let raw = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/codec_vectors.json"
    ))
    .unwrap();
    serde_json::from_slice(&raw).unwrap()
}

fn data(v: &Value) -> EcuData {
    serde_json::from_value(v.clone()).unwrap()
}
fn item(v: &Value) -> DataItem {
    serde_json::from_value(v.clone()).unwrap()
}

#[test]
fn decode_matches_python() {
    let g = load();
    let mut fails = Vec::new();
    let cases = g["decode"].as_array().unwrap();
    for (i, c) in cases.iter().enumerate() {
        let d = data(&c["def"]);
        let it = item(&c["item"]);
        let e = Endian::from_db(c["ecu_endian"].as_str().unwrap());
        let got = get_display_value(&d, c["frame"].as_str().unwrap(), &it, e);
        let want = c["expect"].as_str().map(str::to_string);
        if got != want {
            fails.push(format!("#{i}: got {got:?} want {want:?} case {c}"));
        }
    }
    assert!(
        fails.is_empty(),
        "{} of {} decode mismatches:\n{}",
        fails.len(),
        cases.len(),
        fails[..fails.len().min(15)].join("\n")
    );
}

#[test]
fn encode_matches_python_and_rejects_corrupting_inputs() {
    let g = load();
    let mut fails = Vec::new();
    let cases = g["encode"].as_array().unwrap();
    for (i, c) in cases.iter().enumerate() {
        let d = data(&c["def"]);
        let it = item(&c["item"]);
        let e = Endian::from_db(c["ecu_endian"].as_str().unwrap());
        let mut frame: Vec<String> = serde_json::from_value(c["frame"].clone()).unwrap();
        let r = set_value(&d, c["value"].as_str().unwrap(), &mut frame, &it, e);
        let valid = c["valid"].as_bool().unwrap();
        match (valid, r) {
            (true, Ok(())) => {
                let want: Vec<String> = serde_json::from_value(c["expect"].clone()).unwrap();
                if frame != want {
                    fails.push(format!("#{i}: frame {frame:?} want {want:?} case {c}"));
                }
            }
            (true, Err(err)) => fails.push(format!("#{i}: rejected valid input: {err} case {c}")),
            (false, Ok(())) => fails.push(format!(
                "#{i}: accepted invalid input, frame {frame:?} case {c}"
            )),
            (false, Err(_)) => {}
        }
    }
    assert!(
        fails.is_empty(),
        "{} of {} encode mismatches:\n{}",
        fails.len(),
        cases.len(),
        fails[..fails.len().min(15)].join("\n")
    );
}
