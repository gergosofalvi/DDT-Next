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
**CLIP mode, clearing fault codes and restoring a backup are new and in beta**: so far they were
only tried in demo mode and with a simulated adapter. **Documentation mode, the workshop names in
DDT mode and the circumstances of a fault** are newer still, and also untested on a car; they only
read.
**CLIP mode is read-only for now**: it shows
what could be changed, but writes nothing to the car. Tests on real cars, including writing a VIN
and sending other commands, are under way, and the results will be published here.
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
- **Only what you change is written**: one request often carries many settings. DDT-Next reads the
  present values right before the write, changes only yours and leaves the rest as it is. If a
  present value is not known, nothing is sent. After the write it is read back and compared.
- **Changed values in red**: the value that will be written is highlighted against the value read.
- **Fields without an answer in orange**: you see at once which values the ECU did not return.
- **ECU scan** (CAN): exact matches in green, approximate matches in yellow, hand-added ECUs in
  black. The vehicle and its modules are remembered, per connection profile too.
- **Read-only module backup**: every readable parameter is read and saved (`backup.json`,
  `values.csv`, `report.txt`) together with a vector (SVG) and a full-resolution PNG picture of
  every screen. Only pure read services are used.
- **Fault codes**: read them with their names from the ECU database, and clear them in expert mode
  after a confirmation. *Beta.*
- **Restore a backup**: choose a backup of the open module, see exactly which values would change,
  choose the ones to write back. Needs expert mode and two confirmations, saves the present values
  first, checks every value after writing it and stops at the first problem. *Beta.*
