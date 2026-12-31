#!/usr/bin/env python3
"""Build a small sample ECU database (sample/ecu.zip) for demos and screenshots.

Every ECU, screen and value in it is made up: it belongs to no vehicle and
no manufacturer. Usage: python3 tools/make_sample_db.py [out_dir]
"""
import json
import sys
import zipfile
from pathlib import Path

W = 11000  # screen width in layout units
FONT = {"name": "Arial", "size": 10.0, "bold": "0", "italic": "0"}
BOLD = {"name": "Arial", "size": 10.0, "bold": "1", "italic": "0"}
TITLE = {"name": "Arial", "size": 14.0, "bold": "1", "italic": "0"}


def rect(left, top, width, height):
    return {"left": left, "top": top, "width": width, "height": height}


class Ecu:
    def __init__(self, name, group, addr, tx, rx, did_base):
        self.name, self.group, self.addr = name, group, addr
        self.tx, self.rx = tx, rx
        self.data, self.requests = {}, []
        self.screens, self.categories = {}, {}
        self.did = did_base
        self.devices = []

    # ---- data and requests ----
    def read(self, label, items):
        """One read request (22 DID) whose reply carries `items`:
        [(data name, definition, bytes)]."""
        did = f"{self.did:04X}"
        self.did += 1
        recv, byte, reply = {}, 4, "62" + did
        for name, d, n in items:
            self.data[name] = d
            recv[name] = {"firstbyte": byte, "ref": True}
            byte += n
            reply += "00" * n
        req = f"DataRead.{label}"
        self.requests.append({
            "name": req, "sentbytes": "22" + did, "replybytes": reply,
            "minbytes": byte - 1, "deny_sds": [], "receivebyte_dataitems": recv,
        })
        return req, did

    def write(self, label, did, name, n):
        req = f"DataWrite.{label}"
        self.requests.append({
            "name": req, "sentbytes": "2E" + did + "00" * n, "replybytes": "6E" + did,
            "minbytes": 3, "manualsend": True, "deny_sds": [],
            "sendbyte_dataitems": {name: {"firstbyte": 4}},
        })
        return req

    def fixed(self, name, sent, reply):
        self.requests.append({"name": name, "sentbytes": sent, "replybytes": reply,
                              "minbytes": len(reply) // 2, "manualsend": True, "deny_sds": []})
        return name

    def faults(self, devices):
        """Fault codes, and what the module notes about each of them."""
        self.devices = [{"name": n, "dtc": c, "dtctype": 2} for c, n in devices]
        self.data["DTCFailureType"] = {"bitscount": 8, "lists": {
            "17": "short circuit to ground", "19": "open circuit", "0": "no detail"}}
        self.data["StatusOfDTC"] = {"bitscount": 8}
        self.requests.append({
            "name": "ReadDTCInformation.ReportDTC", "sentbytes": "1902FF", "replybytes": "5902FF",
            "minbytes": 3, "shiftbytescount": 4, "deny_sds": [], "receivebyte_dataitems": {
                "DTCFailureType": {"firstbyte": 6}, "StatusOfDTC": {"firstbyte": 7}}})
        self.fixed("ClearDiagnosticInformation.All", "14FFFFFF", "54")
        for rec, name, d in (("80", "Mileage at the fault", num(24, 1, 0, "km")),
                             ("82", "Times it happened", num(8, 1, 0, ""))):
            self.data[name] = d
            self.requests.append({
                "name": f"ReadDTCInformation.Extended.{name}", "sentbytes": "1906000000" + rec,
                "replybytes": "5906", "minbytes": 6, "deny_sds": [],
                "receivebyte_dataitems": {name: {"firstbyte": 8}}})
        self.fixed("ReadDTCInformation.Snapshot", "1904000000FF", "5904")

    # ---- screens ----
    def screen(self, category, title, rows, buttons=()):
        """rows: (kind, data name, request) with kind 'display' or 'input'."""
        labels = [{"text": title, "color": "rgb(30,41,59)", "alignment": "2",
                   "fontcolor": "rgb(255,255,255)", "bbox": rect(120, 120, W - 240, 420),
                   "font": TITLE}]
        h = 600 + 520 * len(rows) + (700 if buttons else 0) + 300
        labels.append({"text": "", "color": "rgb(241,245,249)", "alignment": "0",
                       "fontcolor": "rgb(0,0,0)", "bbox": rect(360, 700, W - 720, 520 * len(rows) + 200),
                       "font": FONT})
        displays, inputs = [], []
        y = 800
        for kind, name, req in rows:
            item = {"text": name, "request": req, "color": "rgb(241,245,249)",
                    "fontcolor": "rgb(15,23,42)", "width": 4200,
                    "rect": rect(600, y, 7400, 400), "font": FONT}
            (displays if kind == "display" else inputs).append(item)
            y += 520
        btns = []
        x = 600
        for text, sends in buttons:
            btns.append({"text": text, "uniquename": f"{text}_0",
                         "rect": rect(x, y + 260, 2600, 460), "font": BOLD, "messages": [""],
                         "send": [{"Delay": "0", "RequestName": s} for s in sends]})
            x += 2900
        self.screens[title] = {"width": W, "height": h, "color": "rgb(255,255,255)",
                               "labels": labels, "displays": displays, "inputs": inputs,
                               "buttons": btns, "presend": []}
        self.categories.setdefault(category, []).append(title)

    def files(self):
        ecu = {
            "ecuname": self.name, "autoidents": [], "endian": "Big", "devices": self.devices,
            "obd": {"protocol": "CAN", "send_id": self.tx, "recv_id": self.rx,
                    "funcaddr": self.addr, "funcname": self.group},
            "data": self.data, "requests": self.requests,
        }
        layout = {"screens": self.screens, "categories": self.categories}
        db = {"address": self.addr, "group": self.group, "protocol": "CAN",
              "projects": ["SAMPLE"], "ecuname": self.name, "autoidents": []}
        return ecu, layout, db


def num(bits, step, offset, unit, fmt=".0", comment=""):
    return {"bitscount": bits, "scaled": True, "step": step, "offset": offset,
            "divideby": 1, "unit": unit, "format": fmt, "comment": comment}


def lst(values, comment=""):
    return {"bitscount": 8, "lists": {str(i): v for i, v in enumerate(values)}, "comment": comment}


def ascii_(n, comment=""):
    return {"bitscount": 8 * n, "bytescount": n, "byte": True, "bytesascii": True, "comment": comment}


def identification(e):
    r, _ = e.read("Identification", [
        ("Part number", ascii_(10), 10),
        ("Software version", ascii_(6), 6),
        ("Hardware version", ascii_(6), 6),
        ("Supplier", ascii_(8), 8),
    ])
    e.screen("Diagnosis", "Identification", [
        ("display", "Part number", r), ("display", "Software version", r),
        ("display", "Hardware version", r), ("display", "Supplier", r),
    ])


def sessions(e):
    d = e.fixed("StartDiagnosticSession.Default", "1001", "5001")
    x = e.fixed("StartDiagnosticSession.Extended", "1003", "5003")
    p = e.fixed("StartDiagnosticSession.Programming", "1002", "5002")
    c = e.fixed("ClearDiagnosticInformation.All", "14FFFFFF", "54")
    r, _ = e.read("ActiveSession", [("Active session", lst(["Default", "Programming", "Extended"]), 1)])
    e.screen("Diagnosis", "Session management", [("display", "Active session", r)],
             buttons=[("Default session", [d]), ("Extended session", [x]),
                      ("Programming session", [p])])
    e.screen("Diagnosis", "Fault memory", [("display", "Active session", r)],
             buttons=[("Clear fault memory", [c])])


def engine():
    e = Ecu("Engine control (sample)", "ECM", "7A", "7E0", "7E8", 0xD000)
    r, _ = e.read("LiveData", [
        ("Engine speed", num(16, 0.25, 0, "rpm"), 2),
        ("Coolant temperature", num(8, 1, -40, "°C"), 1),
        ("Intake air temperature", num(8, 1, -40, "°C"), 1),
        ("Battery voltage", num(8, 0.1, 0, "V", ".1"), 1),
        ("Throttle position", num(8, 0.4, 0, "%", ".1"), 1),
        ("Vehicle speed", num(8, 1, 0, "km/h"), 1),
    ])
    e.screen("Diagnosis", "Live data", [
        ("display", n, r) for n in ["Engine speed", "Coolant temperature", "Intake air temperature",
                                    "Battery voltage", "Throttle position", "Vehicle speed"]])
    rc, did = e.read("IdleSpeed", [("Idle speed setting", lst(["Low", "Normal", "High"]), 1)])
    wc = e.write("IdleSpeed", did, "Idle speed setting", 1)
    rf, did2 = e.read("FanMode", [("Cooling fan mode", lst(["Automatic", "Always on", "Off"]), 1)])
    wf = e.write("FanMode", did2, "Cooling fan mode", 1)
    e.screen("Configuration", "Engine configuration", [
        ("display", "Idle speed setting", rc), ("input", "Idle speed setting", wc),
        ("display", "Cooling fan mode", rf), ("input", "Cooling fan mode", wf),
    ], buttons=[("Write idle speed", [wc]), ("Write fan mode", [wf])])
    identification(e)
    sessions(e)
    return e


def body():
    e = Ecu("Body control (sample)", "BCM", "26", "745", "765", 0xC100)
    r1, d1 = e.read("DaytimeLights", [("Daytime running lights", lst(["Off", "On"]), 1)])
    w1 = e.write("DaytimeLights", d1, "Daytime running lights", 1)
    r2, d2 = e.read("AutoLights", [("Automatic headlights", lst(["Off", "On"]), 1)])
    w2 = e.write("AutoLights", d2, "Automatic headlights", 1)
    r3, d3 = e.read("FollowMeHome", [("Follow-me-home time", num(8, 1, 0, "s"), 1)])
    w3 = e.write("FollowMeHome", d3, "Follow-me-home time", 1)
    e.screen("Configuration", "Lighting", [
        ("display", "Daytime running lights", r1), ("input", "Daytime running lights", w1),
        ("display", "Automatic headlights", r2), ("input", "Automatic headlights", w2),
        ("display", "Follow-me-home time", r3), ("input", "Follow-me-home time", w3),
    ], buttons=[("Write lighting", [w1, w2, w3])])
    r4, d4 = e.read("AutoLock", [("Automatic door lock", lst(["Off", "On"]), 1)])
    w4 = e.write("AutoLock", d4, "Automatic door lock", 1)
    r5, d5 = e.read("LockSpeed", [("Lock speed", num(8, 1, 0, "km/h"), 1)])
    w5 = e.write("LockSpeed", d5, "Lock speed", 1)
    e.screen("Configuration", "Doors", [
        ("display", "Automatic door lock", r4), ("input", "Automatic door lock", w4),
        ("display", "Lock speed", r5), ("input", "Lock speed", w5),
    ], buttons=[("Write doors", [w4, w5])])
    e.faults([(0x9595, "Daytime running light, left"), (0x9596, "Daytime running light, right"),
              (0x9510, "Driver door lock"), (0x9511, "Passenger door lock"),
              (0x9520, "Wiper motor"), (0x9560, "Light switch")])
    identification(e)
    sessions(e)
    return e


def audio():
    e = Ecu("Infotainment (sample)", "Audio", "13", "712", "732", 0xA200)
    r1, _ = e.read("AudioState", [
        ("Volume", num(8, 1, 0, ""), 1),
        ("Balance", num(8, 1, -10, ""), 1),
        ("Speed dependent volume", lst(["Off", "Low", "Medium", "High"]), 1),
    ])
    e.screen("Diagnosis", "Audio", [("display", n, r1) for n in
                                    ["Volume", "Balance", "Speed dependent volume"]])
    r2, d2 = e.read("Region", [("Region", lst(["Europe", "North America", "Asia", "Other"]), 1)])
    w2 = e.write("Region", d2, "Region", 1)
    r3, d3 = e.read("Language", [("Language", lst(["English", "German", "French", "Hungarian"]), 1)])
    w3 = e.write("Language", d3, "Language", 1)
    e.screen("Configuration", "Configuration", [
        ("display", "Region", r2), ("input", "Region", w2),
        ("display", "Language", r3), ("input", "Language", w3),
    ], buttons=[("Write configuration", [w2, w3])])
    identification(e)
    sessions(e)
    return e


def main():
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "sample")
    out.mkdir(parents=True, exist_ok=True)
    db = {}
    with zipfile.ZipFile(out / "ecu.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for e in (engine(), body(), audio()):
            ecu, layout, entry = e.files()
            fname = e.name.split(" (")[0].replace(" ", "_") + "_sample.json"
            z.writestr(fname, json.dumps(ecu, indent=1, ensure_ascii=False))
            z.writestr(fname + ".layout", json.dumps(layout, indent=1, ensure_ascii=False))
            db[fname] = entry
        z.writestr("db.json", json.dumps(db, indent=1))
    print(f"{out / 'ecu.zip'}: {len(db)} sample ECUs")


if __name__ == "__main__":
    main()
