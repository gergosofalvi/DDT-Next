//! Interfaces with a J2534 driver. The driver runs in a helper process, see
//! the `ddt-j2534` crate.

pub use ddt_j2534::host::{requested as host_requested, run as run_host};

use ddt_j2534::client::Client;
use ddt_j2534::registry::{drivers, Driver};
use ddt_j2534::Error;

use crate::session::{CanSpeed, Transport, TransportError};

pub struct J2534 {
    client: Client,
    name: String,
}

impl From<Error> for TransportError {
    fn from(e: Error) -> Self {
        match e {
            Error::Open(s) => TransportError::Open(s),
            Error::Lost(s) => TransportError::Disconnected(s),
            Error::NoAnswer => TransportError::NoAnswer,
            Error::Failed(s) => TransportError::Io(s),
        }
    }
}

/// Names of the installed drivers, as stored in a profile.
pub fn list_drivers() -> Vec<String> {
    drivers().into_iter().map(|d| d.name).collect()
}

impl J2534 {
    /// Open the interface of the driver with this name.
    pub fn open(name: &str) -> Result<Self, TransportError> {
        if !cfg!(windows) {
            return Err(TransportError::Unsupported(
                "J2534 drivers exist for Windows only".into(),
            ));
        }
        if name.is_empty() {
            return Err(TransportError::Open("no J2534 driver installed".into()));
        }
        let driver: Driver = drivers()
            .into_iter()
            .find(|d| d.name == name)
            .ok_or_else(|| {
                TransportError::Open(format!("the J2534 driver {name} is not installed"))
            })?;
        Ok(Self::new(Client::open(&driver)?, name))
    }

    pub fn new(client: Client, name: &str) -> Self {
        Self {
            client,
            name: name.into(),
        }
    }
}

impl Transport for J2534 {
    fn describe(&self) -> String {
        self.name.clone()
    }

    fn version(&self) -> String {
        let v = self.client.versions();
        let part = |what: &str, v: &str| {
            if v.is_empty() {
                String::new()
            } else {
                format!(", {what} {v}")
            }
        };
        format!(
            "J2534 {}{}{}",
            v.api,
            part("firmware", &v.firmware),
            part("driver", &v.dll)
        )
    }

    fn select_can(&mut self, tx: &str, rx: &str, speed: CanSpeed) -> Result<(), TransportError> {
        let baud = match speed {
            CanSpeed::K500 => Some(500_000),
            CanSpeed::K250 => Some(250_000),
            CanSpeed::Auto => None,
        };
        Ok(self.client.select(tx, rx, baud)?)
    }

    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, TransportError> {
        Ok(self.client.exchange(request)?)
    }

    /// There are no AT commands here. The ones the application uses to ask
    /// about the adapter get the same information from the driver.
    fn adapter_command(&mut self, cmd: &str) -> Result<String, TransportError> {
        let answer = match cmd {
            "ATI" => Ok(Some(self.version())),
            "ATRV" => self.client.battery().map(|v| Some(format!("{v:.1}V"))),
            "ATDP" => self.client.protocol(),
            _ => Ok(None),
        };
        match answer {
            Ok(a) => Ok(a.unwrap_or_else(|| "?".into())),
            Err(e @ Error::Lost(_)) => Err(e.into()),
            // an interface that cannot measure the voltage
            Err(_) => Ok("?".into()),
        }
    }

    fn close(&mut self) {
        self.client.close();
    }
}
