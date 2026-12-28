//! Connection worker: owns the [`DiagSession`] on its own thread so the
//! window never blocks on the adapter. The UI sends [`Cmd`]s and receives
//! [`Evt`]s; every request still goes through the session's safety policy.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use ddt_core::SafetyMode;
use ddt_transport::ble::{scan_devices, BleDevice, BleLink};
use ddt_transport::diag::{self, Diagnostics};
use ddt_transport::elm::Elm327;
use ddt_transport::j2534::J2534;
use ddt_transport::link::{Link, SerialLink, TcpLink};
use ddt_transport::scan::{scan_can, RawIdent};
use ddt_transport::session::{CanSpeed, DiagSession, SessionError};
use ddt_transport::sim::SimTransport;
use ddt_transport::{AdapterKind, AdapterProfile, Trace, BAUD_AUTO};

pub enum Cmd {
    Open(AdapterProfile),
    Check(AdapterProfile),
    /// (address, tx id, rx id)
    Scan(Vec<(String, String, String)>),
    Select {
        label: String,
        tx: String,
        rx: String,
        speed: CanSpeed,
    },
    Request {
        tag: u64,
        bytes: Vec<u8>,
        /// the user confirmed this very request (see `SafetyPolicy::danger`)
        confirmed: bool,
    },
    Sleep(u64),
    BleScan,
    /// read the supply voltage
    Voltage,
    /// adapter diagnostics, on the open session or on this profile
    Diagnose(Option<AdapterProfile>),
    Mode(SafetyMode),
    /// several requests that belong together, such as a restore
    Job(Job),
    Close,
}

/// Work with the open session on the connection thread. It hands its results
/// over itself (see `post` in the main module). The session is None when
/// nothing is connected.
pub type Job = Box<dyn FnOnce(Option<&mut DiagSession>, &JobEnv) + Send>;

/// What a [`Job`] can use besides the session.
pub struct JobEnv<'a> {
    stop: &'a AtomicBool,
    flush: &'a dyn Fn(&mut DiagSession),
    mode: SafetyMode,
}

impl JobEnv<'_> {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Show what was sent and received so far in the log.
    pub fn flush(&self, s: &mut DiagSession) {
        (self.flush)(s);
    }

    /// Mode of the open session, for a session a job opens itself (demo).
    pub fn mode(&self) -> SafetyMode {
        self.mode
    }

    /// Wait; false as soon as the user stops the job.
    pub fn wait(&self, ms: u64) -> bool {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        loop {
            if self.stopped() {
                return false;
            }
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
    }
}

pub enum Evt {
    /// (adapter version, port and speed)
    Opened(Result<(String, String), String>),
    Voltage(Option<f32>),
    Diagnosed(Result<Diagnostics, String>),
    Checked {
        ok: bool,
        text: String,
    },
    Trace(Vec<Trace>),
    ScanProgress {
        done: usize,
        total: usize,
        addr: String,
    },
    ScanDone(Vec<RawIdent>),
    Reply {
        tag: u64,
        result: Result<Vec<u8>, SessionError>,
    },
    BleDevices(Result<Vec<BleDevice>, String>),
    /// the adapter went away; the session is over
    Lost(String),
    Closed,
}

pub struct Conn {
    tx: Sender<Cmd>,
    pub rx: Receiver<Evt>,
    pub stop_scan: Arc<AtomicBool>,
    stop_job: Arc<AtomicBool>,
}

