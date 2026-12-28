//! The part of the J2534-1 04.04 API that is needed for ISO-TP on CAN.

use thiserror::Error;

pub const ISO15765: u32 = 6;
pub const FLOW_CONTROL_FILTER: u32 = 3;

/// Connect flag and TxFlags bit: 29-bit CAN identifiers.
pub const CAN_29BIT_ID: u32 = 0x100;
/// TxFlags bit: always send 8-byte frames.
pub const ISO15765_FRAME_PAD: u32 = 0x40;

// RxStatus bits
pub const TX_MSG_TYPE: u32 = 0x01;
pub const START_OF_MESSAGE: u32 = 0x02;
pub const TX_INDICATION: u32 = 0x08;

// PassThruIoctl
pub const SET_CONFIG: u32 = 0x02;
pub const READ_VBATT: u32 = 0x03;
pub const CLEAR_TX_BUFFER: u32 = 0x07;
pub const CLEAR_RX_BUFFER: u32 = 0x08;

// SET_CONFIG parameters
pub const ISO15765_BS: u32 = 0x1E;
pub const ISO15765_STMIN: u32 = 0x1F;

// return codes
pub const STATUS_NOERROR: u32 = 0x00;
pub const ERR_NULL_PARAMETER: u32 = 0x04;
pub const ERR_FAILED: u32 = 0x07;
pub const ERR_DEVICE_NOT_CONNECTED: u32 = 0x08;
pub const ERR_TIMEOUT: u32 = 0x09;
pub const ERR_DEVICE_IN_USE: u32 = 0x0E;
pub const ERR_BUFFER_EMPTY: u32 = 0x10;
pub const ERR_BUFFER_OVERFLOW: u32 = 0x12;
pub const ERR_INVALID_DEVICE_ID: u32 = 0x1A;

fn code_name(code: u32) -> &'static str {
    const NAMES: [&str; 27] = [
        "STATUS_NOERROR",
        "ERR_NOT_SUPPORTED",
        "ERR_INVALID_CHANNEL_ID",
        "ERR_INVALID_PROTOCOL_ID",
        "ERR_NULL_PARAMETER",
        "ERR_INVALID_IOCTL_VALUE",
        "ERR_INVALID_FLAGS",
        "ERR_FAILED",
        "ERR_DEVICE_NOT_CONNECTED",
        "ERR_TIMEOUT",
        "ERR_INVALID_MSG",
        "ERR_INVALID_TIME_INTERVAL",
        "ERR_EXCEEDED_LIMIT",
        "ERR_INVALID_MSG_ID",
        "ERR_DEVICE_IN_USE",
        "ERR_INVALID_IOCTL_ID",
        "ERR_BUFFER_EMPTY",
        "ERR_BUFFER_FULL",
        "ERR_BUFFER_OVERFLOW",
        "ERR_PIN_INVALID",
        "ERR_CHANNEL_IN_USE",
        "ERR_MSG_PROTOCOL_ID",
        "ERR_INVALID_FILTER_ID",
        "ERR_NO_FLOW_CONTROL",
        "ERR_NOT_UNIQUE",
        "ERR_INVALID_BAUDRATE",
        "ERR_INVALID_DEVICE_ID",
    ];
    NAMES.get(code as usize).copied().unwrap_or("unknown error")
}

/// A driver function that did not return `STATUS_NOERROR`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{call}: {} (0x{code:02X}) {text}", code_name(*code))]
pub struct Fault {
    pub call: &'static str,
    pub code: u32,
    /// `PassThruGetLastError`
    pub text: String,
}

pub const MSG_DATA: usize = 4128;

/// `PASSTHRU_MSG`. The API's `unsigned long` has 32 bits on Windows, in
/// 64-bit programs too.
#[repr(C)]
#[derive(Clone)]
pub struct Msg {
    pub protocol_id: u32,
    pub rx_status: u32,
    pub tx_flags: u32,
    pub timestamp: u32,
    pub data_size: u32,
    pub extra_data_index: u32,
    pub data: [u8; MSG_DATA],
}

impl Msg {
    pub fn empty() -> Self {
        Self {
            protocol_id: ISO15765,
            rx_status: 0,
            tx_flags: 0,
            timestamp: 0,
            data_size: 0,
            extra_data_index: 0,
            data: [0; MSG_DATA],
        }
    }

    /// CAN identifier (4 bytes, big endian), then the payload without any
    /// ISO-TP bytes. `payload` must fit, see [`MSG_DATA`].
    pub fn new(can_id: u32, payload: &[u8], tx_flags: u32) -> Self {
        let mut m = Self::empty();
        m.tx_flags = tx_flags;
        m.data[..4].copy_from_slice(&can_id.to_be_bytes());
        m.data[4..4 + payload.len()].copy_from_slice(payload);
        m.data_size = 4 + payload.len() as u32;
        m
    }

    fn bytes(&self) -> &[u8] {
        &self.data[..(self.data_size as usize).min(MSG_DATA)]
    }

    pub fn can_id(&self) -> Option<u32> {
        let id = self.bytes().first_chunk::<4>()?;
        Some(u32::from_be_bytes(*id) & 0x1FFF_FFFF)
    }

    pub fn payload(&self) -> &[u8] {
        self.bytes().get(4..).unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Versions {
    pub firmware: String,
    pub dll: String,
    pub api: String,
}

/// The driver functions. One device, opened by `open`.
pub trait PassThru {
    fn open(&mut self) -> Result<(), Fault>;
    fn close(&mut self);
    fn versions(&mut self) -> Result<Versions, Fault>;
    fn connect(&mut self, protocol: u32, flags: u32, baud: u32) -> Result<u32, Fault>;
    fn disconnect(&mut self, channel: u32);
    fn set_config(&mut self, channel: u32, parameter: u32, value: u32) -> Result<(), Fault>;
    fn clear(&mut self, channel: u32, buffer: u32);
    /// Supply voltage in millivolts.
    fn battery(&mut self) -> Result<u32, Fault>;
    fn start_flow_filter(
        &mut self,
        channel: u32,
        mask: &Msg,
        pattern: &Msg,
        flow: &Msg,
    ) -> Result<u32, Fault>;
    fn stop_filter(&mut self, channel: u32, filter: u32) -> Result<(), Fault>;
    fn write(&mut self, channel: u32, msg: &Msg, timeout_ms: u32) -> Result<(), Fault>;
    /// One message, or None when there was none within the timeout.
    fn read(&mut self, channel: u32, timeout_ms: u32) -> Result<Option<Msg>, Fault>;
}
