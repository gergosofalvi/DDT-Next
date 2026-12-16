//! Bluetooth Low Energy link for ELM327-style dongles (Vgate vLinker MC+ BLE
//! and generic BLE OBD adapters), via btleplug (CoreBluetooth on macOS,
//! WinRT on Windows, BlueZ on Linux).
//!
//! GATT profiles tried in order (same as Geri's DDT4iOS / iTweakRS apps):
//! vLinker 18F0 (notify 2AF0, write 2AF1), FFF0 (FFF1/FFF2), FFE0 (FFE1),
//! Nordic UART; then the first notify + first write characteristic found.

use std::pin::Pin;
use std::time::{Duration, Instant};

use btleplug::api::{
    bleuuid::uuid_from_u16, Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _,
    ScanFilter, ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::{Stream, StreamExt};
use tokio::runtime::Runtime;
use uuid::Uuid;

use crate::link::Link;
use crate::TransportError;

/// A BLE device seen during the scan.
#[derive(Debug, Clone, PartialEq)]
pub struct BleDevice {
    pub id: String,
    pub name: String,
    pub rssi: Option<i16>,
}

const NAME_HINTS: [&str; 9] = [
    "vlinker",
    "mc-ios",
    "mc-android",
    "mc+",
    "obd",
    "elm",
    "vgate",
    "icar",
    "v-link",
];

fn looks_like_adapter(name: &str) -> bool {
    let n = name.to_lowercase().replace('_', "-");
    NAME_HINTS.iter().any(|h| n.contains(h))
}

fn runtime() -> Result<Runtime, TransportError> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| TransportError::Open(e.to_string()))
}

fn ble_err(e: impl std::fmt::Display) -> TransportError {
    TransportError::Open(format!("Bluetooth: {e}"))
}

async fn first_adapter() -> Result<Adapter, TransportError> {
    let manager = Manager::new().await.map_err(ble_err)?;
    manager
        .adapters()
        .await
        .map_err(ble_err)?
        .into_iter()
        .next()
        .ok_or_else(|| TransportError::Open("no Bluetooth adapter on this computer".into()))
}

async fn scan(
    adapter: &Adapter,
    secs: u64,
) -> Result<Vec<(Peripheral, BleDevice)>, TransportError> {
    scan_until(adapter, secs, |_| false).await
}

/// Scan for up to `secs` seconds; stop as soon as `done` accepts a device
/// (a known adapter reconnects in about a second).
async fn scan_until(
    adapter: &Adapter,
    secs: u64,
    done: impl Fn(&BleDevice) -> bool,
) -> Result<Vec<(Peripheral, BleDevice)>, TransportError> {
    adapter
        .start_scan(ScanFilter::default())
        .await
        .map_err(ble_err)?;
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(list) = collect(adapter).await {
            if list.iter().any(|(_, d)| done(d)) {
                break;
            }
        }
    }
    let _ = adapter.stop_scan().await;
    collect(adapter).await
}

async fn collect(adapter: &Adapter) -> Result<Vec<(Peripheral, BleDevice)>, TransportError> {
    let mut out = Vec::new();
    for p in adapter.peripherals().await.map_err(ble_err)? {
        let props = p.properties().await.ok().flatten();
        let name = props
            .as_ref()
            .and_then(|pr| pr.local_name.clone())
            .unwrap_or_default();
        let rssi = props.as_ref().and_then(|pr| pr.rssi);
        if name.is_empty() {
            continue;
        }
        out.push((
            p.clone(),
            BleDevice {
                id: p.id().to_string(),
                name,
                rssi,
            },
        ));
    }
    // likely OBD adapters first, then by signal
    out.sort_by_key(|(_, d)| {
        (
            !looks_like_adapter(&d.name),
            -(d.rssi.unwrap_or(-127) as i32),
        )
    });
    Ok(out)
}

/// Scan for BLE devices for `secs` seconds (blocking).
pub fn scan_devices(secs: u64) -> Result<Vec<BleDevice>, TransportError> {
    let rt = runtime()?;
    rt.block_on(async {
        let adapter = first_adapter().await?;
        Ok(scan(&adapter, secs)
            .await?
            .into_iter()
            .map(|(_, d)| d)
            .collect())
    })
}

type Notifications = Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;

pub struct BleLink {
    rt: Runtime,
    peripheral: Peripheral,
    write: Characteristic,
    write_type: WriteType,
    notifications: Notifications,
    pending: Vec<u8>,
    name: String,
}

