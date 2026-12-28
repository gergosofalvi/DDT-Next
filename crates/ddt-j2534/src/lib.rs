//! Vehicle interfaces with a J2534-1 (API 04.04) "PassThru" driver.
//!
//! The driver is a Windows DLL from the maker of the interface, found through
//! the registry. It does the ISO-TP framing and the flow control itself.
//!
//! * [`registry`]: the installed drivers.
//! * [`api`]: the driver functions as a trait, and the constants of the API.
//! * [`dll`]: those functions from a real DLL.
//! * [`device`]: one interface: select a module, send a request, read the answer.
//! * [`host`]: the helper process that runs the driver, and its protocol.
//! * [`client`]: the application's side of it.
//!
//! A driver never runs inside the application. Many drivers are 32-bit only
//! and cannot be loaded into a 64-bit program at all, and a driver that hangs
//! or crashes must not take the application with it.
//!
//! This crate sends what it is told to send. The safety policy is applied
//! before that, by `DiagSession` in `ddt-transport`.

pub mod api;
pub mod client;
pub mod device;
pub mod dll;
pub mod host;
pub mod registry;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum Error {
    /// The driver or the interface cannot be used at all.
    #[error("{0}")]
    Open(String),
    /// The interface was unplugged, or its driver stopped working.
    #[error("{0}")]
    Lost(String),
    #[error("no answer")]
    NoAnswer,
    /// This request failed, the interface is still there.
    #[error("{0}")]
    Failed(String),
}
