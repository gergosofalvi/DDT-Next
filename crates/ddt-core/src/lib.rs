//! DDT-Next core library.
//!
//! This crate holds everything that does not talk to hardware:
//! the ECU database (`ecu.zip` / json / xml), the ECU file model,
//! the bit-exact data codec,
//! and the safety policy that decides which diagnostic requests may
//! leave the application.
//!
//! The codec is covered by regression vectors in `tests/codec_vectors.rs`.

pub mod codec;
pub mod database;
pub mod dtc;
pub mod freeze;
pub mod ident;
pub mod layout;
pub mod model;
pub mod pyfmt;
pub mod safety;
pub mod stored;
pub mod vehicles;

pub use codec::CodecError;
pub use database::{DatabaseError, EcuDatabase, IdentMatch};
pub use ident::{EcuIdent, Protocol};
pub use model::{DataItem, EcuData, EcuDevice, EcuFile, EcuRequest, Endian};
pub use safety::{Danger, SafetyMode, SafetyPolicy, SafetyVerdict};
