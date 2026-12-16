//! ELM327 driver against an emulated adapter, and the scan against the
//! simulated bus.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ddt_transport::elm::Elm327;
use ddt_transport::link::Link;
use ddt_transport::scan::scan_can;
use ddt_transport::session::{CanSpeed, DiagSession, SessionError, TransportError};
use ddt_transport::sim::SimTransport;

/// Emulates an ELM327 (echo on) with one ECU that answers 22 F1 90 with a VIN
/// over three frames.
struct MockElm {
    pending: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Link for MockElm {
    fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.log.lock().unwrap().push(line.to_string());
        let up = line.to_uppercase();
        let body = if up == "ATZ" {
            "\n\nELM327 v1.5\n".to_string()
        } else if up == "ATI" {
            "ELM327 v1.5\n".to_string()
        } else if up.starts_with("AT") {
            "OK\n".to_string()
        } else if up == "0322F190" {
            "101462F190565846\n2131524E3030303030\n2231323334353637\n".to_string()
        } else if up.starts_with("0210") {
            "0250C0\n".to_string()
        } else if up == "021001" {
            "025001\n".to_string()
        } else {
            "NO DATA\n".to_string()
        };
        self.pending = format!("{up}\n{body}\n");
        Ok(())
    }
    fn read_prompt(&mut self, _t: Duration) -> Result<String, TransportError> {
        Ok(std::mem::take(&mut self.pending))
    }
    fn describe(&self) -> String {
        "mock".into()
    }
}

#[test]
fn elm_reads_multi_frame_vin_and_blocks_writes() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let link = MockElm {
        pending: String::new(),
        log: log.clone(),
    };
    let elm = Elm327::connect(Box::new(link)).unwrap();
    let mut s = DiagSession::new(Box::new(elm));
    assert!(s.version().contains("ELM327"));
    s.select_can("UCH", "745", "765", CanSpeed::K500).unwrap();
    let r = s.request_hex("22F190").unwrap();
    assert_eq!(&r[..3], &[0x62, 0xF1, 0x90]);
    assert_eq!(r.len(), 0x14);

    // A write in read-only mode: refused, and nothing new goes to the adapter.
    let before = log.lock().unwrap().len();
    assert_eq!(
        s.request_hex("2EF19041"),
        Err(SessionError::Blocked { service: 0x2E })
    );
    assert_eq!(log.lock().unwrap().len(), before);

    let sent = log.lock().unwrap().clone();
    assert!(sent.contains(&"AT CAF0".to_string()));
    assert!(sent.contains(&"AT SH 745".to_string()));
    assert!(sent.contains(&"AT CRA 765".to_string()));
    assert!(sent.contains(&"AT SP 6".to_string()));
}

#[test]
fn demo_scan_finds_the_simulated_ecus() {
    let mut dnat = BTreeMap::new();
    let mut snat = BTreeMap::new();
    for (i, a) in ["01", "04", "13", "26", "51", "62", "7A", "2C"]
        .iter()
        .enumerate()
    {
        dnat.insert(a.to_string(), format!("7{i:02X}"));
        snat.insert(a.to_string(), format!("6{i:02X}"));
    }
    let mut s = DiagSession::new(Box::new(SimTransport::new(&dnat, &snat)));
    let addrs: Vec<String> = dnat.keys().cloned().collect();
    let ids = |a: &str| Some((dnat.get(a)?.clone(), snat.get(a)?.clone()));
    let mut steps = 0;
    let found = scan_can(&mut s, &addrs, &ids, &mut |_, _, _, _| {
        steps += 1;
        true
    });
    let got: Vec<&str> = found.iter().map(|f| f.addr.as_str()).collect();
    assert_eq!(got, vec!["01", "04", "13", "26", "51", "62", "7A"]);
    let a26 = found.iter().find(|f| f.addr == "26").unwrap();
    assert_eq!(a26.diagversion, "8");
    assert_eq!(a26.soft, "1426");
    assert!(steps > addrs.len());
    // The scan only used read services.
    for t in s.drain_trace() {
        assert_ne!(t.kind, ddt_transport::TraceKind::Blocked);
    }
}
