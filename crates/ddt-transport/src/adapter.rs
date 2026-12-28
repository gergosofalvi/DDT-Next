//! Adapter kinds and saved connection profiles.

use serde::{Deserialize, Serialize};

/// Speeds that ELM327-type adapters use, tried in this order by "Auto"
/// (after the adapter's usual one).
pub const BAUD_RATES: [u32; 5] = [38400, 115200, 500000, 1000000, 2000000];

/// [`AdapterProfile::baud`] value for "find the speed when connecting".
pub const BAUD_AUTO: u32 = 0;

/// The adapters the user can pick. All but the last speak the ELM327 command
/// set; they differ in how the bytes travel and in their default speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AdapterKind {
    /// No adapter: values come from the database's default replies.
    #[default]
    Demo,
    /// ELM327 over USB (FTDI / CH340 / CP210x).
    ElmUsb,
    /// ELM327 over classic Bluetooth (SPP), shows up as a serial port.
    ElmBluetooth,
    /// ELM327 over WiFi (TCP, usually 192.168.0.10:35000).
    ElmWifi,
    /// Vgate vLinker FS (USB).
    VlinkerFs,
    /// Vgate vLinker MC+ and other Bluetooth Low Energy OBD dongles.
    /// (Profiles saved as "ObdBle" by v0.2 load as this.)
    #[serde(alias = "ObdBle")]
    VlinkerMc,
    /// ELM327 USB cable with an FTDI chip.
    #[serde(alias = "RenolinkCable")]
    UsbCable,
    /// OBDLink SX / EX (USB, STN chip).
    ObdLink,
    /// Any interface with a J2534 (PassThru) driver for Windows.
    J2534,
}

impl AdapterKind {
    pub const ALL: [AdapterKind; 9] = [
        AdapterKind::Demo,
        AdapterKind::ElmUsb,
        AdapterKind::ElmBluetooth,
        AdapterKind::ElmWifi,
        AdapterKind::VlinkerFs,
        AdapterKind::VlinkerMc,
        AdapterKind::UsbCable,
        AdapterKind::ObdLink,
        AdapterKind::J2534,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AdapterKind::Demo => "Demo",
            AdapterKind::ElmUsb => "ELM327 USB",
            AdapterKind::ElmBluetooth => "ELM327 Bluetooth",
            AdapterKind::ElmWifi => "ELM327 WiFi",
            AdapterKind::VlinkerFs => "Vlinker FS (USB)",
            AdapterKind::VlinkerMc => "Vlinker MC+ (Bluetooth LE)",
            AdapterKind::UsbCable => "USB cable (FTDI)",
            AdapterKind::ObdLink => "OBDLink SX/EX",
            AdapterKind::J2534 => "J2534 PassThru",
        }
    }

    pub fn uses_serial(self) -> bool {
        matches!(
            self,
            AdapterKind::ElmUsb
                | AdapterKind::ElmBluetooth
                | AdapterKind::VlinkerFs
                | AdapterKind::UsbCable
                | AdapterKind::ObdLink
        )
    }

    pub fn uses_tcp(self) -> bool {
        self == AdapterKind::ElmWifi
    }

    /// Can it be used on this system?
    pub fn available(self) -> bool {
        cfg!(windows) || !self.uses_j2534()
    }

    pub fn uses_j2534(self) -> bool {
        self == AdapterKind::J2534
    }

    pub fn uses_ble(self) -> bool {
        self == AdapterKind::VlinkerMc
    }

    /// The speeds "Auto" tries, the most likely one first.
    pub fn auto_bauds(self) -> Vec<u32> {
        let first = self.default_baud();
        std::iter::once(first)
            .chain(BAUD_RATES.into_iter().filter(|b| *b != first))
            .collect()
    }

    pub fn default_baud(self) -> u32 {
        match self {
            AdapterKind::VlinkerFs | AdapterKind::ObdLink => 115200,
            _ => 38400,
        }
    }
}

/// A saved connection: adapter, port or address, speed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AdapterProfile {
    pub name: String,
    pub kind: AdapterKind,
    /// Serial port path (USB / Bluetooth), "host:port" (WiFi) or the name of
    /// the driver (J2534).
    #[serde(default)]
    pub port: String,
    /// Serial speed, or [`BAUD_AUTO`].
    #[serde(default)]
    pub baud: u32,
}

impl AdapterProfile {
    pub fn demo() -> Self {
        Self {
            name: "Demo".into(),
            kind: AdapterKind::Demo,
            port: String::new(),
            baud: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_tries_every_speed_once() {
        for k in AdapterKind::ALL {
            let mut b = k.auto_bauds();
            assert_eq!(b[0], k.default_baud());
            b.sort();
            assert_eq!(b, BAUD_RATES);
        }
    }

    #[test]
    fn old_ble_profiles_load_as_vlinker_mc() {
        let p: AdapterProfile =
            serde_json::from_str(r#"{"name":"x","kind":"ObdBle","port":"vLinker MC-IOS"}"#)
                .unwrap();
        assert_eq!(p.kind, AdapterKind::VlinkerMc);
        assert!(p.kind.uses_ble() && !p.kind.uses_serial());
    }
}
