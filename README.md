<p align="center">
  <img src="crates/ddt-app/resources/icon.png" width="128" alt="DDT-Next">
</p>

<h1 align="center">DDT-Next</h1>

<p align="center">
  <b>A modern, safe ECU diagnostic app in Rust, inspired by DDT4All and built to go further.</b><br>
  <img alt="status" src="https://img.shields.io/badge/status-beta-orange">
  <img alt="license" src="https://img.shields.io/badge/license-GPL--3.0-blue">
  <img alt="platforms" src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey">
  <a href="https://discord.gg/j4q8JBPYe"><img alt="Discord" src="https://img.shields.io/badge/Discord-join%20the%20community-5865F2?logo=discord&logoColor=white"></a>
</p>

DDT-Next is an independent, cross-platform diagnostic application for vehicle ECUs on the CAN bus.
It started from [DDT4All](https://github.com/cedricp/ddt4all) and stays compatible with its ECU
databases, but it is a new application with its own features and roadmap. It shows ECU parameter
screens in a modern, multilingual interface and talks to ECUs through common ELM327-compatible
OBD-II adapters over USB, Wi-Fi or Bluetooth LE, or on Windows through any interface with a J2534
driver. It is **read-only by default**, enforced in the
communication layer. Beyond DDT4All, it adds one-click read-only module backups with
full-resolution screenshots and reports, a backup browser, detailed session logs and a realistic
demo mode, with more to come.

> **Beta.** DDT-Next is in beta. Read the [disclaimer](#disclaimer) before you connect it to a vehicle.

## Status

Tested on macOS (Apple Silicon) on a real vehicle: ECU scan, reading parameters and screens,
writing parameters in expert mode, and read-only module backups all worked as with DDT4All.
Bluetooth LE adapters (Vlinker MC+) were tested on macOS as well.
Windows and Linux builds are produced for every release but have had less testing so far.

<p align="center">
  <img src="docs/media/screen-dark.png" width="49%" alt="ECU screen, dark theme">
  <img src="docs/media/screen-light.png" width="49%" alt="ECU screen, light theme">
</p>

> Screenshots use a small made-up sample database (`tools/make_sample_db.py`), not real vehicle data.

## Features

- **ECU screens** drawn from the ECU database (`ecu.zip`): labels, pictures, values, inputs and
  buttons, with zoom, fit-to-width, light and dark themes and adjustable text size.
- **Safe by default.** In read-only mode only reading services leave the application
  (`22`, `21`, `1A`, `19`, `17`, `18`, `12`, `23`, tester present, and only the default or
  extended diagnostic session). Writing, DTC clearing, routines, resets, security access and
  programming sessions are refused in the communication layer and written to the log.
  Expert mode must be switched on deliberately to write. Requests that can seriously damage a
  module (manufacturer resets, programming, memory writes) need their own confirmation even then.
- **Backup before the first write**: when a module has no backup yet, the app offers to make one
  before it sends a change.
- **Changed values in red**: the value that will be written is highlighted against the value read.
- **Fields without an answer in orange**: you see at once which values the ECU did not return.
- **ECU scan** (CAN): exact matches in green, approximate matches in yellow, hand-added ECUs in
  black. The vehicle and its modules are remembered, per connection profile too.
- **Read-only module backup**: every readable parameter is read and saved (`backup.json`,
  `values.csv`, `report.txt`) together with a vector (SVG) and a full-resolution PNG picture of
  every screen. Only pure read services are used.
- **Backup browser**: open a saved backup without a car; its module opens and the screens show the
  saved values.
- **Requests tab**: every request of the ECU, with editable input values.
- **Adapters**: ELM327-compatible adapters over USB, classic Bluetooth and Wi-Fi, Vlinker FS,
  Vlinker MC+ (Bluetooth LE), OBDLink SX/EX and FTDI-based USB cables. The last Bluetooth LE
  device is remembered, so it reconnects without a new search. USB speeds up to 2000000 baud are
  found automatically, and an adapter plugged in later shows up by itself.
- **J2534 (PassThru) interfaces** on Windows: every installed J2534-1 04.04 driver is listed, 32-bit
  and 64-bit ones. The driver runs in a separate process, so a driver that hangs or crashes does
  not take the application with it. New and only tested with simulated drivers so far: reports from
  real interfaces are welcome.
- **Adapter status**: type, name and battery voltage in the top bar, with a warning below 12 V, and
  a diagnostics window whose result can be exported together with the log.
- **Updates and problem reports**: the app looks for new releases and can install them, and opens a
  prefilled GitHub issue (VINs masked) when something goes wrong.
- **Logs**: one log file per session with everything sent and received, a detailed scan log,
  and size-based retention (500 MB in total, the oldest files go first).
- **Demo mode** with plausible values everywhere and simulated writes that sometimes fail, so you
  can try everything without a car.
- **Multilingual**: 16 languages (English, Hungarian, German, French, Spanish, Italian, Dutch,
  Polish, Portuguese, Romanian, Russian, Serbian, Turkish, Czech, Ukrainian, Chinese), chosen
  automatically from the system language.
- **One data folder** for `ecu.zip`, backups and logs, `Documents/DDT-Next` by default.
- Closing the window only minimizes it; quitting while a vehicle is connected asks first and
  closes the adapter cleanly.

Planned: KWP2000 / ISO 9141 ECUs, a DTC dialog, backup restore, plugins and more.

## How it works

### 1. Connect

Start the app, accept the disclaimer and pick your adapter (or **Demo mode** to try it without a
car). Connection profiles keep the adapter, port, the vehicle and its modules. Copy your
`ecu.zip` into `Documents/DDT-Next`: it is loaded by itself.
The start page shows that folder and opens it with one click.

<p align="center">
  <img src="docs/media/start-dark.png" width="49%" alt="Start dialog, dark theme">
  <img src="docs/media/start-light.png" width="49%" alt="Start dialog, light theme">
</p>

### 2. Scan and open a module

**Connection → Scan ECUs** finds the modules of the vehicle. Pick a module, then a screen on the
left: the values are read and shown on the screen.

<p align="center"><img src="docs/media/basic-usage.gif" width="80%" alt="Opening a module and its screens"></p>

### 3. Read-only by default

Change a value and it turns red. In read-only mode a write is not sent: it is refused and shown in
the log. Switch to expert mode (the green **Read only** badge) only when you really mean to write.

<p align="center"><img src="docs/media/write-blocked-dark.png" width="80%" alt="A changed value in red and the refused write in the log"></p>

### 4. Back up a module

Open a module and press **Backup**. Every readable parameter is read with read services only, and
every screen is saved as a picture. The report tells you how many parameters were saved and which
could not be read.

<p align="center"><img src="docs/media/backup.gif" width="80%" alt="Backing up a module"></p>

Each backup folder is named after the vehicle, module, version and time, and contains
`backup.json`, `values.csv`, `report.txt` and `screens/` with an SVG and a PNG of every screen:

<p align="center"><img src="docs/media/backup-picture-example.png" width="80%" alt="A saved screen picture"></p>

### 5. Browse backups

Once you have a backup, **Backup browser** appears under the adapters in the start dialog (and in
**Tools**). Open a backup and its module comes up with the saved values, without a car. Fields that
got no answer when the backup was made are orange.

<p align="center">
  <img src="docs/media/backup-browser.gif" width="80%" alt="Opening a backup in the Backup browser">
</p>
<p align="center"><img src="docs/media/backup-view-orange-light.png" width="80%" alt="A backup opened, with an unanswered field in orange"></p>

### 6. Settings and logs

**File → Settings…** chooses the folder of `ecu.zip`, backups and logs. Every session writes a log file with
everything sent to and received from each ECU.

<p align="center"><img src="docs/media/settings-dark.png" width="60%" alt="Settings"></p>

## Install

Download the installer for your system from the
[Releases](https://github.com/gergosofalvi/DDT-Next/releases) page:

| System | File |
|---|---|
| macOS | `.dmg` |
| Windows | `-setup.exe` |
| Linux | `.AppImage` or `.deb` |

The ECU database is not part of DDT-Next. Copy `ecu.zip` into `Documents/DDT-Next`, or the
folder chosen in **File → Settings…**: the app looks nowhere else.
Vehicles are listed by the project codes found in the database, with their names: "Model / CODE".
The search finds both. To use other names, put your own list next to `ecu.zip` as
`vehicles.json` (`{"vehicles": [{"code": "X1", "name": "Brand Model"}]}`): its names come first. A
DDT4All-style `projects.json` only adds names the app does not know.

Backups and logs go to `Documents/DDT-Next` too, unless you choose another folder in **File → Settings…**.

## Build from source

```sh
cargo test --all
cargo run --release -p ddt-app
```

Rust 1.96 or newer. Linux needs
`libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-dev libudev-dev libdbus-1-dev`.

Installers are made with [cargo-packager](https://github.com/crabnebula-dev/cargo-packager):

```sh
cargo install cargo-packager --locked
cargo packager --release -p ddt-app --formats app,dmg       # macOS
cargo packager --release -p ddt-app --formats nsis          # Windows, see below
cargo packager --release -p ddt-app --formats appimage,deb  # Linux
```

On Windows build the helper for 32-bit J2534 drivers first, the installer picks it up:

```sh
rustup target add i686-pc-windows-msvc
cargo build --release -p ddt-j2534 --bins --target i686-pc-windows-msvc
```

## Releases

Every tag `v*` builds the macOS, Windows and Linux installers and publishes them as a GitHub
release. Tags with a suffix (for example `v0.4.0-beta.1`) are marked as pre-releases.

## Project layout

| Crate | What |
|---|---|
| `crates/ddt-core` | ECU database, ECU file model, data codec, safety policy. No hardware I/O. |
| `crates/ddt-j2534` | J2534 interfaces: driver list, driver calls, the helper process that runs a driver. |
| `crates/ddt-transport` | Adapters (ELM327 family, Bluetooth LE, J2534), ISO-TP, ECU scan. Every request passes the safety policy before it reaches the adapter. |
| `crates/ddt-app` | The desktop application (Slint UI) and installer configuration. |
| `tools/i18n` | Translation tables; `build_po.py` regenerates the language files. |
| `tools/make_sample_db.py` | Builds the small made-up sample database used for the screenshots. |

## Disclaimer

DDT-Next talks to the control units of a vehicle. Wrong use, faulty adapters or software bugs can
damage a vehicle or make it unsafe. You use this software entirely at your own risk; it comes
without any warranty. Keep the battery charged, do not use it while driving, and back up a module
before you change anything.

DDT-Next is not affiliated with, endorsed by or sponsored by any vehicle or adapter manufacturer.
All product names and trademarks are the property of their owners and are used only to describe
compatibility.

## Community

Questions, ideas, test reports and bug reports are welcome on the
[DDT-Next Discord server](https://discord.gg/j4q8JBPYe). Bugs can also be reported as
[GitHub issues](https://github.com/gergosofalvi/DDT-Next/issues).

## Credits and licence

DDT-Next builds on the work of [DDT4All](https://github.com/cedricp/ddt4all) by Cédric Paillé and
contributors, and stays compatible with its ECU database format.

Licensed under the [GNU General Public License v3.0 or later](LICENSE). The Slint UI toolkit is
used under its GPLv3 option.
