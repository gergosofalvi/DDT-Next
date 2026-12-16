//! Byte links to an ELM327-style adapter.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::TransportError;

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

fn read_until_prompt<R: Read + ?Sized>(
    r: &mut R,
    timeout: Duration,
) -> Result<String, TransportError> {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        match r.read(&mut buf) {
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
            Err(e) => return Err(TransportError::Io(e.to_string())),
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
}

impl Link for SerialLink {
    fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        self.port
            .write_all(format!("{line}\r").as_bytes())
            .map_err(|e| TransportError::Io(e.to_string()))?;
        self.port
            .flush()
            .map_err(|e| TransportError::Io(e.to_string()))
    }
    fn read_prompt(&mut self, timeout: Duration) -> Result<String, TransportError> {
        read_until_prompt(&mut *self.port, timeout)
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
            .map_err(|e| TransportError::Io(e.to_string()))
    }
    fn read_prompt(&mut self, timeout: Duration) -> Result<String, TransportError> {
        read_until_prompt(&mut self.stream, timeout)
    }
    fn describe(&self) -> String {
        self.name.clone()
    }
}

/// Serial ports the system offers, with a hint for known adapter chips.
#[derive(Debug, Clone, PartialEq)]
pub struct PortInfo {
    pub path: String,
    pub hint: String,
}

pub fn list_serial_ports() -> Vec<PortInfo> {
    let mut out: Vec<PortInfo> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.port_name.starts_with("/dev/tty.") || cfg!(not(target_os = "macos")))
        .map(|p| {
            let hint = match &p.port_type {
                serialport::SerialPortType::UsbPort(u) => {
                    let chip = match (u.vid, u.pid) {
                        (0x0403, _) => "FTDI",
                        (0x1a86, _) => "CH340",
                        (0x10c4, _) => "CP210x",
                        (0x067b, _) => "PL2303",
                        _ => "USB",
                    };
                    let prod = u.product.clone().unwrap_or_default();
                    format!("{chip} {prod}").trim().to_string()
                }
                serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
                _ => String::new(),
            };
            PortInfo {
                path: p.port_name,
                hint,
            }
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}
