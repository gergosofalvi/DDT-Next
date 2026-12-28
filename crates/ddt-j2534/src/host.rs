//! The helper process: it loads one driver and does what the application asks
//! for over its standard input and output, one JSON line each way. It ends
//! when the application closes the pipe, so a closed or crashed application
//! never leaves the interface occupied.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::api::PassThru;
use crate::device::Device;
use crate::dll::Dll;
use crate::Error;

/// Command line argument that makes the application run as the helper.
pub const HOST_ARG: &str = "--j2534-host";

/// Starts an answer line. A driver can print to the same output, so whatever
/// stands before the mark is ignored.
pub const MARK: &str = "\u{1}J2534:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ask {
    Select {
        tx: String,
        rx: String,
        baud: Option<u32>,
    },
    Exchange(Vec<u8>),
    Battery,
    Protocol,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    /// The first line, without a question: the driver is open.
    Opened {
        firmware: String,
        dll: String,
        api: String,
    },
    Done,
    Answer(Vec<u8>),
    Millivolts(u32),
    Protocol(Option<String>),
}

pub type Answer = Result<Reply, Error>;

fn say(out: &mut impl Write, a: &Answer) -> std::io::Result<()> {
    let json = serde_json::to_string(a).map_err(std::io::Error::other)?;
    writeln!(out, "{MARK}{json}")?;
    out.flush()
}

/// Serve one interface until `Close` or the end of the input.
pub fn serve<P: PassThru>(
    api: Result<P, Error>,
    input: impl BufRead,
    mut out: impl Write,
) -> std::io::Result<()> {
    let mut device = match api.and_then(Device::open) {
        Ok(d) => d,
        Err(e) => return say(&mut out, &Err(e)),
    };
    let v = device.versions().clone();
    say(
        &mut out,
        &Ok(Reply::Opened {
            firmware: v.firmware,
            dll: v.dll,
            api: v.api,
        }),
    )?;
    for line in input.lines() {
        let answer = match serde_json::from_str::<Ask>(&line?) {
            Ok(Ask::Select { tx, rx, baud }) => device.select(&tx, &rx, baud).map(|_| Reply::Done),
            Ok(Ask::Exchange(r)) => device.exchange(&r).map(Reply::Answer),
            Ok(Ask::Battery) => device.battery().map(Reply::Millivolts),
            Ok(Ask::Protocol) => Ok(Reply::Protocol(device.protocol())),
            Ok(Ask::Close) => {
                device.close();
                return say(&mut out, &Ok(Reply::Done));
            }
            Err(e) => Err(Error::Failed(e.to_string())),
        };
        say(&mut out, &answer)?;
    }
    Ok(())
}

/// The driver to serve, if this program was started as the helper.
pub fn requested() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    (args.next()? == HOST_ARG).then(|| args.next().unwrap_or_default().into())
}

/// Be the helper process for this driver.
pub fn run(dll: &Path) {
    let _ = serve(
        Dll::load(dll),
        std::io::stdin().lock(),
        std::io::stdout().lock(),
    );
}
