//! Byte links to an ELM327-style adapter.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::{AdapterKind, TransportError};

/// A text link to an adapter that ends each answer with the `>` prompt.
pub trait Link: Send {
    /// Send one command line (the `\r` is added here).
    fn send_line(&mut self, line: &str) -> Result<(), TransportError>;
    /// Read until the `>` prompt or the timeout. Returns the text without the
    /// prompt, with `\r` turned into `\n`. On timeout the text read so far is
    /// returned with `TIMEOUT` appended, like DDT4All.
    fn read_prompt(&mut self, timeout: Duration) -> Result<String, TransportError>;
    fn describe(&self) -> String;
}

/// A read or write that failed for good: the adapter is gone.
fn lost(e: std::io::Error) -> TransportError {
    TransportError::Disconnected(e.to_string())
}

/// `eof`: a read of 0 bytes means that the other end closed the link (TCP).
fn read_until_prompt<R: Read + ?Sized>(
    r: &mut R,
    timeout: Duration,
    eof: bool,
) -> Result<String, TransportError> {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        match r.read(&mut buf) {
            Ok(0) if eof => {
                return Err(TransportError::Disconnected("closed by the adapter".into()));
            }
            Ok(0) => {
                if start.elapsed() > timeout {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.contains(&b'>') {
                    let text = String::from_utf8_lossy(&out).replace('\r', "\n");
                    let cut = text.find('>').unwrap_or(text.len());
                    return Ok(text[..cut].to_string());
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                if start.elapsed() > timeout {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(lost(e)),
        }
        if start.elapsed() > timeout {
            break;
        }
    }
    let mut text = String::from_utf8_lossy(&out).replace('\r', "\n");
    text.push_str("TIMEOUT");
    Ok(text)
}

/// USB adapters and Bluetooth (SPP) adapters: both are serial ports.
pub struct SerialLink {
    port: Box<dyn serialport::SerialPort>,
    name: String,
}

impl SerialLink {
    pub fn open(path: &str, baud: u32) -> Result<Self, TransportError> {
        let port = serialport::new(path, baud)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| TransportError::Open(format!("{path}: {e}")))?;
        Ok(Self {
            port,
            name: format!("{path} @ {baud}"),
        })
    }

    /// Open a port whose speed is not known: ask for the adapter's name at
    /// each of `bauds` until one answers. Returns the link and its speed.
    pub fn open_auto(path: &str, bauds: &[u32]) -> Result<(Self, u32), TransportError> {
        let first = bauds.first().copied().unwrap_or(38400);
        let mut link = Self::open(path, first)?;
        let baud = find_baud(&mut link, bauds, |l, b| {
            l.port.set_baud_rate(b).is_ok() && {
                // let the USB chip switch, then drop what arrived meanwhile
                std::thread::sleep(Duration::from_millis(50));
                let _ = l.port.clear(serialport::ClearBuffer::All);
                true
            }
        })?;
        link.name = format!("{path} @ {baud}");
        Ok((link, baud))
    }
}

/// How long an adapter gets to answer `ATI` at one speed.
const PROBE_TIMEOUT: Duration = Duration::from_millis(700);

/// Try `bauds` in order; `set` switches the link and says if it could.
fn find_baud<L: Link>(
    link: &mut L,
    bauds: &[u32],
    mut set: impl FnMut(&mut L, u32) -> bool,
) -> Result<u32, TransportError> {
    for &baud in bauds {
        if !set(link, baud) {
            continue; // the port cannot do this speed
        }
        // Twice: bytes sent at a wrong speed can still sit in the adapter's
        // line buffer and spoil the first command. Never a bare CR, which
        // makes an ELM327 repeat its last command.
        for _ in 0..2 {
            link.send_line("ATI")?;
            let answer = link.read_prompt(PROBE_TIMEOUT)?.to_uppercase();
            if answer.contains("ELM") || answer.contains("STN") {
                return Ok(baud);
            }
        }
    }
    let tried: Vec<String> = bauds.iter().map(u32::to_string).collect();
    Err(TransportError::NotElm(format!(
        "no answer at {} baud",
        tried.join(", ")
    )))
}

impl Link for SerialLink {
    fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        self.port
            .write_all(format!("{line}\r").as_bytes())
            .map_err(lost)?;
        self.port.flush().map_err(lost)
    }
    fn read_prompt(&mut self, timeout: Duration) -> Result<String, TransportError> {
        read_until_prompt(&mut *self.port, timeout, false)
    }
    fn describe(&self) -> String {
        self.name.clone()
    }
}

/// WiFi adapters (usually 192.168.0.10:35000).
pub struct TcpLink {
    stream: TcpStream,
    name: String,
}

impl TcpLink {
    pub fn open(addr: &str, timeout: Duration) -> Result<Self, TransportError> {
        let sa = addr
            .to_socket_addrs()
            .map_err(|e| TransportError::Open(format!("{addr}: {e}")))?
            .next()
            .ok_or_else(|| TransportError::Open(format!("{addr}: no address")))?;
        let stream = TcpStream::connect_timeout(&sa, timeout)
            .map_err(|e| TransportError::Open(format!("{addr}: {e}")))?;
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .map_err(|e| TransportError::Io(e.to_string()))?;
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            name: format!("tcp://{addr}"),
        })
    }
}

