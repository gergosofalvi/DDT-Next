//! A J2534 driver with simulated modules, loaded by the tests like a maker's
//! DLL. It is strict: a call that a real driver may refuse is refused.
//!
//! * 745/765 at 500 kbit/s, 18DA10F1/18DAF110 (29-bit) at 500 kbit/s
//! * 7E0/7E8 at 250 kbit/s only

use std::collections::VecDeque;
use std::ffi::{c_char, c_void};
use std::sync::Mutex;

use ddt_j2534::api::*;

const DEVICE: u32 = 7;
const CHANNEL: u32 = 42;

struct State {
    open: bool,
    channel: Option<(u32, u32)>, // baud, flags
    filter: Option<(u32, u32, u32)>,
    next_filter: u32,
    rx: VecDeque<Msg>,
    unplugged: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    open: false,
    channel: None,
    filter: None,
    next_filter: 1,
    rx: VecDeque::new(),
    unplugged: false,
});

const ERR_INVALID_CHANNEL_ID: u32 = 0x02;
const ERR_INVALID_PROTOCOL_ID: u32 = 0x03;
const ERR_INVALID_FLAGS: u32 = 0x06;
const ERR_INVALID_MSG: u32 = 0x0A;
const ERR_CHANNEL_IN_USE: u32 = 0x14;
const ERR_INVALID_FILTER_ID: u32 = 0x16;
const ERR_NO_FLOW_CONTROL: u32 = 0x17;
const ERR_INVALID_BAUDRATE: u32 = 0x19;

