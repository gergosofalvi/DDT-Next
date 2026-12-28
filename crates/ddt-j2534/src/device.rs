//! One opened interface: select a module, send a request, read the answer.

use std::time::{Duration, Instant};

use crate::api::*;
use crate::Error;

/// How long a module gets to start its answer (`AT ST FF` on an ELM327).
const FIRST_ANSWER: Duration = Duration::from_millis(1000);
/// How long the rest of an answer over several frames may take.
const MULTI_FRAME: Duration = Duration::from_millis(3000);
/// After `7F xx 78` (response pending).
const PENDING: Duration = Duration::from_millis(5000);
/// A module that keeps saying "response pending" is given up after this.
pub const LONGEST_ANSWER: Duration = Duration::from_secs(60);

const K500: u32 = 500_000;
const K250: u32 = 250_000;

/// Longest ISO-TP message.
const MAX_REQUEST: usize = 4095;

/// CAN identifiers of a module: (we send with, it answers with), 29-bit or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ids {
    tx: u32,
    rx: u32,
    ext: bool,
}

impl Ids {
    fn parse(tx: &str, rx: &str) -> Option<Self> {
        Some(Self {
            tx: u32::from_str_radix(tx, 16).ok()?,
            rx: u32::from_str_radix(rx, 16).ok()?,
            ext: rx.len() == 8,
        })
    }

    fn flags(self) -> u32 {
        // Frames are padded to 8 bytes, flow control frames too: every module
        // takes those, and some ignore shorter ones.
        ISO15765_FRAME_PAD | if self.ext { CAN_29BIT_ID } else { 0 }
    }
}

struct Channel {
    id: u32,
    baud: u32,
    ext: bool,
    filter: Option<(u32, Ids)>,
}

pub struct Device<P: PassThru> {
    api: P,
    versions: Versions,
    channel: Option<Channel>,
    /// the selected module and its speed
    target: Option<(Ids, u32)>,
    /// tx id -> speed found by trying
    speeds: Vec<(u32, u32)>,
    /// a channel could be opened before
    worked: bool,
}

/// The interface is gone, as opposed to a call that failed.
fn error(f: Fault) -> Error {
    match f.code {
        ERR_DEVICE_NOT_CONNECTED | ERR_INVALID_DEVICE_ID => Error::Lost(f.to_string()),
        _ => Error::Failed(f.to_string()),
    }
}

impl<P: PassThru> Device<P> {
    pub fn open(mut api: P) -> Result<Self, Error> {
        api.open().map_err(|f| {
            Error::Open(match f.code {
                ERR_DEVICE_NOT_CONNECTED => {
                    format!("the interface is not plugged in or has no power ({f})")
                }
                ERR_DEVICE_IN_USE => format!("another program is using the interface ({f})"),
                _ => f.to_string(),
            })
        })?;
        let versions = api.versions().unwrap_or_default();
        Ok(Self {
            api,
            versions,
            channel: None,
            target: None,
            speeds: Vec::new(),
            worked: false,
        })
    }

    pub fn versions(&self) -> &Versions {
        &self.versions
    }

    pub fn battery(&mut self) -> Result<u32, Error> {
        self.api.battery().map_err(error)
    }

    /// "CAN 500 kbit/s, 11-bit"
    pub fn protocol(&self) -> Option<String> {
        let c = self.channel.as_ref()?;
        Some(format!(
            "ISO 15765 (CAN {} kbit/s, {}-bit)",
            c.baud / 1000,
            if c.ext { 29 } else { 11 }
        ))
    }

    /// Everything still queued in the interface goes with the channel, so a
    /// request that was given up cannot reach the car later.
    fn drop_channel(&mut self) {
        if let Some(c) = self.channel.take() {
            self.api.clear(c.id, CLEAR_TX_BUFFER);
            self.api.disconnect(c.id);
        }
    }

    /// Open the channel and set the filter for the selected module, as far as
    /// that is not done yet.
    fn prepare(&mut self) -> Result<(u32, Ids), Error> {
        let Some((ids, baud)) = self.target else {
            return Err(Error::Failed("no module selected".into()));
        };
        if let Some(c) = &self.channel {
            if (c.baud, c.ext) != (baud, ids.ext) {
                self.drop_channel();
            }
        }
        // Move the filter to the module. A driver that cannot do that gets a
        // new channel.
        let api = &mut self.api;
        let kept = self.channel.as_mut().is_some_and(|c| match c.filter {
            Some((_, f)) if f == ids => true,
            Some((old, _)) => {
                c.filter = None;
                api.stop_filter(c.id, old).is_ok() && set_filter(api, c, ids).is_ok()
            }
            None => false,
        });
        if !kept {
            self.drop_channel();
            let flags = if ids.ext { CAN_29BIT_ID } else { 0 };
            let id = self
                .api
                .connect(ISO15765, flags, baud)
                .map_err(|f| match f.code {
                    // some drivers know no better code for an unplugged device
                    ERR_FAILED if self.worked => Error::Lost(f.to_string()),
                    _ => error(f),
                })?;
            self.worked = true;
            // The module may send its frames without a pause. This is the
            // default, so a driver that refuses to set it is fine.
            for p in [ISO15765_BS, ISO15765_STMIN] {
                let _ = self.api.set_config(id, p, 0);
            }
            let mut c = Channel {
                id,
                baud,
                ext: ids.ext,
                filter: None,
            };
            let set = set_filter(&mut self.api, &mut c, ids);
            self.channel = Some(c);
            if let Err(f) = set {
                self.drop_channel();
                return Err(error(f));
            }
        }
        let c = self.channel.as_ref().expect("channel is open");
        Ok((c.id, ids))
    }