impl Link for TcpLink {
    fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.stream
            .write_all(format!("{line}\r").as_bytes())
            .map_err(lost)
    }
    fn read_prompt(&mut self, timeout: Duration) -> Result<String, TransportError> {
        read_until_prompt(&mut self.stream, timeout, true)
    }
    fn describe(&self) -> String {
        self.name.clone()
    }
}

/// How a serial port is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortBus {
    Usb,
    Bluetooth,
    /// Not reported by the system: on-board ports, and Bluetooth ports on Windows.
    Other,
}

/// A serial port of the system, with a hint for known adapter chips.
#[derive(Debug, Clone, PartialEq)]
pub struct PortInfo {
    pub path: String,
    pub hint: String,
    pub bus: PortBus,
    /// a modem, GPS receiver or system port, never a diagnostic interface
    pub excluded: bool,
}

impl PortInfo {
    /// Can this port be an adapter of the given kind?
    pub fn fits(&self, kind: AdapterKind) -> bool {
        if self.excluded {
            return false;
        }
        match self.bus {
            PortBus::Usb => kind != AdapterKind::ElmBluetooth,
            PortBus::Bluetooth => kind == AdapterKind::ElmBluetooth,
            PortBus::Other => {
                kind == AdapterKind::ElmBluetooth && !self.path.starts_with("/dev/tty")
            }
        }
    }
}

/// USB makers of mobile broadband modems, GPS receivers and management
/// controllers. None of them makes serial chips for OBD adapters.
const EXCLUDED_VIDS: [u16; 11] = [
    0x1199, // Sierra Wireless
    0x2c7c, // Quectel
    0x05c6, // Qualcomm
    0x8086, // Intel (AMT serial over LAN, modems)
    0x12d1, // Huawei
    0x19d2, // ZTE
    0x1bc7, // Telit
    0x1e0e, // SIMCom
    0x2cb7, // Fibocom
    0x1546, // u-blox
    0x091e, // Garmin
];

/// Words in a port's path or product name that rule it out.
const EXCLUDED_WORDS: [&str; 12] = [
    "modem",
    "wwan",
    "broadband",
    "gps",
    "gnss",
    "nmea",
    "sierra",
    "em7455",
    "mc7455",
    "debug-console",
    "wlan-debug",
    "bluetooth-incoming-port",
];

fn port_info(p: serialport::SerialPortInfo) -> PortInfo {
    let mut names = p.port_name.to_lowercase();
    let (bus, hint, vid) = match &p.port_type {
        serialport::SerialPortType::UsbPort(u) => {
            let chip = match u.vid {
                0x0403 => "FTDI",
                0x1a86 => "CH340",
                0x10c4 => "CP210x",
                0x067b => "PL2303",
                _ => "USB",
            };
            let product = u.product.clone().unwrap_or_default();
            for s in [&u.product, &u.manufacturer].into_iter().flatten() {
                names.push(' ');
                names.push_str(&s.to_lowercase());
            }
            let hint = format!("{chip} {product}").trim().to_string();
            (PortBus::Usb, hint, Some(u.vid))
        }
        serialport::SerialPortType::BluetoothPort => {
            (PortBus::Bluetooth, "Bluetooth".to_string(), None)
        }
        _ => (PortBus::Other, String::new(), None),
    };
    PortInfo {
        excluded: vid.is_some_and(|v| EXCLUDED_VIDS.contains(&v))
            || EXCLUDED_WORDS.iter().any(|w| names.contains(w)),
        path: p.port_name,
        hint,
        bus,
    }
}

