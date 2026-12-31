# Changelog

## 0.8.0

This version helps you to understand a fault, not only to read it. Everything new
is in beta and only reads: nothing is written to the car.

New:

- **Documentation** (beta): a third mode beside DDT and CLIP, with repair guides,
  descriptions of fault codes, checks of parts and reference values. Choose a
  module and a fault, and follow the guide step by step: how to confirm the
  fault, what to check, and what to do before and after the repair.
- **Search and browse** the guides by brand, vehicle, module, part, symptom or
  fault code, or look for any word in their texts. No car is needed for this.
- **Clear names in DDT mode**: press the new **i** button beside a value or a
  fault to see its workshop name, help text and limits. The name from the
  database always stays visible, and a workshop name appears only when the
  control unit is surely the same one.
- **Expected values** beside the measured ones in DDT and CLIP mode, together
  with the condition they are valid for.
- **When and how a fault happened**: reads the mileage, the counters and the
  values the module saved with a fault, where the module supports it.
- One click leads from a fault to its repair guide.

Good to know:

- This documentation is not part of DDT-Next. You need the folder named
  `Documentation` of your own CLIP installation: copy it into
  `Documents/DDT-Next/CLIP/`. The README and the **What goes where** page in the
  app show the details. Without it everything else works as before.
- The guides stay in the language of your copy. Not every vehicle and not every
  fault has one.
- Tested with real data files and in demo mode, not yet on a car. Reports are
  welcome.

## 0.7.1

The first published 0.7 version; 0.7.0 has no installers.

**If you write with 0.6.0 or older, please update.** A write there could reset
other settings of the module to their defaults, see "Fixed".

New:

- **CLIP mode** (beta, read-only): a second mode that uses your own `CLIP`
  folder. Vehicle list, search for control units, fault codes with help,
  identification, and values with continuous reading. The README says what to
  copy where.
- **CLIP mode writes nothing in this version.** It shows what could be changed
  (actuator tests, configuration, resets, system settings, VIN) and the exact
  bytes that would be sent, but sends none of it, and it does not clear fault
  codes. Writing is being tested on real cars and comes in a later version.
- CLIP mode tests every control unit it opens and saves everything it could
  read as a backup.
- **Fault codes** of the open module in DDT mode: read them with their names,
  and clear them in expert mode after a confirmation (beta).
- **Restore a backup** in DDT mode (beta): choose a backup of the open module,
  see what would change and choose the values to write back. Needs expert mode,
  asks twice, saves the present values first, checks each value and stops at
  the first problem.
- Expert mode has a red frame, and it ends by itself on connecting,
  disconnecting and changing between DDT and CLIP.

Fixed:

- A write sent the defaults of the database for everything in the same request
  that was not changed, such as the other settings of a radio. The present
  value is now read right before each write and only your changes differ, also
  for parameters the screen does not show. If a present value is not known,
  nothing is sent. After the write it is read again and compared.
- After a scan with an open module, requests could go to the address scanned
  last.
- Long answers of control units that do not pad their last CAN frame were
  refused.

Fault clearing, restoring and CLIP mode were tried in demo mode and with a
simulated adapter so far, not on real cars. Use them at your own risk, and
please report how they do.

## 0.6.0

- **J2534 (PassThru) interfaces** on Windows: choose "J2534 PassThru" as the
  adapter, then the driver of your interface. Every installed J2534-1 04.04
  driver is listed, 32-bit ones too. Scan, screens, writing, backup, voltage
  and adapter diagnostics work as with the other adapters. This is new and was
  only tested with simulated drivers: please report how your interface does.
- Vehicle names are part of the app (based on the list of DDT4All, tidied up):
  vehicles are grouped by brand without any extra file. Your own
  `vehicles.json` next to `ecu.zip` can replace names; a `projects.json` adds
  names the app does not know.
- Vehicles can be searched by model name and by project code, together and in
  any order. Upper case, accents and punctuation do not matter, "5" also finds
  "V", and the type code from the car's papers is found too. A search looks
  through every vehicle, also when a brand is open.
- The vehicle list shows the name and the code: "Model / CODE".
- A names list (`projects.json`) copied next to an open database is used at
  once. Before, the app had to be started again.
- `projects.json.txt`, `Projects.json` and files with a byte order mark are
  accepted, and several names lists complete each other.
- `ecu.zip` and the names list are read only from the data folder
  (`Documents/DDT-Next`, or the one chosen in **File → Settings…**). The app no
  longer looks next to itself, in old DDT4All folders or in the folder where
  `ecu.zip` was picked before 0.5.1. If yours is still there, copy it over.

## 0.5.2

- The left side (vehicle and module lists) can be resized by dragging its edge,
  like the log. Both sizes are kept for the next start.
- The battery voltage is shown in demo mode and for an opened backup too. A
  backup now saves the voltage measured by the adapter; for older backups the
  battery voltage read from the module is shown, if there is one.

## 0.5.1

- One folder for everything: `ecu.zip` is expected in `Documents/DDT-Next`, and
  backups and logs go there too, on Windows, macOS and Linux. **File →
  Settings…** has this one folder instead of separate ones for backups and logs.
- Until there is a database, the start page shows this folder with an **Open
  folder** button. `ecu.zip` is loaded by itself once the copy is finished; there
  is no need to pick it any more.
- An `ecu.zip` picked in an earlier version is still found, and backups from an
  earlier backup folder stay in the list.
- The database box above the vehicle list is gone.
- Vehicles are picked in two steps: first the brand, then the model. Vehicles
  without a known brand are under "Other". The search still looks through every
  vehicle.
- Placeholder entries such as `#TEXT` no longer show up as vehicles.

## 0.5.0

Many of these changes come from the first detailed tester feedback. Thank you
[@KarelSvo](https://github.com/KarelSvo) for the suggestions, the ideas and the
warning about requests that can reset a module
([#1](https://github.com/gergosofalvi/DDT-Next/issues/1))!

### Connection

- **Auto speed**: USB adapters are tried at 38400, 115200, 500000, 1000000 and
  2000000 baud. The speeds can still be set by hand, now up to 2000000.
- The port list shows only ports that can be an adapter. Modems, GPS receivers
  and system ports are hidden; "Show all serial ports" brings them back.
- An adapter plugged in after the start shows up in the list by itself.
- Bluetooth LE: the search and the connection are retried, and late answers no
  longer mix with the next one.
- A lost adapter (unplugged, out of range) is noticed and reported.
- The top bar shows the type, the name and the voltage of the connected
  adapter. The voltage flashes red when it is below 12 V.
- **Adapter diagnostics**: version, voltage, protocol and CAN status, with an
  export that includes the log of the session.

### Safety

- `22` requests shorter than 3 bytes reset some modules to the factory state.
  They no longer count as reads: read-only mode blocks them and a backup leaves
  them out.
- Requests that can seriously damage a module (manufacturer resets such as
  `11 40`, short `22` requests, programming mode, software download, memory
  writes, erase) need their own confirmation every time, in expert mode too.
- Before the first write to a module that has no backup, the app offers to make
  one, then goes on with the change.

### Application

- `ecu.zip` and `projects.json` are found by themselves next to the app or in
  its `resources` folder.
- Vehicles are listed alphabetically by name.
- **Updates**: the app looks for a new release and can install it. The download
  is checked against the checksums of the release.
- **Report a problem** opens a prefilled GitHub issue with the version, system,
  adapter and the end of the log. VINs are masked, and nothing is sent before
  you submit it.
