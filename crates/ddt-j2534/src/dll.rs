//! The driver functions from the maker's DLL.

use std::ffi::{c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};

use libloading::Library;

use crate::api::*;
use crate::Error;

// "system" is stdcall in a 32-bit program, as the API demands.
type Open = unsafe extern "system" fn(*const c_void, *mut u32) -> u32;
type Close = unsafe extern "system" fn(u32) -> u32;
type Connect = unsafe extern "system" fn(u32, u32, u32, u32, *mut u32) -> u32;
type Disconnect = unsafe extern "system" fn(u32) -> u32;
type ReadMsgs = unsafe extern "system" fn(u32, *mut Msg, *mut u32, u32) -> u32;
type WriteMsgs = unsafe extern "system" fn(u32, *const Msg, *mut u32, u32) -> u32;
type StartFilter =
    unsafe extern "system" fn(u32, u32, *const Msg, *const Msg, *const Msg, *mut u32) -> u32;
type StopFilter = unsafe extern "system" fn(u32, u32) -> u32;
type ReadVersion = unsafe extern "system" fn(u32, *mut c_char, *mut c_char, *mut c_char) -> u32;
type LastError = unsafe extern "system" fn(*mut c_char) -> u32;
type Ioctl = unsafe extern "system" fn(u32, u32, *const c_void, *mut c_void) -> u32;

#[repr(C)]
struct SConfig {
    parameter: u32,
    value: u32,
}

#[repr(C)]
struct SConfigList {
    count: u32,
    items: *const SConfig,
}

/// The API asks for 80 characters. Some drivers write more.
type Text = [u8; 1024];

fn text(b: &Text) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

pub struct Dll {
    device: Option<u32>,
    open: Open,
    close: Close,
    connect: Connect,
    disconnect: Disconnect,
    read: ReadMsgs,
    write: WriteMsgs,
    start_filter: StartFilter,
    stop_filter: StopFilter,
    read_version: ReadVersion,
    last_error: LastError,
    ioctl: Ioctl,
    // after the functions: they are only valid while it is loaded
    _lib: Library,
}

/// `args`: size of the arguments in bytes in a 32-bit program. A few drivers
/// export the decorated stdcall names (`_PassThruOpen@8`).
fn symbol<T: Copy>(lib: &Library, name: &str, args: u32) -> Result<T, Error> {
    let decorated = [format!("_{name}@{args}"), format!("{name}@{args}")];
    std::iter::once(name)
        .chain(decorated.iter().map(String::as_str))
        // SAFETY: T is the function's type from the J2534-1 04.04 API
        .find_map(|n| unsafe { lib.get::<T>(n.as_bytes()) }.ok().map(|s| *s))
        .ok_or_else(|| Error::Open(format!("not a J2534 04.04 driver: {name} is missing")))
}

#[cfg(windows)]
fn load(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{Library as Win, LOAD_WITH_ALTERED_SEARCH_PATH};
    // a driver's own DLLs are next to it
    let flags = if path.is_absolute() {
        LOAD_WITH_ALTERED_SEARCH_PATH
    } else {
        0
    };
    // SAFETY: the driver the user chose; its start-up code has to be trusted
    unsafe { Win::load_with_flags(path, flags) }.map(Into::into)
}

#[cfg(not(windows))]
fn load(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: as above
    unsafe { Library::new(path) }
}

impl Dll {
    pub fn load(path: &Path) -> Result<Self, Error> {
        let lib = load(path).map_err(|e| {
            let why = std::error::Error::source(&e)
                .map(|s| s.to_string())
                .unwrap_or_else(|| e.to_string());
            Error::Open(format!("cannot load the driver {}: {why}", path.display()))
        })?;
        Ok(Self {
            device: None,
            open: symbol(&lib, "PassThruOpen", 8)?,
            close: symbol(&lib, "PassThruClose", 4)?,
            connect: symbol(&lib, "PassThruConnect", 20)?,
            disconnect: symbol(&lib, "PassThruDisconnect", 4)?,
            read: symbol(&lib, "PassThruReadMsgs", 16)?,
            write: symbol(&lib, "PassThruWriteMsgs", 16)?,
            start_filter: symbol(&lib, "PassThruStartMsgFilter", 24)?,
            stop_filter: symbol(&lib, "PassThruStopMsgFilter", 8)?,
            read_version: symbol(&lib, "PassThruReadVersion", 16)?,
            last_error: symbol(&lib, "PassThruGetLastError", 4)?,
            ioctl: symbol(&lib, "PassThruIoctl", 16)?,
            _lib: lib,
        })
    }

    fn fault(&self, call: &'static str, code: u32) -> Fault {
        let mut buf: Text = [0; 1024];
        // SAFETY: the buffer is larger than the 80 characters of the API
        unsafe { (self.last_error)(buf.as_mut_ptr().cast()) };
        Fault {
            call,
            code,
            text: text(&buf),
        }
    }