    /// `baud`: None tries 500 and 250 kbit/s.
    pub fn select(&mut self, tx: &str, rx: &str, baud: Option<u32>) -> Result<(), Error> {
        let ids = Ids::parse(tx, rx)
            .ok_or_else(|| Error::Failed(format!("bad CAN identifiers: {tx} {rx}")))?;
        let known = self.speeds.iter().find(|(t, _)| *t == ids.tx);
        if let Some(baud) = baud.or(known.map(|(_, b)| *b)) {
            self.target = Some((ids, baud));
            return self.prepare().map(|_| ());
        }
        for baud in [K500, K250] {
            self.target = Some((ids, baud));
            // a session start, answered by every module one way or the other
            match self.exchange(&[0x10, 0xC0]) {
                Ok(_) => {
                    self.speeds.push((ids.tx, baud));
                    return Ok(());
                }
                Err(e @ Error::Lost(_)) => return Err(e),
                Err(_) => {}
            }
        }
        self.target = Some((ids, K500));
        self.prepare().map(|_| ())
    }

    /// Send a request and return the module's answer (positive or `7F`).
    /// A request is never sent twice.
    pub fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, Error> {
        if request.is_empty() || request.len() > MAX_REQUEST {
            return Err(Error::Failed(format!(
                "a request of {} bytes cannot be sent",
                request.len()
            )));
        }
        let (channel, ids) = self.prepare()?;
        self.api.clear(channel, CLEAR_RX_BUFFER); // a late answer to the last request
        let msg = Msg::new(ids.tx, request, ids.flags());
        // the module can slow down a request of several frames
        let timeout = 1000 + 30 * (request.len() as u32 / 7);
        if let Err(f) = self.api.write(channel, &msg, timeout) {
            self.drop_channel();
            return Err(match f.code {
                ERR_TIMEOUT => Error::NoAnswer,
                _ => error(f),
            });
        }
        let r = self.answer(channel, ids, request);
        if matches!(r, Err(Error::Failed(_) | Error::Lost(_))) {
            self.drop_channel();
        }
        r
    }

    fn answer(&mut self, channel: u32, ids: Ids, request: &[u8]) -> Result<Vec<u8>, Error> {
        let start = Instant::now();
        let mut deadline = start + FIRST_ANSWER;
        loop {
            let now = Instant::now();
            if now >= deadline || now - start > LONGEST_ANSWER {
                return Err(Error::NoAnswer);
            }
            let wait = (deadline - now).as_millis().clamp(1, 100) as u32;
            let Some(m) = self.api.read(channel, wait).map_err(error)? else {
                // some drivers return at once instead of waiting
                if now.elapsed() < Duration::from_millis(1) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                continue;
            };
            if m.rx_status & (TX_MSG_TYPE | TX_INDICATION) != 0 || m.can_id() != Some(ids.rx) {
                continue; // our own request
            }
            if m.rx_status & START_OF_MESSAGE != 0 {
                deadline = deadline.max(Instant::now() + MULTI_FRAME);
                continue;
            }
            let a = m.payload();
            match a {
                [0x7F, sid, 0x78, ..] if *sid == request[0] => {
                    deadline = Instant::now() + PENDING;
                }
                [0x7F, sid, _, ..] if *sid == request[0] => return Ok(a.to_vec()),
                [sid, ..] if *sid == request[0].wrapping_add(0x40) && same_data(request, a) => {
                    return Ok(a.to_vec());
                }
                _ => {} // sent by the module on its own, or a late answer
            }
        }
    }

    pub fn close(&mut self) {
        self.drop_channel();
        self.api.close();
    }
}

impl<P: PassThru> Drop for Device<P> {
    fn drop(&mut self) {
        self.close();
    }
}

fn set_filter<P: PassThru>(api: &mut P, c: &mut Channel, ids: Ids) -> Result<(), Fault> {
    let flags = ids.flags();
    let filter = api.start_flow_filter(
        c.id,
        &Msg::new(0xFFFF_FFFF, &[], flags),
        &Msg::new(ids.rx, &[], flags),
        &Msg::new(ids.tx, &[], flags),
    )?;
    c.filter = Some((filter, ids));
    Ok(())
}

/// The answer to `22 xx yy` repeats the identifier, so an answer that came
/// too late for the previous request is not taken for this one.
fn same_data(request: &[u8], answer: &[u8]) -> bool {
    request[0] != 0x22 || request.len() != 3 || answer.get(1..3) == Some(&request[1..3])
}
