//! The whole way: application side, helper process, DLL calls and the device
//! logic, against the driver in `examples/fake_driver.rs`.

use std::path::{Path, PathBuf};

use ddt_j2534::client::Client;
use ddt_j2534::Error;

const HELPER: &str = env!("CARGO_BIN_EXE_ddt-next-j2534-x86");

fn driver() -> PathBuf {
    let name = format!(
        "{}fake_driver{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    // cargo test builds the examples too
    let dll = Path::new(HELPER).with_file_name("examples").join(name);
    assert!(dll.is_file(), "{} is missing", dll.display());
    dll
}

fn open() -> Client {
    Client::start(Path::new(HELPER), &driver()).unwrap()
}

#[test]
fn versions_voltage_and_protocol() {
    let mut c = open();
    let v = c.versions();
    assert_eq!(
        (v.firmware.as_str(), v.dll.as_str(), v.api.as_str()),
        ("1.23", "4.56", "04.04")
    );
    assert_eq!(c.battery(), Ok(12.34));
    assert_eq!(c.protocol(), Ok(None));
    c.select("745", "765", Some(500_000)).unwrap();
    let p = c.protocol().unwrap().unwrap();
    assert_eq!(p, "ISO 15765 (CAN 500 kbit/s, 11-bit)");
    c.close();
}

#[test]
fn requests_and_answers() {
    let mut c = open();
    assert!(matches!(c.exchange(&[0x3E]), Err(Error::Failed(_)))); // nothing selected
    c.select("745", "765", Some(500_000)).unwrap();
    // response pending, then the answer
    assert_eq!(c.exchange(&[0x10, 0xC0]), Ok(vec![0x50, 0xC0]));
    // several frames
    let vin = c.exchange(&[0x22, 0xF1, 0x90]).unwrap();
    assert_eq!(&vin[3..], b"VF1RMN00000001234");
    // a late answer to the request before is skipped
    let a = c.exchange(&[0x22, 0xF1, 0x91]);
    assert_eq!(a, Ok(vec![0x62, 0xF1, 0x91, 0x01]));
    // refused by the module
    assert_eq!(c.exchange(&[0x19, 0x02]), Ok(vec![0x7F, 0x19, 0x11]));
    // no answer; the interface still works afterwards
    assert_eq!(c.exchange(&[0x21, 0x80]), Err(Error::NoAnswer));
    // what the driver prints does not disturb the protocol
    assert_eq!(c.exchange(&[0x22, 0xF1, 0x92]), Err(Error::NoAnswer));
    assert_eq!(c.exchange(&[0x10, 0xC0]), Ok(vec![0x50, 0xC0]));
}

#[test]
fn the_longest_request_and_no_longer() {
    let mut c = open();
    c.select("745", "765", Some(500_000)).unwrap();
    let mut w = vec![0x2E, 0x12, 0x34];
    w.resize(4095, 0xAA);
    assert_eq!(c.exchange(&w), Ok(vec![0x6E, 0x12, 0x34, 0x0F, 0xFC]));
    w.push(0);
    assert!(matches!(c.exchange(&w), Err(Error::Failed(_))));
}

#[test]
fn changes_module_identifier_length_and_speed() {
    let mut c = open();
    for _ in 0..2 {
        c.select("745", "765", Some(500_000)).unwrap();
        assert_eq!(c.exchange(&[0x10, 0xC0]), Ok(vec![0x50, 0xC0]));
        // nobody there: the filter moves, the channel stays
        c.select("746", "766", Some(500_000)).unwrap();
        assert_eq!(c.exchange(&[0x10, 0xC0]), Err(Error::NoAnswer));
        c.select("18DA10F1", "18DAF110", Some(500_000)).unwrap();
        assert_eq!(c.exchange(&[0x10, 0xC0]), Ok(vec![0x50, 0xC0]));
        // speed unknown: found by trying
        c.select("7E0", "7E8", None).unwrap();
        assert!(c.protocol().unwrap().unwrap().contains("250"));
        assert_eq!(c.exchange(&[0x10, 0xC0]), Ok(vec![0x50, 0xC0]));
    }
    assert!(c.select("xyz", "765", None).is_err());
}

#[test]
fn an_unplugged_interface_and_a_crashed_driver_are_lost() {
    for request in [[0x22, 0xDE, 0xAF], [0x22, 0xDE, 0xAD]] {
        let mut c = open();
        c.select("745", "765", Some(500_000)).unwrap();
        assert!(matches!(c.exchange(&request), Err(Error::Lost(_))));
        // and stay lost
        let again = c.exchange(&[0x10, 0xC0]);
        assert!(matches!(again, Err(Error::Lost(_))), "{again:?}");
    }
}

#[test]
fn a_file_that_is_no_driver() {
    let r = Client::start(Path::new(HELPER), Path::new(HELPER));
    assert!(matches!(r, Err(Error::Open(_))));
}