fn pick(chars: &[Characteristic]) -> Option<(Characteristic, Characteristic)> {
    let nus = |s: &str| Uuid::parse_str(s).expect("uuid");
    let profiles: [(Uuid, Uuid, Uuid); 4] = [
        (
            uuid_from_u16(0x18F0),
            uuid_from_u16(0x2AF0),
            uuid_from_u16(0x2AF1),
        ),
        (
            uuid_from_u16(0xFFF0),
            uuid_from_u16(0xFFF1),
            uuid_from_u16(0xFFF2),
        ),
        (
            uuid_from_u16(0xFFE0),
            uuid_from_u16(0xFFE1),
            uuid_from_u16(0xFFE1),
        ),
        (
            nus("6E400001-B5A3-F393-E0A9-E50E24DCCA9E"),
            nus("6E400003-B5A3-F393-E0A9-E50E24DCCA9E"),
            nus("6E400002-B5A3-F393-E0A9-E50E24DCCA9E"),
        ),
    ];
    for (svc, n, w) in profiles {
        let notify = chars.iter().find(|c| c.service_uuid == svc && c.uuid == n);
        let write = chars.iter().find(|c| c.service_uuid == svc && c.uuid == w);
        if let (Some(n), Some(w)) = (notify, write) {
            return Some((n.clone(), w.clone()));
        }
    }
    let notify = chars.iter().find(|c| {
        c.properties
            .intersects(CharPropFlags::NOTIFY | CharPropFlags::INDICATE)
    })?;
    let write = chars.iter().find(|c| {
        c.properties
            .intersects(CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE)
    })?;
    Some((notify.clone(), write.clone()))
}

impl BleLink {
    /// Connect to the device whose id equals `target`, or whose name
    /// contains it. Empty `target`: the first device that looks like an OBD
    /// adapter.
    pub fn open(target: &str) -> Result<Self, TransportError> {
        let rt = runtime()?;
        let target = target.trim().to_string();
        let (peripheral, name, write, write_type, notifications) = rt.block_on(async {
            let adapter = first_adapter().await?;
            let tl = target.to_lowercase();
            // a known id: stop searching as soon as it shows up
            let found = scan_until(&adapter, 10, |d| {
                if tl.is_empty() {
                    looks_like_adapter(&d.name)
                } else {
                    d.id == target || d.name.to_lowercase().contains(&tl)
                }
            })
            .await?;
            let (p, dev) = found
                .into_iter()
                .find(|(_, d)| {
                    if tl.is_empty() {
                        looks_like_adapter(&d.name)
                    } else {
                        d.id == target || d.name.to_lowercase().contains(&tl)
                    }
                })
                .ok_or_else(|| {
                    TransportError::Open(format!(
                        "BLE adapter not found ({}) – is it plugged in and not connected to a phone?",
                        if target.is_empty() { "OBD" } else { &target }
                    ))
                })?;
            tokio::time::timeout(Duration::from_secs(10), p.connect())
                .await
                .map_err(|_| TransportError::Open("BLE connect timeout".into()))?
                .map_err(ble_err)?;
            p.discover_services().await.map_err(ble_err)?;
            let chars: Vec<Characteristic> = p.characteristics().into_iter().collect();
            let (notify, write) = pick(&chars).ok_or_else(|| {
                TransportError::Open("no serial (UART) characteristic on this BLE device".into())
            })?;
            p.subscribe(&notify).await.map_err(ble_err)?;
            let stream = p.notifications().await.map_err(ble_err)?;
            let wt = if write
                .properties
                .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE)
            {
                WriteType::WithoutResponse
            } else {
                WriteType::WithResponse
            };
            Ok::<_, TransportError>((p, dev.name, write, wt, stream))
        })?;
        Ok(Self {
            rt,
            peripheral,
            write,
            write_type,
            notifications,
            pending: Vec::new(),
            name,
        })
    }
}

impl Link for BleLink {
    fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.pending.clear();
        let data = format!("{line}\r").into_bytes();
        let (p, c, wt) = (&self.peripheral, &self.write, self.write_type);
        self.rt.block_on(async {
            // 20 bytes fits the smallest BLE MTU
            for chunk in data.chunks(20) {
                p.write(c, chunk, wt)
                    .await
                    .map_err(|e| TransportError::Io(e.to_string()))?;
            }
            Ok(())
        })
    }

    fn read_prompt(&mut self, timeout: Duration) -> Result<String, TransportError> {
        let start = Instant::now();
        let mut out = std::mem::take(&mut self.pending);
        let stream = &mut self.notifications;
        let complete = self.rt.block_on(async {
            loop {
                if out.contains(&b'>') {
                    return true;
                }
                let left = timeout.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return false;
                }
                match tokio::time::timeout(left, stream.next()).await {
                    Ok(Some(n)) => out.extend_from_slice(&n.value),
                    Ok(None) | Err(_) => return false,
                }
            }
        });
        let text = String::from_utf8_lossy(&out).replace('\r', "\n");
        if complete {
            let cut = text.find('>').unwrap_or(text.len());
            Ok(text[..cut].to_string())
        } else {
            Ok(format!("{text}TIMEOUT"))
        }
    }

    fn describe(&self) -> String {
        format!("BLE {}", self.name)
    }
}

impl Drop for BleLink {
    fn drop(&mut self) {
        let p = self.peripheral.clone();
        let _ = self.rt.block_on(async move { p.disconnect().await });
    }
}