fn open_link(p: &AdapterProfile) -> Result<Box<dyn Link>, String> {
    if p.kind.uses_tcp() {
        let addr = if p.port.trim().is_empty() {
            "192.168.0.10:35000".to_string()
        } else {
            p.port.trim().to_string()
        };
        TcpLink::open(&addr, Duration::from_secs(4))
            .map(|l| Box::new(l) as Box<dyn Link>)
            .map_err(|e| e.to_string())
    } else if p.kind.uses_serial() {
        if p.port.is_empty() {
            return Err("no serial port selected".into());
        }
        let link = if p.baud == BAUD_AUTO {
            SerialLink::open_auto(&p.port, &p.kind.auto_bauds()).map(|(l, _)| l)
        } else {
            SerialLink::open(&p.port, p.baud)
        };
        link.map(|l| Box::new(l) as Box<dyn Link>)
            .map_err(|e| e.to_string())
    } else if p.kind.uses_ble() {
        BleLink::open(&p.port)
            .map(|l| Box::new(l) as Box<dyn Link>)
            .map_err(|e| e.to_string())
    } else {
        Err(format!("{} is not available yet", p.kind.label()))
    }
}

/// Connect to the adapter of this profile.
fn open_session(p: &AdapterProfile) -> Result<DiagSession, String> {
    if p.kind.uses_j2534() {
        let j = J2534::open(&p.port).map_err(|e| e.to_string())?;
        return Ok(DiagSession::new(Box::new(j)));
    }
    let elm = Elm327::connect(open_link(p)?).map_err(|e| e.to_string())?;
    Ok(DiagSession::new(Box::new(elm)))
}