- **CLIP mode**: a second, workshop-style way to look at the car: faults with help, identification,
  values, and an automatic test with a backup. Read-only in this version. See
  [CLIP mode](#7-clip-mode-beta). *Beta.*
- **Documentation**: repair guides, fault descriptions and reference values from your own CLIP
  installation. Choose a fault and follow its guide step by step, or search and browse by brand,
  vehicle, module, part or fault code. See [Documentation](#8-documentation-beta). *Beta.*
- **"i" buttons in DDT mode**: with a `CLIP` folder in place, the technical names of the database get
  their workshop names. Press **i** beside a value or a fault to see that name, its help text and its
  limits. Names are shown only if the control unit surely is the same one; the DDT name always stays.
- **Expected values** in both modes, taken from the repair guides and shown with their condition,
  such as "ignition on, engine stopped". *Beta.*
- **When and how a fault happened**: many modules note the mileage, the number of times and the
  values at that moment. DDT mode can read these notes for each fault. *Beta.*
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

Planned: writing in CLIP mode once it is tested on real cars, KWP2000 / ISO 9141 ECUs, plugins and more.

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

### 7. CLIP mode (beta)

The **DDT / CLIP** switch in the top bar changes between the two ways of working:

| | DDT | CLIP |
|---|---|---|
| Data | `ecu.zip` | your own `CLIP` folder |
| Shows | the engineers' screens with every parameter | the workshop's view: faults, values, tests, configuration |
| Writes to the car | in expert mode | **no, read-only in this version** |

1. Copy the data first: [What to copy where](#what-to-copy-where).
2. Choose the vehicle and press **Search control units**. Only reads are sent.
3. Open a control unit. An **automatic test** runs every time: fault codes, identification and every
   value that can be read. The result is saved as a **backup** in the `backups` folder. It only
   reads, and it can be stopped.
4. **Fault codes** shows the faults with their help texts and the values that belong to them.
   **Identification** and **Values** show what the control unit tells about itself; values can be
   read continuously.
5. **Commands** shows what the control unit could be told to do: tests of lamps, relays and motors,
   configuration, resets, writing the VIN, system settings. You can fill in a new value and see the
   exact bytes that would be sent. **Nothing is sent.**

> **Read-only for now.** In this version CLIP mode writes nothing to the car: no fault clearing, no
> commands, no settings, no VIN. Expert mode cannot be switched on there, and such requests are also
> refused where they would leave the app. Writing is being tested on real cars and will be switched
> on in a later version; test results will follow. As with everything in DDT-Next, you use it at
> your own risk.

If the repair guides are in the folder too, a value that has a reference shows it as
**expected**, and a fault opens its guide with one click.

Not there yet: writing, guided procedures without a description of their steps in the folder
(learning keys, injector codes and more), restoring a backup made in CLIP mode, and control units on
the old one-wire line.

### 8. Documentation (beta)

The third choice of the switch in the top bar helps you to find the cause of a fault and to repair
it. It needs no car and sends nothing.

> **Not part of DDT-Next.** You need the folder named `Documentation` of your own **CLIP**
> installation, copied to `Documents/DDT-Next/CLIP/Documentation`. See
> [What to copy where](#what-to-copy-where). The **What goes where** page in the app shows which
> folders were found and which are missing.

What you find there:

| | |
|---|---|
| **Fault repair guide** | How to confirm a fault, what to check, step by step with yes and no, and what to do before and after the repair. |
| **Fault descriptions** | What a fault code means and how the fault is detected. |
| **Reference values** | What a value should be, and under which condition. They also appear as **expected** beside the measured values in DDT and CLIP mode. |
| **Checks and symptoms** | Checks of single parts, and symptoms without a fault code. |

How to use it:

1. Choose the brand and the vehicle on the left, or leave them on "all".
2. In **Fault repair guide** choose a module, then a fault. Every fault has its code in brackets,
   such as "Passenger door lock circuit (9511-11, B1511)". The arrows lead through its sheets.
3. **All sheets** shows everything else too: filter by module, part, symptom or method.
4. Or just search: `5050`, `5050-04`, `C1050` and names all work. **Search in the texts too** looks
   inside every sheet, which takes longer the first time.
5. When you read faults in DDT or CLIP mode, the **Docs** button beside a fault opens its guide.

<p align="center"><img src="docs/media/documentation-guide.png" width="80%" alt="The fault repair guide with made-up sample data"></p>

**When and how a fault happened** (mileage, counters, the values at that moment) belongs here too,
but comes from the car itself: press **i** at a fault in DDT mode, then **Read when and how**. This
needs no extra folder, only a module that keeps such notes.

Not every vehicle and not every fault has a guide. The guides stay in the language of your copy,
often English. A guide for another vehicle can give other values, so look at the line that says
what it applies to.

## Install

Download the installer for your system from the
[Releases](https://github.com/gergosofalvi/DDT-Next/releases) page:

| System | File |
|---|---|
| macOS | `.dmg` |
| Windows | `-setup.exe` |
| Linux | `.AppImage` or `.deb` |

### What to copy where

DDT-Next contains no vehicle data. You bring your own, and it all goes into **one folder**:
`Documents/DDT-Next`, or the one chosen in **File → Settings…**. The app looks nowhere else. The
start page shows the folder and opens it with one click.

```text
Documents/DDT-Next/
├── ecu.zip                     for DDT mode: copy it as it is, do not unpack it
├── CLIP/                       for CLIP mode and Documentation: the folder, unpacked
│   ├── Ecu…/                   the folder whose name starts with "Ecu"
│   │   ├── Uces.Xml            list of the control units
│   │   ├── StaticData.Xml
│   │   ├── Sessions/           FG….xml and SG….xml, two files for each control unit
│   │   └── Scenarios/          needed to show the VIN command
│   ├── Vehicles/               TCOM_….Xml, one for each vehicle
│   ├── Location/               DiagOnCAN_XX.bqm, the texts of each language
│   └── Documentation/          for Documentation mode and the expected values
│       ├── DocDb…/SIE/         ….xml, the repair guides; one DocDb folder for each vehicle
│       └── …DocLinks/ECUs/     Doc_….xml, which sheets belong to which control unit
├── backups/                    made by the app
└── logs/                       made by the app
```

1. Start DDT-Next once, so that the folder is there, and open it from the start page.
2. **DDT mode:** copy `ecu.zip` into it. This is the database DDT4All users know. It is found by
   itself. An unpacked folder of many `.xml` files is not read and not needed: `ecu.zip` has the
   same kind of data in one file.
3. **CLIP mode:** make a folder named `CLIP` and copy your own three folders shown above into it.
   Keep the names of the files and folders. Nothing else is needed.
4. **Documentation:** copy the whole folder named `Documentation` into the same `CLIP` folder.
   - You have the right one if it holds folders named `DocDb` and a number, and one whose name ends
     with `DocLinks`. It is not always beside the three folders above: it can be under `Data` in
     another part of the same installation. Search for the name `DocDb`.
   - `DocDb…` is needed. Copy all of them, or only those of your vehicles.
   - `…DocLinks` gives the fault codes their names. Without it there are only codes.
   - The three folders of step 3 give the names of brands and vehicles. Without them the vehicles
     are only numbers.
   - It is a few hundred thousand small files, so copying can take a while. Do not rename anything.
5. Switch to CLIP mode or Documentation, or press **Look again** there.

| You want | You need |
|---|---|
| DDT mode | `ecu.zip` |
| CLIP mode, "i" names in DDT mode | `Ecu…`, `Vehicles`, `Location` |
| Documentation, expected values | `Documentation`, best together with the three above |

You need only the data of the mode you want to use. Which cars is it for? If there is a diamond on
the grille, or a sister make from the same family, you are in the right place. We do not provide
this data and cannot help you find it: use only what you may use.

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
| `crates/ddt-clip` | Reader for the data of CLIP mode: vehicles, control units, faults, values, commands; the repair guides; matching names with the ECU database. |
| `crates/ddt-app` | The desktop application (Slint UI) and installer configuration. |
| `tools/i18n` | Translation tables; `build_po.py` regenerates the language files. |
| `tools/make_sample_db.py` | Builds the small made-up sample database used for the screenshots. |

## Disclaimer

DDT-Next talks to the control units of a vehicle. Wrong use, faulty adapters or software bugs can
damage a vehicle or make it unsafe. You use this software entirely at your own risk; it comes
without any warranty. This is true above all for expert mode, clearing fault codes and restoring
backups. CLIP mode is in beta and read-only: its values can be wrong or missing. Names, expected
values and repair guides come from the data you copied and may be for another version of your
vehicle: they help you look, they do not replace the workshop manual. Keep the battery
charged, do not use it while driving, and back up a module before you change anything.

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