/// Every serial port of the system; filter with [`PortInfo::fits`].
pub fn list_serial_ports() -> Vec<PortInfo> {
    let mut out: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.port_name.starts_with("/dev/tty.") || cfg!(not(target_os = "macos")))
        .map(port_info)
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serialport::{SerialPortInfo, SerialPortType, UsbPortInfo};

    /// An adapter that only understands one speed.
    struct Fake {
        real: u32,
        now: u32,
        /// bytes received at a wrong speed spoil the next command
        dirty: bool,
        last: String,
        sent: Vec<(u32, String)>,
    }

    impl Link for Fake {
        fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
            self.sent.push((self.now, line.to_string()));
            self.last = if self.now != self.real {
                self.dirty = true;
                "\u{FFFD}\u{FFFD}TIMEOUT".into()
            } else if std::mem::take(&mut self.dirty) {
                "?\n\n".into()
            } else {
                "ATI\nELM327 v2.3\n\n".into()
            };
            Ok(())
        }
        fn read_prompt(&mut self, _: Duration) -> Result<String, TransportError> {
            Ok(self.last.clone())
        }
        fn describe(&self) -> String {
            "fake".into()
        }
    }

    fn fake(real: u32) -> Fake {
        Fake {
            real,
            now: 0,
            dirty: false,
            last: String::new(),
            sent: Vec::new(),
        }
    }

    #[test]
    fn auto_finds_every_speed() {
        let bauds = AdapterKind::VlinkerFs.auto_bauds();
        for real in crate::adapter::BAUD_RATES {
            let mut f = fake(real);
            let got = find_baud(&mut f, &bauds, |l, b| {
                l.now = b;
                true
            });
            assert_eq!(got, Ok(real));
            assert!(f.sent.iter().all(|(_, l)| l == "ATI"));
        }
    }

    #[test]
    fn auto_skips_speeds_the_port_refuses_and_reports_failure() {
        let mut f = fake(1_000_000);
        let got = find_baud(&mut f, &[38400, 1_000_000], |l, b| {
            l.now = b;
            b != 1_000_000
        });
        assert!(matches!(got, Err(TransportError::NotElm(_))));
        assert!(f.sent.iter().all(|(b, _)| *b == 38400));
    }

    #[test]
    fn a_closed_tcp_link_is_a_disconnect() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap().to_string();
        let mut link = TcpLink::open(&addr, Duration::from_secs(1)).unwrap();
        let (mut peer, _) = server.accept().unwrap();
        peer.write_all(b"ELM327 v1.5\r\r>").unwrap();
        let text = link.read_prompt(Duration::from_secs(1)).unwrap();
        assert!(text.starts_with("ELM327 v1.5"));
        drop(peer);
        assert!(matches!(
            link.read_prompt(Duration::from_secs(1)),
            Err(TransportError::Disconnected(_))
        ));
    }

    fn usb(path: &str, vid: u16, pid: u16, product: &str) -> PortInfo {
        port_info(SerialPortInfo {
            port_name: path.into(),
            port_type: SerialPortType::UsbPort(UsbPortInfo {
                vid,
                pid,
                serial_number: None,
                manufacturer: None,
                product: Some(product.into()),
            }),
        })
    }

    #[test]
    fn only_interface_ports_are_offered() {
        let k = AdapterKind::VlinkerFs;
        assert!(usb("/dev/ttyUSB0", 0x0403, 0x6015, "vLinker FS").fits(k));
        assert!(usb("COM5", 0x1a86, 0x7523, "USB-SERIAL CH340").fits(k));
        // an adapter that calls itself a diagnostic interface stays
        assert!(usb("COM6", 0x0403, 0x6001, "OBD diagnostics").fits(k));
        assert!(!usb("/dev/ttyUSB1", 0x1199, 0x9071, "EM7455").fits(k));
        assert!(!usb("/dev/ttyUSB2", 0x2c7c, 0x0125, "EG25-G").fits(k));
        assert!(!usb("/dev/ttyACM0", 0x1546, 0x01a8, "receiver").fits(k));
        assert!(!usb("/dev/ttyACM1", 0x0403, 0x6001, "USB GPS").fits(k));
    }

    #[test]
    fn bluetooth_and_onboard_ports() {
        let port = |path: &str, port_type| {
            port_info(SerialPortInfo {
                port_name: path.into(),
                port_type,
            })
        };
        let bt = port("/dev/rfcomm0", SerialPortType::BluetoothPort);
        assert!(bt.fits(AdapterKind::ElmBluetooth) && !bt.fits(AdapterKind::ElmUsb));
        // Windows does not say that a port is Bluetooth
        let com = port("COM4", SerialPortType::Unknown);
        assert!(com.fits(AdapterKind::ElmBluetooth) && !com.fits(AdapterKind::ElmUsb));
        for p in ["/dev/ttyS0", "/dev/cu.Bluetooth-Incoming-Port"] {
            let p = port(p, SerialPortType::Unknown);
            assert!(!p.fits(AdapterKind::ElmBluetooth) && !p.fits(AdapterKind::ElmUsb));
        }
        assert!(
            !port("/dev/cu.debug-console", SerialPortType::Unknown).fits(AdapterKind::ElmBluetooth)
        );
    }
}
