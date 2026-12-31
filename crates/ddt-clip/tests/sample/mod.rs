//! A made-up CLIP folder that fits ECU files: one vehicle, one control unit
//! for each file, and a few repair sheets. Used by the tests and by
//! `examples/sample_folder.rs`, which makes data for screenshots.

use std::fmt::Write as _;
use std::path::Path;

use ddt_clip::container::write;
use ddt_core::model::EcuFile;

pub struct Unit<'a> {
    /// number of the control unit
    pub id: &'a str,
    pub address: &'a str,
    /// diagnostic version it answers with
    pub version: u8,
    pub file: &'a EcuFile,
    /// put before each name
    pub prefix: &'a str,
}

fn put(root: &Path, f: &str, b: &[u8]) {
    let p = root.join("CLIP").join(f);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}

fn escaped(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// The two files of a control unit: what it is called, and how it is read.
fn unit_files(u: &Unit) -> (String, Vec<u8>) {
    let (mut model, mut faults) = (String::new(), String::new());
    let mut blocks: Vec<(String, String)> = Vec::new();
    let mut n = 0;
    let mut shown = String::new();
    let reads = u
        .file
        .requests
        .iter()
        .filter(|r| r.sentbytes.starts_with("22"));
    for (s, r) in reads.enumerate() {
        let mut places = String::new();
        for (name, item) in &r.dataitems {
            n += 1;
            let d = &u.file.data[name];
            let mut inner = format!(
                r#"<Label defaultText="{}{}"/>"#,
                u.prefix,
                escaped(&name.to_uppercase())
            );
            let tag = if d.lists.is_empty() {
                let _ = write!(
                    inner,
                    r#"<Unit defaultText="{}"/><Limits min="0" max="200"/>"#,
                    escaped(&d.unit)
                );
                "Parameter"
            } else {
                inner.push_str("<Interpretation>");
                for (v, t) in &d.lists {
                    let _ = write!(
                        inner,
                        r#"<Correspondance value="{v}" defaultText="{}"/>"#,
                        escaped(t)
                    );
                }
                inner.push_str("</Interpretation>");
                "State"
            };
            let _ = write!(
                inner,
                r#"<Helps><Line><Label defaultText="Compare it with the reference value of the sheet."/></Line></Helps>"#
            );
            let _ = write!(
                model,
                r#"<{tag}s><{tag} name="V{n:03}" codeMR="PR{n:03}">{inner}</{tag}></{tag}s>"#
            );
            let _ = write!(shown, r#"<DataRef name="V{n:03}" type="{tag}"/>"#);
            let _ = write!(
                places,
                r#"<MnemoLocation name="_V{n}" startByte="{}" startBit="{}"/>"#,
                item.firstbyte, item.bitoffset
            );
            blocks.push((
                format!("Mnemonic\\_V{n}"),
                format!(
                    r#"<Mnemonic name="_V{n}"><MnemoDatas littleEndian="0" type="UNUM8" bitsLength="{}"/><ServiceIDs><ServiceID name="{s}"/></ServiceIDs></Mnemonic>"#,
                    d.bitscount
                ),
            ));
            blocks.push((
                format!("{tag}\\V{n:03}"),
                format!(
                    r#"<{tag} id="V{n:03}"><Computation><Value>_V{n}</Value><MnemoList><Mnemo name="_V{n}"/></MnemoList></Computation></{tag}>"#
                ),
            ));
        }
        blocks.push((
            format!("Service\\{s}"),
            format!(
                r#"<Service serviceID="{s}" delay="0"><Start><Request val="{}"/><Response><Simple val="62{}"><MnemoLocations>{places}</MnemoLocations></Simple></Response></Start></Service>"#,
                r.sentbytes,
                &r.sentbytes[2..]
            ),
        ));
    }
    for (i, d) in u.file.devices.iter().enumerate() {
        let _ = write!(
            faults,
            r#"<Default name="D{i:03}" codeMR="DF{i:03}"><Label defaultText="{}{} CIRCUIT"/><Helps><Line><Label defaultText="Look at the plug and the wiring first."/></Line></Helps></Default>"#,
            u.prefix,
            escaped(&d.name.to_uppercase())
        );
        blocks.push((
            format!("D{i:03}"),
            format!(r#"<DTCFault id="D{i:03}" codeDTC="{}"/>"#, d.dtc),
        ));
    }
    let model = format!(
        r#"<Ecu defaultText="{}"><Screens><Screen name="SP"><Function defaultText="ALL"><SubFunction defaultText="VALUES">{shown}</SubFunction></Function></Screen></Screens><Datas>{model}<Defaults>{faults}</Defaults></Datas></Ecu>"#,
        escaped(&u.file.ecuname)
    );
    let blocks: Vec<(&str, &str)> = blocks.iter().map(|(a, b)| (&a[..], &b[..])).collect();
    (model, write(&blocks))
}

pub fn folder(root: &Path, units: &[Unit]) {
    let (mut all, mut refs, mut can) = (String::new(), String::new(), String::new());
    for u in units {
        let _ = write!(
            all,
            r#"<EcuData name="{0}" doc="{0}" stdType="UDS"><ModelId>FG{0}.XML</ModelId><OptimizerId>SG{0}.XML</OptimizerId>
<ECUInformations><Address targetAddress="{1}"/><Ids><IdFrame request="22F1A0" response="62F1A0"/><IdByte rank="1" mask="FF" value="{2:02X}"/></Ids></ECUInformations></EcuData>"#,
            u.id, u.address, u.version
        );
        let _ = write!(
            refs,
            r#"<EcuKind idFamily="{}"><EcuRef name="{}"/></EcuKind>"#,
            u.id, u.id
        );
        let _ = write!(
            can,
            r#"<CanId targetAddress="{}" idTx="0745" idRx="0765"/>"#,
            u.address
        );
        let (model, services) = unit_files(u);
        put(
            root,
            &format!("EcuRenault/Sessions/FG{}.xml", u.id),
            model.as_bytes(),
        );
        put(
            root,
            &format!("EcuRenault/Sessions/SG{}.xml", u.id),
            &services,
        );
    }
    put(
        root,
        "EcuRenault/Uces.Xml",
        format!("<Uces>{all}</Uces>").as_bytes(),
    );
    put(root, "EcuRenault/StaticData.Xml", b"<S/>");
    put(
        root,
        "Vehicles/TCOM_001.xml",
        format!(
            r#"<Vehicle defaultText="SAMPLE CAR" vehTypeCode="X00"><Connector name="OBD"><CANNetwork canH="6" canL="14"><EcuList>{refs}</EcuList>{can}</CANNetwork></Connector></Vehicle>"#
        )
        .as_bytes(),
    );
    put(root, "Location/DiagOnCAN_GB.bqm", &write(&[("1", "Car")]));
}

const BODY: &str = "C000_001_001_O";
const LAMP: &str = "C000_002_001_O";
const NO_LIGHT: &str = "C000_003_001_S";

fn sheet(name: &str, title: &str, applies: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><servinfo id="x" Organe="{name}" sieconfigid="{applies}"><title>{title}</title><servinfosub id="s0">{body}</servinfosub></servinfo>"#
    )
}

/// Sheets for vehicle 1 (`TCOM_001`) and for a vehicle 2 the folder has no
/// name for. The unit is linked to the component of the body computer.
pub fn docs(root: &Path, unit: &str) {
    let steps = r#"<topic id="a"><title>1. Check the supply</title>
<ptxt>Connect the tool and look at <RN-CLIP-DISPLAY STATE-OR-PARAMETER-CODE="PR001" STATE-OR-PARAMETER-NAME="BATTERY VOLTAGE" DOMAIN-DESC="BODY"/>.</ptxt>
<caution><ptxt>Do not unplug the computer with the ignition on.</ptxt></caution>
<list1 type="ORDERED"><item1><ptxt>Clean the plug.</ptxt></item1><item1><ptxt>Measure the resistance &amp; note it.</ptxt></item1></list1>
<question><ptxt>Is the supply correct?</ptxt></question>
<result>YES</result><action><ptxt>Go to <intxref refid="b"/></ptxt></action>
<result>NO</result><action><ptxt>Repair the wiring, see <xref ref="C000_002_001_O-Headlight/000000-Generic/108-Checking the part" sie-id="C000_002_001_O_000000_108"/></ptxt></action></topic>
<topic id="b"><title>2. Check the lamp</title>
<table><tgroup><thead><row><entry>Pins</entry><entry>Value</entry></row></thead><tbody><row><entry>1 and 2</entry><entry>12 V</entry></row></tbody></tgroup></table>
<ptxt>Not there: <xref ref="C000_009_001_O-Relay/000000-Generic/108-Checking the part" sie-id="C000_009_001_O_000000_108"/></ptxt></topic>"#;
    let both = [
        (
            format!("{BODY}_951111_104_0001"),
            sheet(
                "C000_001_001_O-Body computer",
                "Confirming the fault",
                "X00",
                "<ptxt>Read the fault codes again after a drive.</ptxt>",
            ),
        ),
        (
            format!("{BODY}_951111_106_0001"),
            sheet(
                "C000_001_001_O-Body computer",
                "Passenger door lock: diagnosis",
                "X00/A1/001 X00/B2/002",
                steps,
            ),
        ),
        (
            format!("{LAMP}_000000_108_0001"),
            sheet(
                "C000_002_001_O-Headlight",
                "Checking the headlight",
                "X00",
                "<ptxt>Look for moisture in the housing.</ptxt>",
            ),
        ),
    ];
    let table = r#"<table><tgroup><thead><row><entry>Resource</entry><entry>Description</entry><entry>Condition</entry><entry>Value (km/h)</entry></row></thead><tbody>
<row><entry><ptxt>PR005 LOCK SPEED</ptxt></entry><entry>Speed</entry><entry>Ignition on</entry><entry>5 &lt; X &lt; 20</entry></row>
<row><entry><ptxt>PR005 OIL LEVEL</ptxt></entry><entry>Other</entry><entry>Ignition on</entry><entry>7</entry></row></tbody></tgroup></table>"#;
    let both = both.into_iter().chain([
        (
            format!("{BODY}_000000_102_0001"),
            sheet("C000_001_001_O-Body computer", "Reference values", "X00", table),
        ),
        (
            format!("{BODY}_000000_502_0001"),
            sheet("C000_001_001_O-Body computer", "Before and after replacing the computer", "X00", "<warning><ptxt>Note the configuration before the computer is replaced.</ptxt></warning>"),
        ),
    ]);
    let both: Vec<_> = both.collect();
    for v in ["001", "002"] {
        for (name, text) in &both {
            put(
                root,
                &format!("Documentation/DocDb{v}/SIE/{name}.xml"),
                text.as_bytes(),
            );
        }
    }
    put(
        root,
        &format!("Documentation/DocDb001/SIE/{NO_LIGHT}_000000_402_0001.xml"),
        sheet(
            "C000_003_001_S-Lights do not work",
            "Lights do not work",
            "X00",
            "<ptxt>Ask when it happens.</ptxt>",
        )
        .as_bytes(),
    );
    put(root, "Documentation/DocDb001/SIE/._x.xml", b"junk");
    put(
        root,
        &format!("Documentation/AnyDocLinks/ECUs/Doc_{unit}.xml"),
        format!(r#"<Doc><Ecu DocLink="{BODY}"/></Doc>"#).as_bytes(),
    );
}
