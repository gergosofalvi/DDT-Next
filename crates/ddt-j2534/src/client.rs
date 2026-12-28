//! The application's side of the helper process.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::api::Versions;
use crate::device::LONGEST_ANSWER;
use crate::host::{Answer, Ask, Reply, HOST_ARG, MARK};
use crate::registry::{Arch, Driver};
use crate::Error;

/// A driver may ask the user which interface to use when it is opened.
const OPEN: Duration = Duration::from_secs(60);
const QUICK: Duration = Duration::from_secs(15);
const CLOSE: Duration = Duration::from_secs(3);

/// File name of the helper for 32-bit drivers, next to the application.
const HELPER_X86: &str = "ddt-next-j2534-x86.exe";

/// The program that can load this driver.
fn helper(driver: &Driver) -> Result<PathBuf, Error> {
    let me = std::env::current_exe().map_err(|e| Error::Open(e.to_string()))?;
    if driver.arch == Arch::OWN {
        return Ok(me);
    }
    if driver.arch != Arch::X86 {
        return Err(Error::Open(format!(
            "the driver {} does not fit this version of the program",
            driver.dll.display()
        )));
    }
    let x86 = me.with_file_name(HELPER_X86);
    if x86.is_file() {
        Ok(x86)
    } else {
        Err(Error::Open(format!(
            "this is a 32-bit driver and {} is missing: install the program again",
            x86.display()
        )))
    }
}

/// One opened interface, in its helper process.
pub struct Client {
    child: Child,
    input: Option<ChildStdin>,
    answers: Receiver<Answer>,
    versions: Versions,
}

impl Client {
    pub fn open(driver: &Driver) -> Result<Self, Error> {
        if !driver.dll.is_file() {
            return Err(Error::Open(format!(
                "the driver file {} does not exist: install the interface's driver again",
                driver.dll.display()
            )));
        }
        Self::start(&helper(driver)?, &driver.dll)
    }

    /// `program` is the application or the 32-bit helper.
    pub fn start(program: &Path, dll: &Path) -> Result<Self, Error> {
        let mut cmd = Command::new(program);
        cmd.arg(HOST_ARG)
            .arg(dll)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::Open(format!("{}: {e}", program.display())))?;
        let input = child.stdin.take();
        let output = child.stdout.take().expect("stdout is piped");
        let (tx, answers) = channel();
        std::thread::spawn(move || {
            // bytes, not lines of text: a driver can print anything
            for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                let Some((_, json)) = line.split_once(MARK) else {
                    continue;
                };
                let answer = serde_json::from_str(json)
                    .unwrap_or_else(|e| Err(Error::Failed(e.to_string())));
                if tx.send(answer).is_err() {
                    break;
                }
            }
        });
        let mut c = Self {
            child,
            input,
            answers,
            versions: Versions::default(),
        };
        match c.wait(OPEN) {
            Ok(Reply::Opened { firmware, dll, api }) => {
                c.versions = Versions { firmware, dll, api };
                Ok(c)
            }
            Ok(r) => Err(Error::Open(format!("unexpected {r:?}"))),
            Err(Error::Lost(e)) => Err(Error::Open(e)),
            Err(e) => Err(e),
        }
    }

    pub fn versions(&self) -> &Versions {
        &self.versions
    }

    fn wait(&mut self, timeout: Duration) -> Answer {
        match self.answers.recv_timeout(timeout) {
            Ok(a) => a,
            Err(RecvTimeoutError::Timeout) => {
                // its next answer would be taken for the wrong question
                self.kill();
                Err(Error::Lost(
                    "the interface's driver does not respond any more".into(),
                ))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.kill();
                Err(Error::Lost("the interface's driver crashed".into()))
            }
        }
    }

    fn ask(&mut self, ask: &Ask, timeout: Duration) -> Answer {
        let line = serde_json::to_string(ask).map_err(|e| Error::Failed(e.to_string()))?;
        let sent = self
            .input
            .as_mut()
            .is_some_and(|i| writeln!(i, "{line}").and_then(|_| i.flush()).is_ok());
        if !sent {
            self.kill();
            return Err(Error::Lost("the interface's driver has stopped".into()));
        }
        self.wait(timeout)
    }

    pub fn select(&mut self, tx: &str, rx: &str, baud: Option<u32>) -> Result<(), Error> {
        let ask = Ask::Select {
            tx: tx.into(),
            rx: rx.into(),
            baud,
        };
        // finding the speed sends requests
        let timeout = if baud.is_some() {
            QUICK
        } else {
            QUICK + 2 * LONGEST_ANSWER
        };
        self.ask(&ask, timeout).map(|_| ())
    }

    pub fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, Error> {
        match self.ask(&Ask::Exchange(request.to_vec()), LONGEST_ANSWER + 2 * QUICK)? {
            Reply::Answer(a) => Ok(a),
            r => Err(Error::Failed(format!("unexpected {r:?}"))),
        }
    }

    /// Supply voltage in volts.
    pub fn battery(&mut self) -> Result<f32, Error> {
        match self.ask(&Ask::Battery, QUICK)? {
            Reply::Millivolts(mv) => Ok(mv as f32 / 1000.0),
            r => Err(Error::Failed(format!("unexpected {r:?}"))),
        }
    }

    pub fn protocol(&mut self) -> Result<Option<String>, Error> {
        match self.ask(&Ask::Protocol, QUICK)? {
            Reply::Protocol(p) => Ok(p),
            r => Err(Error::Failed(format!("unexpected {r:?}"))),
        }
    }

    fn kill(&mut self) {
        self.input = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Let the driver close the interface, then end the helper.
    pub fn close(&mut self) {
        if self.input.is_none() {
            return;
        }
        let _ = self.ask(&Ask::Close, CLOSE);
        self.input = None;
        let end = Instant::now() + CLOSE;
        while Instant::now() < end {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.kill();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}