unsafe fn put(to: *mut c_char, s: &str) {
    for (i, b) in s.bytes().chain([0]).enumerate() {
        unsafe { *to.add(i) = b as c_char };
    }
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[no_mangle]
unsafe extern "system" fn PassThruOpen(name: *const c_void, id: *mut u32) -> u32 {
    if !name.is_null() {
        return ERR_FAILED;
    }
    let mut s = state();
    if s.open {
        return ERR_DEVICE_IN_USE;
    }
    s.open = true;
    unsafe { *id = DEVICE };
    STATUS_NOERROR
}

#[no_mangle]
extern "system" fn PassThruClose(id: u32) -> u32 {
    if id != DEVICE {
        return ERR_INVALID_DEVICE_ID;
    }
    state().open = false;
    STATUS_NOERROR
}

#[no_mangle]
unsafe extern "system" fn PassThruConnect(
    id: u32,
    protocol: u32,
    flags: u32,
    baud: u32,
    channel: *mut u32,
) -> u32 {
    let mut s = state();
    if s.unplugged {
        return ERR_DEVICE_NOT_CONNECTED;
    }
    if id != DEVICE || !s.open {
        return ERR_INVALID_DEVICE_ID;
    }
    if protocol != ISO15765 {
        return ERR_INVALID_PROTOCOL_ID;
    }
    if flags & !CAN_29BIT_ID != 0 {
        return ERR_INVALID_FLAGS;
    }
    if baud != 500_000 && baud != 250_000 {
        return ERR_INVALID_BAUDRATE;
    }
    if s.channel.is_some() {
        return ERR_CHANNEL_IN_USE;
    }
    s.channel = Some((baud, flags));
    unsafe { *channel = CHANNEL };
    STATUS_NOERROR
}

#[no_mangle]
extern "system" fn PassThruDisconnect(channel: u32) -> u32 {
    let mut s = state();
    if channel != CHANNEL || s.channel.is_none() {
        return ERR_INVALID_CHANNEL_ID;
    }
    s.channel = None;
    s.filter = None;
    s.rx.clear();
    STATUS_NOERROR
}

#[no_mangle]
unsafe extern "system" fn PassThruReadMsgs(
    channel: u32,
    msgs: *mut Msg,
    count: *mut u32,
    timeout: u32,
) -> u32 {
    let mut s = state();
    if channel != CHANNEL || s.channel.is_none() {
        return ERR_INVALID_CHANNEL_ID;
    }
    if let Some(m) = s.rx.pop_front() {
        unsafe {
            *msgs = m;
            *count = 1;
        }
        return STATUS_NOERROR;
    }
    drop(s);
    unsafe { *count = 0 };
    std::thread::sleep(std::time::Duration::from_millis(timeout.into()));
    ERR_BUFFER_EMPTY
}

#[no_mangle]
unsafe extern "system" fn PassThruWriteMsgs(
    channel: u32,
    msgs: *const Msg,
    count: *mut u32,
    _timeout: u32,
) -> u32 {
    let m = unsafe { (*msgs).clone() };
    let mut s = state();
    let Some((baud, flags)) = s.channel.filter(|_| channel == CHANNEL) else {
        return ERR_INVALID_CHANNEL_ID;
    };
    if m.protocol_id != ISO15765 || m.data_size <= 4 || unsafe { *count } != 1 {
        return ERR_INVALID_MSG;
    }
    if m.tx_flags != flags | ISO15765_FRAME_PAD {
        return ERR_INVALID_FLAGS;
    }
    let id = m.can_id().unwrap_or(0);
    let Some((_, rx, _)) = s.filter.filter(|(_, _, tx)| *tx == id) else {
        return ERR_NO_FLOW_CONTROL;
    };
    let here = match (id, rx, baud) {
        (0x745, 0x765, 500_000) => flags == 0,
        (0x7E0, 0x7E8, 250_000) => flags == 0,
        (0x18DA10F1, 0x18DAF110, 500_000) => flags == CAN_29BIT_ID,
        _ => false,
    };
    // the module's CAN controller is alone on a bus of another speed
    if id == 0x7E0 && baud == 500_000 {
        return ERR_TIMEOUT;
    }
    let mut sent = Msg::new(id, &[], 0);
    sent.rx_status = TX_MSG_TYPE | TX_INDICATION;
    s.rx.push_back(sent);
    if !here {
        return STATUS_NOERROR;
    }
    let mut say = |bytes: &[u8]| {
        if bytes.len() > 7 {
            let mut first = Msg::new(rx, &[], 0);
            first.rx_status = START_OF_MESSAGE;
            s.rx.push_back(first);
        }
        s.rx.push_back(Msg::new(rx, bytes, 0));
    };
    let vin = b"\x62\xF1\x90VF1RMN00000001234";
    match m.payload() {
        [0x10, 0xC0] => {
            say(&[0x7F, 0x10, 0x78]);
            say(&[0x50, 0xC0]);
        }
        [0x22, 0xF1, 0x90] => say(vin),
        // the late answer to another request comes first
        [0x22, 0xF1, 0x91] => {
            say(vin);
            say(&[0x62, 0xF1, 0x91, 0x01]);
        }
        [0x22, 0xF1, 0x92] => println!("a driver that prints\nto the output"),
        [0x22, 0xDE, 0xAD] => std::process::abort(),
        [0x22, 0xDE, 0xAF] => {
            s.unplugged = true;
            return ERR_DEVICE_NOT_CONNECTED;
        }
        [0x2E, a, b, rest @ ..] => {
            // says how much of a long write arrived
            let n = rest.len() as u16;
            say(&[0x6E, *a, *b, (n >> 8) as u8, n as u8]);
        }
        [0x21, ..] => {}
        [sid, ..] => say(&[0x7F, *sid, 0x11]),
        [] => {}
    }
    STATUS_NOERROR
}

#[no_mangle]
unsafe extern "system" fn PassThruStartMsgFilter(
    channel: u32,
    kind: u32,
    mask: *const Msg,
    pattern: *const Msg,
    flow: *const Msg,
    id: *mut u32,
) -> u32 {
    let mut s = state();
    let Some((_, flags)) = s.channel.filter(|_| channel == CHANNEL) else {
        return ERR_INVALID_CHANNEL_ID;
    };
    let (mask, pattern, flow) = unsafe { (&*mask, &*pattern, &*flow) };
    let good = |m: &Msg| {
        m.protocol_id == ISO15765 && m.data_size == 4 && m.tx_flags == flags | ISO15765_FRAME_PAD
    };
    if kind != FLOW_CONTROL_FILTER
        || ![mask, pattern, flow].into_iter().all(good)
        || mask.data[..4] != [0xFF; 4]
        || s.filter.is_some()
    {
        return ERR_INVALID_MSG;
    }
    let n = s.next_filter;
    s.next_filter += 1;
    s.filter = Some((n, pattern.can_id().unwrap(), flow.can_id().unwrap()));
    unsafe { *id = n };
    STATUS_NOERROR
}

#[no_mangle]
extern "system" fn PassThruStopMsgFilter(channel: u32, id: u32) -> u32 {
    let mut s = state();
    if channel != CHANNEL || s.filter.is_none_or(|(n, _, _)| n != id) {
        return ERR_INVALID_FILTER_ID;
    }
    s.filter = None;
    STATUS_NOERROR
}

#[no_mangle]
unsafe extern "system" fn PassThruReadVersion(
    _id: u32,
    firmware: *mut c_char,
    dll: *mut c_char,
    api: *mut c_char,
) -> u32 {
    unsafe {
        put(firmware, "1.23");
        put(dll, "4.56");
        put(api, "04.04");
    }
    STATUS_NOERROR
}

#[no_mangle]
unsafe extern "system" fn PassThruGetLastError(text: *mut c_char) -> u32 {
    unsafe { put(text, "fake driver error") };
    STATUS_NOERROR
}

#[repr(C)]
struct Config {
    count: u32,
    items: *const [u32; 2],
}

#[no_mangle]
unsafe extern "system" fn PassThruIoctl(
    id: u32,
    ioctl: u32,
    input: *const c_void,
    output: *mut c_void,
) -> u32 {
    match (ioctl, id) {
        (READ_VBATT, DEVICE) => unsafe { *output.cast::<u32>() = 12_340 },
        (SET_CONFIG, CHANNEL) => {
            let list = unsafe { &*input.cast::<Config>() };
            let [p, v] = unsafe { *list.items };
            if list.count != 1 || ![ISO15765_BS, ISO15765_STMIN].contains(&p) || v != 0 {
                return ERR_FAILED;
            }
        }
        (CLEAR_RX_BUFFER, CHANNEL) => state().rx.clear(),
        (CLEAR_TX_BUFFER, CHANNEL) => {}
        _ => return ERR_FAILED,
    }
    STATUS_NOERROR
}