impl Conn {
    pub fn spawn(
        dnat: BTreeMap<String, String>,
        snat: BTreeMap<String, String>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (tx, crx) = channel::<Cmd>();
        let (etx, rx) = channel::<Evt>();
        let stop_scan = Arc::new(AtomicBool::new(false));
        let stop = stop_scan.clone();
        let stop_job = Arc::new(AtomicBool::new(false));
        let job_stop = stop_job.clone();
        std::thread::Builder::new()
            .name("ddt-conn".into())
            .spawn(move || {
                let mut session: Option<DiagSession> = None;
                let mut mode = SafetyMode::ReadOnly;
                let send = |e: Evt| {
                    let _ = etx.send(e);
                    notify();
                };
                let flush = |s: &mut DiagSession| {
                    let t = s.drain_trace();
                    if !t.is_empty() {
                        let _ = etx.send(Evt::Trace(t));
                        notify();
                    }
                };
                while let Ok(cmd) = crx.recv() {
                    match cmd {
                        Cmd::Open(p) => {
                            if let Some(mut s) = session.take() {
                                s.close();
                            }
                            let opened = if p.kind == AdapterKind::Demo {
                                Ok(DiagSession::new(Box::new(SimTransport::new(&dnat, &snat))))
                            } else {
                                open_session(&p)
                            };
                            match opened {
                                Ok(mut s) => {
                                    s.set_mode(mode);
                                    // the port and its speed too: "Auto" found it
                                    let v = (s.version(), s.describe());
                                    session = Some(s);
                                    send(Evt::Opened(Ok(v)));
                                }
                                Err(e) => send(Evt::Opened(Err(e))),
                            }
                        }
                        Cmd::Check(p) => match open_session(&p) {
                            Ok(mut s) => {
                                let mut parts = vec![s.version(), s.describe()];
                                if let Ok(v) = s.adapter_info("AT@1") {
                                    if !v.is_empty() && !v.contains('?') {
                                        parts.push(v);
                                    }
                                }
                                if let Ok(v) = s.adapter_info("ATRV") {
                                    if !v.is_empty() && !v.contains('?') {
                                        parts.push(v);
                                    }
                                }
                                s.close();
                                flush(&mut s);
                                send(Evt::Checked {
                                    ok: true,
                                    text: parts.join(" · "),
                                });
                            }
                            Err(e) => send(Evt::Checked { ok: false, text: e }),
                        },
                        Cmd::Scan(targets) => {
                            stop.store(false, Ordering::SeqCst);
                            let Some(s) = session.as_mut() else {
                                send(Evt::ScanDone(Vec::new()));
                                continue;
                            };
                            let addrs: Vec<String> =
                                targets.iter().map(|(a, _, _)| a.clone()).collect();
                            let map: BTreeMap<String, (String, String)> =
                                targets.into_iter().map(|(a, t, r)| (a, (t, r))).collect();
                            let ids = |a: &str| map.get(a).cloned();
                            let stop2 = stop.clone();
                            let found = scan_can(s, &addrs, &ids, &mut |s, done, total, addr| {
                                // the previous address's TX/RX first, then the next one
                                flush(s);
                                let _ = etx.send(Evt::ScanProgress {
                                    done,
                                    total,
                                    addr: addr.to_string(),
                                });
                                notify();
                                !stop2.load(Ordering::SeqCst) && s.lost().is_none()
                            });
                            flush(s);
                            send(Evt::ScanDone(found));
                        }
                        Cmd::Select {
                            label,
                            tx,
                            rx,
                            speed,
                        } => {
                            if let Some(s) = session.as_mut() {
                                let _ = s.select_can(&label, &tx, &rx, speed);
                                flush(s);
                            }
                        }
                        Cmd::Request {
                            tag,
                            bytes,
                            confirmed,
                        } => {
                            let result = match session.as_mut() {
                                Some(s) => {
                                    let r = if confirmed {
                                        s.request_confirmed(&bytes)
                                    } else {
                                        s.request(&bytes)
                                    };
                                    flush(s);
                                    r
                                }
                                None => Err(SessionError::Transport(
                                    ddt_transport::TransportError::Open("not connected".into()),
                                )),
                            };
                            send(Evt::Reply { tag, result });
                        }
                        Cmd::BleScan => {
                            send(Evt::BleDevices(scan_devices(8).map_err(|e| e.to_string())))
                        }
                        Cmd::Voltage => {
                            if let Some(s) = session.as_mut() {
                                let v = s.voltage();
                                send(Evt::Voltage(v));
                            }
                        }
                        Cmd::Diagnose(p) => {
                            let r = match (session.as_mut(), p) {
                                (Some(s), None) => {
                                    let r = diag::run(s).map_err(|e| e.to_string());
                                    flush(s);
                                    r
                                }
                                (_, Some(p)) => open_session(&p).and_then(|mut s| {
                                    let r = diag::run(&mut s).map_err(|e| e.to_string());
                                    s.close();
                                    flush(&mut s);
                                    r
                                }),
                                (None, None) => Err("not connected".into()),
                            };
                            send(Evt::Diagnosed(r));
                        }
                        Cmd::Job(job) => {
                            let env = JobEnv {
                                stop: &job_stop,
                                flush: &flush,
                                mode,
                            };
                            job(session.as_mut(), &env);
                            if let Some(s) = session.as_mut() {
                                flush(s);
                            }
                        }
                        Cmd::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms.min(10_000))),
                        Cmd::Mode(m) => {
                            mode = m;
                            if let Some(s) = session.as_mut() {
                                s.set_mode(m);
                            }
                        }
                        Cmd::Close => {
                            if let Some(mut s) = session.take() {
                                s.close();
                                flush(&mut s);
                            }
                            send(Evt::Closed);
                        }
                    }
                    if let Some(why) = session.as_ref().and_then(|s| s.lost()).map(String::from) {
                        session = None;
                        send(Evt::Lost(why));
                    }
                }
            })
            .expect("spawn connection thread");
        Self {
            tx,
            rx,
            stop_scan,
            stop_job,
        }
    }

    /// Start a job. Jobs run one after the other; the application starts one
    /// only when no other is running.
    pub fn job(&self, f: impl FnOnce(Option<&mut DiagSession>, &JobEnv) + Send + 'static) {
        self.stop_job.store(false, Ordering::SeqCst);
        self.send(Cmd::Job(Box::new(f)));
    }

    /// Ask the running job to stop.
    pub fn stop_job(&self) {
        self.stop_job.store(true, Ordering::SeqCst);
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}