    fn check(&self, call: &'static str, code: u32) -> Result<(), Fault> {
        if code == STATUS_NOERROR {
            Ok(())
        } else {
            Err(self.fault(call, code))
        }
    }

    fn device(&self) -> u32 {
        self.device.unwrap_or(0)
    }
}

// SAFETY of the calls below: the signatures are those of the API, and every
// pointer is to a live value of the type the API names.
impl PassThru for Dll {
    fn open(&mut self) -> Result<(), Fault> {
        let mut id = 0;
        // 04.04 reserves the name and wants NULL; some drivers refuse that
        let mut code = unsafe { (self.open)(null(), &mut id) };
        if code == ERR_NULL_PARAMETER {
            code = unsafe { (self.open)(c"".as_ptr().cast(), &mut id) };
        }
        self.check("PassThruOpen", code)?;
        self.device = Some(id);
        Ok(())
    }

    fn close(&mut self) {
        if let Some(id) = self.device.take() {
            unsafe { (self.close)(id) };
        }
    }

    fn versions(&mut self) -> Result<Versions, Fault> {
        let (mut fw, mut dll, mut api): (Text, Text, Text) = ([0; 1024], [0; 1024], [0; 1024]);
        let code = unsafe {
            (self.read_version)(
                self.device(),
                fw.as_mut_ptr().cast(),
                dll.as_mut_ptr().cast(),
                api.as_mut_ptr().cast(),
            )
        };
        self.check("PassThruReadVersion", code)?;
        Ok(Versions {
            firmware: text(&fw),
            dll: text(&dll),
            api: text(&api),
        })
    }

    fn connect(&mut self, protocol: u32, flags: u32, baud: u32) -> Result<u32, Fault> {
        let mut channel = 0;
        let code = unsafe { (self.connect)(self.device(), protocol, flags, baud, &mut channel) };
        self.check("PassThruConnect", code)?;
        Ok(channel)
    }

    fn disconnect(&mut self, channel: u32) {
        unsafe { (self.disconnect)(channel) };
    }

    fn set_config(&mut self, channel: u32, parameter: u32, value: u32) -> Result<(), Fault> {
        let item = SConfig { parameter, value };
        let list = SConfigList {
            count: 1,
            items: &item,
        };
        let code =
            unsafe { (self.ioctl)(channel, SET_CONFIG, (&raw const list).cast(), null_mut()) };
        self.check("PassThruIoctl(SET_CONFIG)", code)
    }

    fn clear(&mut self, channel: u32, buffer: u32) {
        unsafe { (self.ioctl)(channel, buffer, null(), null_mut()) };
    }

    fn battery(&mut self) -> Result<u32, Fault> {
        let mut mv = 0u32;
        // takes the device, not a channel
        let code = unsafe {
            (self.ioctl)(
                self.device(),
                READ_VBATT,
                null(),
                (&raw mut mv).cast::<c_void>(),
            )
        };
        self.check("PassThruIoctl(READ_VBATT)", code)?;
        Ok(mv)
    }

    fn start_flow_filter(
        &mut self,
        channel: u32,
        mask: &Msg,
        pattern: &Msg,
        flow: &Msg,
    ) -> Result<u32, Fault> {
        let mut id = 0;
        let code = unsafe {
            (self.start_filter)(channel, FLOW_CONTROL_FILTER, mask, pattern, flow, &mut id)
        };
        self.check("PassThruStartMsgFilter", code)?;
        Ok(id)
    }

    fn stop_filter(&mut self, channel: u32, filter: u32) -> Result<(), Fault> {
        let code = unsafe { (self.stop_filter)(channel, filter) };
        self.check("PassThruStopMsgFilter", code)
    }

    fn write(&mut self, channel: u32, msg: &Msg, timeout_ms: u32) -> Result<(), Fault> {
        let mut count = 1;
        let code = unsafe { (self.write)(channel, msg, &mut count, timeout_ms) };
        self.check("PassThruWriteMsgs", code)
    }

    fn read(&mut self, channel: u32, timeout_ms: u32) -> Result<Option<Msg>, Fault> {
        let mut msg = Msg::empty();
        let mut count = 1;
        let code = unsafe { (self.read)(channel, &mut msg, &mut count, timeout_ms) };
        match code {
            STATUS_NOERROR | ERR_TIMEOUT | ERR_BUFFER_EMPTY | ERR_BUFFER_OVERFLOW => {
                Ok((count > 0 && msg.data_size > 0).then_some(msg))
            }
            _ => Err(self.fault("PassThruReadMsgs", code)),
        }
    }
}

impl Drop for Dll {
    fn drop(&mut self) {
        self.close();
    }
}
