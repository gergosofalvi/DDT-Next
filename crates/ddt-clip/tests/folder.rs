//! The whole way with a small made-up CLIP folder: vehicle, control unit,
//! values, faults and commands.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ddt_clip::command::{run, Format, Outcome, PlanError, Step};
use ddt_clip::container::write;
use ddt_clip::db::ClipDb;
use ddt_clip::ecu::{Command, Ecu, Input, Item, Kind};
use ddt_clip::faults::Presence;
use ddt_clip::hex_bytes;
use ddt_clip::script::{self, Action, End, Host, Sent, View};

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hex(s: &str) -> Vec<u8> {
    hex_bytes(s).unwrap()
}

const UNITS: &str = r#"<Uces>
<EcuData name="500" doc="BODY  TEST" stdType="STD_B">
 <ModelId>FG500.XML</ModelId><OptimizerId>SG500.XML</OptimizerId>
 <ECUInformations><Address targetAddress="26"/>
 <Frames><StartDiagSession request="10C0" response="50C0"/><StopDiagSession request="1081"/>
 <KeepAlive request="3E01"/></Frames>
 <Ids><IdFrame request="2180" response="6180"/><IdByte rank="6" mask="FF" value="04"/></Ids>
 </ECUInformations></EcuData>
<EcuData name="501" stdType="UDS"><ModelId>FG501.XML</ModelId><OptimizerId>SG501.XML</OptimizerId></EcuData>
<EcuData name="502" stdType="STD_A"><ModelId>fg502.xml</ModelId><OptimizerId>sg502.xml</OptimizerId>
 <ECUInformations><Address targetAddress="7a"/></ECUInformations></EcuData>
<EcuData name="503" stdType="FAILFLAG"><ModelId>fg503.xml</ModelId><OptimizerId>sg503.xml</OptimizerId></EcuData>
</Uces>"#;

const VEHICLE: &str = r#"<?xml version="1.0"?><Vehicle codetext="1" defaultText="CAR" vehTypeCode="X00">
<Connector name="OBD"><CANNetwork canH="13" canL="12"><CanId targetAddress="26" idTx="0001" idRx="0002"/></CANNetwork>
<CANNetwork canH="6" canL="14"><CANNetworkParams brp="0"/>
<EcuList><EcuKind idFamily="4"><EcuRef name="500"/><EcuRef name="501"/><EcuRef name="502"/><EcuRef name="999"/></EcuKind></EcuList>
<CanId targetAddress="26" idTx="0745" idRx="0765"/></CANNetwork></Connector></Vehicle>"#;

const MODEL: &str = r#"<Ecu codetext="2" defaultText="BODY">
<Screens>
 <Screen name="DE"><DataRef name="D001" type="Default"/></Screen>
 <Screen name="SP"><Function codetext="" defaultText="LIGHTS"><SubFunction codetext="" defaultText="FRONT">
   <DataRef name="P001" type="Parameter"/><DataRef name="E001" type="State"/></SubFunction></Function></Screen>
</Screens>
<Datas>
 <Identifications><Identification name="I001" codeMR="ID001"><Label codetext="" defaultText="VIN"/></Identification>
  <Identification name="I002" codeMR="ID002"><Label defaultText="Settings"/></Identification></Identifications>
 <States><State name="E001" codeMR="ET001"><Label defaultText="Mode"/><Interpretation>
   <Correspondance value="0" codetext="10" defaultText="OFF"/><Correspondance value="1" codetext="11" defaultText="ON"/></Interpretation></State></States>
 <Parameters>
  <Parameter name="P001" codeMR="PR001"><Label defaultText="Battery"/><Unit defaultText="V"/><Format>1</Format><Limits min="9" max="15"/></Parameter>
  <Parameter name="P002"><Label defaultText="Distance"/><Unit defaultText="km"/></Parameter></Parameters>
 <Defaults><Eraser><DataRef name="R001" type="Command"/></Eraser>
  <Default name="D001" codeMR="DF001"><Label defaultText="LAMP"/><MemorisedInfo><DataRef name="P002" type="Parameter"/></MemorisedInfo>
   <Helps><Line><Label defaultText="1.DEF"/><Label defaultText=" : "/><Label defaultText="open"/></Line>
          <Line><Label defaultText="2.DEF"/><Label defaultText=" : "/><Label defaultText="short"/></Line></Helps>
   <Caracterisation><Correspondance value="1" defaultText="1.DEF"/><Correspondance value="2" defaultText="2.DEF"/></Caracterisation></Default></Defaults>
 <Commands>
  <Command name="R001" type="RZ"><Label defaultText="Clear"/></Command>
  <Command name="A001" codeMR="AC001" type="AC"><Label defaultText="Pump"/><PrerequisiteMessage defaultText="Engine off"/></Command>
  <Command name="C001" codeMR="CF001" type="CF"><Label defaultText="Mode"/><DataList><DataRef name="E001" type="State"/></DataList>
   <InputList><InputData><Correspondance value="00" codetext="10"/><Correspondance value="01" codetext="11"/></InputData></InputList></Command>
  <Command name="V001" type="VP"><Label defaultText="VIN"/></Command>
  <Command name="V002" type="VP"><Label defaultText="Index"/><InputList><InputData>ASCII</InputData></InputList></Command>
  <Command name="V003" type="VP"><Label defaultText="Unlock"/></Command>
  <Command name="S001" type="SC"><Label defaultText="Guided"/><Scenario>scm:x#y.xml</Scenario></Command>
  <Command name="V010" codeMR="VP010" type="VP"><Label defaultText="Write VIN"/><Scenario>scm:SCEN_ECRI_CODEVINUDS#scen_ecri_codevinuds_a.xml</Scenario></Command>
  <Command name="V011" codeMR="VP011" type="VP"><Label defaultText="Write VIN"/><Scenario>scenEngine:scenEngine?ScenEngine#scen=Configuration du code VIN&amp;ecu=500</Scenario></Command>
  <Command name="V012" codeMR="VP012" type="VP"><Label defaultText="Write VIN"/><Scenario>scm:scen_ecri_codevin#missing.xml</Scenario></Command>
  <Command name="S002" type="SC"><Label defaultText="Form"/><Scenario>scm:SCEN_ECRI_GENERIQUE2#SCEN_ECRI_GENERIQUE2_500.xml</Scenario></Command>
  <Command name="S003" type="SC"><Label defaultText="Form"/><Scenario>scm:scen_ecri_generique2#scen_ecri_generique2_501.xml</Scenario></Command>
  <Command name="S004" type="SC"><Label defaultText="Script"/><Scenario>scenEngine:scenEngine?ScenEngine#scen=Pump test&amp;ecu=500</Scenario></Command>
  <Command name="S005" type="SC"><Label defaultText="Script"/><Scenario>scenEngine:scenEngine?ScenEngine#scen=Odd&amp;ecu=500</Scenario></Command>
  <Command name="V020" codeMR="VP020" type="VP"><Label defaultText="Private 1"/><InputList><InputData>ASCII</InputData></InputList></Command>
  <Command name="V021" codeMR="VP021" type="VP"><Label defaultText="Private 2"/><InputList><InputData>ASCII</InputData></InputList></Command>
 </Commands>
</Datas></Ecu>"#;

fn place(name: &str, byte: usize, bit: usize) -> String {
    format!(
        r#"<MnemoLocations><MnemoLocation name="{name}" startByte="{byte}" startBit="{bit}"/></MnemoLocations>"#
    )
}

fn service(id: u32, request: &str, params: &str, ok: &str, places: &str) -> (String, String) {
    (
        format!("Service\\{id}"),
        format!(
            r#"<Service serviceID="{id}" delay="0"><Start><Request val="{request}">{params}</Request><Response><Simple val="{ok}">{places}</Simple></Response></Start></Service>"#
        ),
    )
}

fn mnemonic(name: &str, kind: &str, bits: u32, service: u32) -> (String, String) {
    (
        format!("Mnemonic\\{name}"),
        format!(
            r#"<Mnemonic name="{name}"><MnemoDatas littleEndian="0" type="{kind}" bitsLength="{bits}"/><ServiceIDs><ServiceID name="{service}"/></ServiceIDs></Mnemonic>"#
        ),
    )
}

fn calc(tag: &str, id: &str, formula: &str, names: &[&str]) -> (String, String) {
    let m: String = names
        .iter()
        .map(|n| format!(r#"<Mnemo name="{n}"/>"#))
        .collect();
    (
        format!("{tag}\\{id}"),
        format!(
            r#"<{tag} id="{id}"><Computation><Value>{formula}</Value><MnemoList>{m}</MnemoList></Computation></{tag}>"#
        ),
    )
}

fn commands(id: &str, services: &[u32]) -> (String, String) {
    let s: String = services
        .iter()
        .map(|n| format!(r#"<ServiceID name="{n}"/>"#))
        .collect();
    (
        format!("Command\\{id}"),
        format!(r#"<Command id="{id}"><ServiceIDs>{s}</ServiceIDs></Command>"#),
    )
}

fn services() -> Vec<(String, String)> {
    let param = |k: &str, at: u32, size: &str| {
        format!(r#"<Params><Param rank="1" type="{k}" pos="{at}" {size}/></Params>"#)
    };
    let dtc = r#"<MnemoLocations><MnemoLocation name="_CODE" startByte="4" startBit="0"/><MnemoLocation name="_TYPE" startByte="6" startBit="0"/><MnemoLocation name="_ST" startByte="7" startBit="0"/></MnemoLocations>"#;
    let fault = r#"<DTCFault id="D001" codeDTC="38293"><Computation><Value>((_TYPE==0x93)||(_TYPE==0x11))?1:0</Value><MnemoList><Mnemo name="_TYPE"/></MnemoList></Computation><Interpretations>
<Interpretation name="InfoPeriod"><Value>(_ST#0==1)?1:((_ST#3==1)?2:0)</Value><MnemoList><Mnemo name="_ST"/></MnemoList></Interpretation>
<Interpretation name="InfoComp"><Value>(_TYPE==0x93)?1:2</Value><MnemoList><Mnemo name="_TYPE"/></MnemoList></Interpretation></Interpretations></DTCFault>"#;
    let pump = r#"<Service serviceID="21" delay="100"><Start><Request val="300A" nextDelay="250"/><Response><Multiple><RepeatInProgress val="700A01" status="1"/><Resp val="700A02" status="2"/></Multiple></Response></Start><Repeat><Request val="300A01" nextDelay="200"/><Response><Multiple><RepeatInProgress val="700A01" status="1"/><Resp val="700A02" status="2"/></Multiple></Response></Repeat></Service>"#;
    vec![
        service(1, "2201AA", "", "6201AA", &place("_BAT", 4, 0)),
        service(2, "2201BB", "", "6201BB", &(place("_MODE", 5, 3) + &place("_RAW", 4, 0))),
        service(3, "22F190", "", "62F190", &place("_VIN", 4, 0)),
        service(4, "19023B", "", "59", dtc),
        service(5, "190680", &param("DTC", 3, ""), "59", &place("_KM", 8, 0)),
        // data that would write while a value is shown
        service(6, "2E01AA00", "", "6E", &place("_BAD", 4, 0)),
        service(20, "14FFFFFF", "", "54", ""),
        ("Service\\21".into(), pump.into()),
        service(22, "320A00", "", "720A", ""),
        service(23, "2E01BB", &param("n", 4, ""), "6E01BB", ""),
        service(24, "2EF190", &param("n", 4, ""), "6EF190", ""),
        service(25, "3B02", &param("a", 3, r#"size="2""#), "7B02", ""),
        service(26, "2711", &param("n", 3, ""), "67", ""),
        mnemonic("_BAT", "UNUM8", 8, 1),
        mnemonic("_MODE", "UNUM8", 1, 2),
        mnemonic("_VIN", "BYTEFIELD", 136, 3),
        mnemonic("_RAW", "BYTEFIELD", 16, 2),
        mnemonic("_CODE", "UNUM16", 16, 4),
        mnemonic("_TYPE", "UNUM8", 8, 4),
        mnemonic("_ST", "UNUM8", 8, 4),
        mnemonic("_KM", "UNUM16", 16, 5),
        mnemonic("_BAD", "UNUM8", 8, 6),
        calc("Parameter", "P001", "_BAT/10", &["_BAT"]),
        calc("Parameter", "P002", "_KM", &["_KM"]),
        calc("State", "E001", "_MODE", &["_MODE"]),
        calc("Identification", "I001", "$HexaToAscii$(_VIN)", &["_VIN"]),
        calc("Identification", "I002", "_RAW", &["_RAW"]),
        ("D001".into(), fault.into()),
        (
            "ExtractDBDTCCode".into(),
            r#"<ExtractDBDTCCode><Value>_CODE</Value><MnemoList><Mnemo name="_CODE"/></MnemoList></ExtractDBDTCCode>"#.into(),
        ),
        (
            "DataIds".into(),
            format!(
                r#"<DataIds><DataId id="01BB" dataBitLength="16">{}</DataId><DataId id="F190" dataBitLength="152">{}</DataId></DataIds>"#,
                place("_MODE", 2, 3),
                place("_VIN", 1, 0)
            ),
        ),
        commands("R001", &[20]),
        commands("A001", &[21, 22]),
        commands("C001", &[23]),
        commands("V001", &[24]),
        commands("V002", &[25]),
        commands("V003", &[26]),
        service(27, "3B81", &param("n", 3, ""), "7B81", ""),
        commands("V020", &[24]),
        commands("V021", &[27]),
    ]
}

fn folder(name: &str) -> Folder {
    let root = std::env::temp_dir().join(format!("ddt-clip-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let put = |f: &str, b: &[u8]| {
        let p: PathBuf = root.join("Clip").join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b).unwrap();
    };
    let pack = |l: &[(String, String)]| {
        let l: Vec<(&str, &str)> = l.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        write(&l)
    };
    put("EcuRenault/Uces.Xml", UNITS.as_bytes());
    put(
        "EcuRenault/StaticData.Xml",
        br#"<S><EcuFamily idFamily="4" codetext="2" defaultText="BODY"/></S>"#,
    );
    let mut wide = vec![0xFF, 0xFE];
    wide.extend(VEHICLE.encode_utf16().flat_map(u16::to_le_bytes));
    put("Vehicles/TCOM_001.xml", &wide);
    put("Vehicles/TCOM_002.jpg", &[1, 2, 3]);
    put("EcuRenault/Sessions/fg500.xml", MODEL.as_bytes());
    put("EcuRenault/Sessions/SG500.xml", &pack(&services()));
    let old = r#"<DTCFault id="D001" codeDTC="38293"/>"#;
    let mut old_services = vec![
        service(4, "17FF00", "", "57", &place("_CODE", 3, 0)),
        mnemonic("_CODE", "UNUM16", 16, 4),
        ("D001".to_string(), old.to_string()),
        (
            "ExtractCode".into(),
            r#"<ExtractCode><MnemoList><Mnemo name="_CODE"/></MnemoList></ExtractCode>"#.into(),
        ),
    ];
    put("EcuRenault/Sessions/fg502.xml", MODEL.as_bytes());
    put("EcuRenault/Sessions/sg502.xml", &pack(&old_services));
    old_services = vec![
        service(1, "2110", "", "61", &place("_ST", 3, 0)),
        mnemonic("_ST", "UNUM8", 8, 1),
        (
            "D001".into(),
            r#"<BitBitFault id="D001"><Computation><Value>_ST#0</Value><MnemoList><Mnemo name="_ST"/></MnemoList></Computation><Interpretation name="InfoPeriod"><Value>_ST#0</Value><MnemoList><Mnemo name="_ST"/></MnemoList></Interpretation></BitBitFault>"#.into(),
        ),
    ];
    put("EcuRenault/Sessions/fg503.xml", MODEL.as_bytes());
    put("EcuRenault/Sessions/sg503.xml", &pack(&old_services));
    let scen = |v: &[(&str, &str)]| {
        let l = v
            .iter()
            .map(|(a, b)| format!(r#"<ScmParam name="{a}" value="{b}"/>"#));
        let l: String = l.collect();
        format!(
            r#"<?xml version="1.0" encoding="ISO-8859-1"?><ScmRoot><ScmSet name="Data">{l}</ScmSet></ScmRoot>"#
        )
    };
    put(
        "EcuRenault/Scenarios/SCEN_ECRI_CODEVINUDS_A.xml",
        scen(&[("identVIN", "ID001"), ("ConfigurationName", "VP020")]).as_bytes(),
    );
    put(
        "EcuRenault/Scenarios/Ecudata/Configuration du code VIN_Ecu_500.xml",
        scen(&[("pdd_VP-4-41", "VP021"), ("pdd_ID-4-8", "ID001")]).as_bytes(),
    );
    let form = |msk: &str| {
        format!(
            r#"<ScmRoot><ScmParam name="Title" value="1"/><ScmSet name="Screens"><ScmSet name="Screenx.1">
<ScmSet name="ComboBox1"><ScmParam name="defaultStateRef" value="ET001"/><ScmParam name="labelCodeText" value="2"/><ScmParam name="msk" value="{msk}"/>
<ScmSet name="items"><ScmParam name="10" value="00000000"/><ScmParam name="11" value="00010000"/></ScmSet></ScmSet>
<ScmSet name="ComboBox2"><ScmParam name="labelCodeText" value="1"/><ScmParam name="msk" value="1,00000011"/>
<ScmSet name="items"><ScmParam name="10" value="00000001"/><ScmParam name="11" value="00000010"/></ScmSet></ScmSet>
</ScmSet></ScmSet><ScmSet name="Commands"><ScmParam name="CF001" value="ID002,ComboBox1.1,ComboBox1.2"/></ScmSet></ScmRoot>"#
        )
    };
    let dir = "EcuRenault/Scenarios";
    put(
        &format!("{dir}/SCEN_ECRI_GENERIQUE2_500.xml"),
        form("2,00010000").as_bytes(),
    );
    put(
        &format!("{dir}/SCEN_ECRI_GENERIQUE2_501.xml"),
        form("2,00100000").as_bytes(),
    );
    let blocks = [
        (
            "Script",
            r#"<Script><Object name="Pump test" type="Scenario" method="Open"><SetProperty name="title"><Object type="String" ref="text_1" getProperty="value"/></SetProperty><Objects>
<Object name="G_n" type="Int" value="0"/><Object name="G_DELAY" type="Delay"/>
<Object name="G_S1" type="Screen" method="Open"><SetProperty name="file" value="Screen_1.ui"/><Events>
<Event objectName="G_S1" eventName="OnOpen"><Procedure id="Procedure1"/></Event>
<Event objectRef="d_PR" eventName="OnValue"><Procedure id="Procedure2"/></Event>
<Event objectName="G_S1" eventName="OnLocalBar"><Argument name="id"><Object type="Int" value="2"/></Argument><Procedure id="Procedure3"/></Event>
<Event objectRef="d_AC" eventName="OnValue"><Argument name="value"><Object type="Int" value="13082"/></Argument><Procedure id="Procedure4"/></Event>
<Event objectRef="Q AC" eventName="OnNack"><Procedure id="Procedure5"/></Event>
</Events></Object></Objects></Object></Script>"#,
        ),
        (
            "Procedure1",
            r#"<Procedure><Object type="Label" ref="M_Label1"><SetProperty name="value"><Object type="String" ref="text_2" getProperty="value"/></SetProperty></Object>
<Object name="G_S1" method="AddStdButton"><Argument name="id"><Object type="Int" value="2"/></Argument></Object>
<Object type="Query" ref="Q PR" method="Send"/></Procedure>"#,
        ),
        (
            "Procedure2",
            r#"<Procedure><If><Object type="Float" method="Lower"><Object type="Data" ref="d_PR" getProperty="value"/><Argument name="value"><Object type="Float" ref="C_f_min"/></Argument></Object><Then id="Then1"/><Else id="Else1"/></If></Procedure>"#,
        ),
        (
            "Then1",
            r#"<Then><Label name="label_low"/><Object type="Label" ref="M_Label2"><SetProperty name="value"><Object type="String" value="low"/></SetProperty></Object></Then>"#,
        ),
        (
            "Else1",
            r#"<Else><Object name="G_n"><Object type="Int" method="Add"><Object name="G_n"/><Argument name="value"><Object type="Int" value="5"/></Argument></Object></Object>
<Object type="Label" ref="M_Label2"><SetProperty name="value"><Object type="String" method="Concat"><Object type="String" value="n="/><Argument name="value"><Object name="G_n"/></Argument></Object></SetProperty></Object></Else>"#,
        ),
        (
            "Procedure3",
            r#"<Procedure><Object type="Query" ref="Q AC" method="Send"/></Procedure>"#,
        ),
        (
            "Procedure4",
            r#"<Procedure><Object name="Pump test" method="Exit"/></Procedure>"#,
        ),
        (
            "Procedure5",
            r#"<Procedure><GotoLabel name="label_low"/></Procedure>"#,
        ),
        ("label_low", "Then1"),
    ];
    put(&format!("{dir}/Pump test_Script.bqm"), &write(&blocks));
    let mut odd = blocks.to_vec();
    odd[3].1 = r#"<Then><Object type="Table" name="T" method="Write"/></Then>"#;
    put(&format!("{dir}/Odd_Script.bqm"), &write(&odd));
    for n in ["Pump test", "Odd"] {
        put(&format!("{dir}/Scendata/{n}_Queries.xml"), br#"<Session><Queries>
<Query requestType="read" refresh="once" name="Q PR"><EcuDataSet><Parameter name="d_PR"/></EcuDataSet></Query>
<Query requestType="command" refresh="once" name="Q AC"><EcuDataSet><Command name="d_AC"/></EcuDataSet></Query></Queries></Session>"#);
        put(&format!("{dir}/Scendata/{n}_Text.xml"), br#"<ScmRoot><ScmSet name="Text"><ScmSet name="X"><ScmParam name="text_1" value="1"/><ScmParam name="text_2" value="2"/></ScmSet></ScmSet></ScmRoot>"#);
        put(&format!("{dir}/Ecudata/{n}_ECU_500.xml"), br#"<ScmRoot><ScmSet name="Data"><ScmSet name="500"><ScmParam name="d_PR" value="PR001"/><ScmParam name="d_AC" value="AC001"/></ScmSet></ScmSet></ScmRoot>"#);
        put(&format!("{dir}/Ecudata/{n}_Const_500.xml"), br#"<ScmRoot><ScmSet name="Const"><ScmSet name="500"><ScmParam name="C_f_min" value="11.5"/></ScmSet></ScmSet></ScmRoot>"#);
        put(&format!("{dir}/Screens/{n}_PC_Screen_1.ui"), br#"<!DOCTYPE UI><UI version="3.1"><widget class="QWidget"><property name="name"><cstring>Form</cstring></property>
<widget class="SE_Label"><property name="name"><cstring>M_Label1</cstring></property><property name="text"><string>-</string></property></widget>
<widget class="SE_Label"><property name="name"><cstring>M_Label2</cstring></property></widget></widget></UI>"#);
    }
    let texts = |a: &str, b: &str| {
        write(&[
            ("1", a),
            ("2", b),
            ("10", &format!("{a}-0")),
            ("11", &format!("{a}-1")),
        ])
    };
    put("Location/DiagOnCAN_GB.bqm", &texts("Car", "Body"));
    put("Location/DiagOnCAN_HG.bqm", &texts("Autó", "Karosszéria"));
    Folder(root)
}

fn open(root: &Path, lang: &str) -> ClipDb {
    ClipDb::open(&ClipDb::find(root).unwrap(), lang).unwrap()
}

fn item(kind: Kind, name: &str) -> Item {
    Item {
        kind,
        name: name.into(),
    }
}

fn body(name: &str) -> (Folder, Ecu) {
    let f = folder(name);
    let db = open(&f.0, "HG");
    let e = db.load(db.unit("500").unwrap()).unwrap();
    assert_eq!(e.problems, Vec::<String>::new());
    (f, e)
}

#[test]
fn vehicles_and_languages() {
    let f = folder("vehicles");
    assert!(ClipDb::find(&f.0.join("nothing")).is_none());
    let mut db = open(&f.0, "hg");
    assert_eq!(db.languages, ["GB", "HG"]);
    assert_eq!(
        (db.vehicles.len(), db.vehicles[0].name.as_str()),
        (1, "Autó")
    );
    assert_eq!(db.vehicles[0].code, "X00");
    assert_eq!(db.family_name(4), "Karosszéria");
    let v = db.vehicle(&db.vehicles[0].clone()).unwrap();
    // the diagnostic network, not the other one; 501 has no files
    assert_eq!(v.ids["26"].tx, "0745");
    let ids: Vec<&str> = v.units.iter().map(|u| u.unit.id.as_str()).collect();
    assert_eq!(ids, ["500", "502"]);
    assert_eq!(v.units[0].unit.doc, "BODY TEST");
    // a language without a file: English
    db.set_language("DE").unwrap();
    assert_eq!(db.language(), "GB");
}

#[test]
fn identification_needs_every_byte() {
    let f = folder("ident");
    let db = open(&f.0, "");
    let u = db.unit("500").unwrap();
    let reply = |s: &str| {
        let r = hex(s);
        u.identified(&move |q| (q == [0x21, 0x80]).then(|| r.clone()))
    };
    assert!(reply("6180 AAAAAAAAAA 04 00"));
    assert!(!reply("6180 AAAAAAAAAA 05 00"));
    assert!(!reply("6180 AAAA"));
    assert!(!reply("7F2112"));
    // no identification in the data: never a match
    assert!(!db.unit("501").unwrap().identified(&|_| Some(vec![0x61])));
}

#[test]
fn values() {
    let (_f, e) = body("values");
    assert_eq!(e.label, "Karosszéria");
    assert_eq!(e.screen("SP").unwrap().groups[0].title, "LIGHTS › FRONT");
    let (bat, mode) = (item(Kind::Parameter, "P001"), item(Kind::State, "E001"));
    let vin = item(Kind::Ident, "I001");
    let all = [bat.clone(), mode.clone(), vin.clone(), bat.clone()];
    assert_eq!(
        e.requests(&all, None),
        [hex("2201AA"), hex("2201BB"), hex("22F190")]
    );
    let mut r = HashMap::from([
        (hex("2201AA"), hex("6201AA 7B")),
        (hex("2201BB"), hex("6201BB 00 10")),
    ]);
    let b = e.reading(&bat, &r, None);
    assert_eq!((b.text.as_deref(), b.off_limits), (Some("12.3 V"), false));
    assert_eq!(e.reading(&mode, &r, None).text.as_deref(), Some("Autó-1"));
    // not read, refused, cut off, or another reply: no value at all
    assert_eq!(e.reading(&vin, &r, None).text, None);
    for bad in ["7F2231", "6201AA", "6201BB 7B", ""] {
        r.insert(hex("2201AA"), hex(bad));
        assert_eq!(e.reading(&bat, &r, None).text, None, "{bad}");
    }
    r.insert(hex("2201AA"), hex("6201AA FF"));
    assert!(e.reading(&bat, &r, None).off_limits);
}

#[test]
fn faults() {
    let (_f, e) = body("faults");
    assert_eq!(e.fault_requests(), [hex("19023B")]);
    let ask = |s: &str| e.found_faults(&HashMap::from([(hex("19023B"), hex(s))]));
    let l = ask("59023B 9595 11 08  9595 93 09  9595 93 40  1234 00 01").unwrap();
    let see: Vec<_> = l
        .iter()
        .map(|f| (f.number(), f.presence, f.character.as_str()))
        .collect();
    assert_eq!(
        see,
        [
            ("9595-93".to_string(), Presence::Present, "1.DEF"),
            ("9595-11".to_string(), Presence::Stored, "2.DEF"),
            ("1234-00".to_string(), Presence::Unknown, ""),
            ("9595-93".to_string(), Presence::Ignored, "1.DEF"),
        ]
    );
    assert_eq!(e.fault_help(&l[0]), ["1.DEF: open"]);
    // more about one fault is asked with its number
    let km = item(Kind::Parameter, "P002");
    assert_eq!(
        e.requests(std::slice::from_ref(&km), None),
        Vec::<Vec<u8>>::new()
    );
    let q = e.requests(std::slice::from_ref(&km), Some(&l[0].dtc));
    assert_eq!(q, [hex("1906 959593 80")]);
    let r = HashMap::from([(q[0].clone(), hex("5906 959593 09 80 0102"))]);
    // byte 8 of this reply
    assert_eq!(
        e.reading(&km, &r, Some(&l[0].dtc)).text.as_deref(),
        Some("258 km")
    );
    // no faults is not the same as no answer
    assert_eq!(ask("59023B").unwrap(), []);
    assert!(ask("7F1978").is_err());
    assert!(ask("").is_err());
    assert!(e.found_faults(&HashMap::new()).is_err());
}

#[test]
fn faults_of_older_units() {
    let f = folder("old");
    let db = open(&f.0, "");
    let e = db.load(db.unit("502").unwrap()).unwrap();
    let r = HashMap::from([(hex("17FF00"), hex("57 01 9595 80 0000 00"))]);
    let l = e.found_faults(&r).unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!((l[0].number().as_str(), l[0].status), ("9595", Some(0x80)));

    let e = db.load(db.unit("503").unwrap()).unwrap();
    assert_eq!(e.fault_requests(), [hex("2110")]);
    let at = |s: &str| e.found_faults(&HashMap::from([(hex("2110"), hex(s))]));
    assert_eq!(at("6110 01").unwrap()[0].presence, Presence::Present);
    assert_eq!(at("6110 00").unwrap(), []);
    assert!(at("7F2112").is_err());
}

#[test]
fn commands_are_planned_exactly() {
    let (_f, e) = body("plans");
    let c = |n: &str| &e.commands[n];
    let none = HashMap::new();
    let sent = |s: Vec<Step>| -> Vec<Vec<u8>> { s.into_iter().map(|s| s.request).collect() };
    assert_eq!(e.erasers, ["R001"]);
    assert_eq!(
        sent(e.plan(c("R001"), None, &none).unwrap()),
        [hex("14FFFFFF")]
    );
    assert_eq!(c("A001").before, "Engine off");
    assert_eq!(e.plan(c("S001"), None, &none), Err(PlanError::Scenario));
    // unlocking is never sent
    assert_eq!(
        e.plan(c("V003"), Some(&[1]), &none),
        Err(PlanError::Unsupported)
    );

    // one bit of a value: the rest is kept, and nothing goes without it
    let mode = c("C001");
    assert!(matches!(&mode.input, Input::Choice(l) if l[1] == ("01".into(), "Autó-1".into())));
    assert_eq!(e.plan(mode, None, &none), Err(PlanError::NoValue));
    assert_eq!(e.plan(mode, Some(&[1]), &none), Err(PlanError::NoCurrent));
    assert_eq!(e.plan_reads(mode), [hex("2201BB")]);
    let now = HashMap::from([(hex("2201BB"), hex("6201BB AB CF"))]);
    assert_eq!(
        sent(e.plan(mode, Some(&[1]), &now).unwrap()),
        [hex("2E01BB AB DF")]
    );
    assert_eq!(e.plan(mode, Some(&[2]), &now), Err(PlanError::TooBig));
    let refused = HashMap::from([(hex("2201BB"), hex("7F2231"))]);
    assert_eq!(
        e.plan(mode, Some(&[1]), &refused),
        Err(PlanError::NoCurrent)
    );

    // the VIN goes with its check sum when there is room for it
    let vin = c("V001");
    assert_eq!(vin.input, Input::Free);
    assert_eq!(e.input_format(vin), Format::Vin);
    let v = e.encode(vin, Format::Vin, "vf1bg0f0638123456").unwrap();
    assert_eq!(v[17..], hex("F8E1"));
    assert!(e.encode(vin, Format::Vin, "VF1BG0F063812345O").is_err());
    assert!(e.encode(vin, Format::Hex, "0102").is_err());

    let i = c("V002");
    assert_eq!(e.input_format(i), Format::Number);
    assert_eq!(e.encode(i, Format::Number, "36"), Ok(vec![0, 36]));
    assert_eq!(e.encode(i, Format::Number, "70000"), Err(PlanError::TooBig));
    assert_eq!(
        sent(e.plan(i, Some(&[0, 36]), &none).unwrap()),
        [hex("3B020024")]
    );
    assert_eq!(
        e.plan(i, Some(&[36]), &none),
        Err(PlanError::Length { got: 1, want: 2 })
    );
}

#[test]
fn running_and_stopping() {
    let (_f, e) = body("run");
    let steps = e.plan(&e.commands["A001"], None, &HashMap::new()).unwrap();
    // `answers`: replies in order; `stop_at`: the wait at which the user stops
    let go = |answers: &[&str], stop_at: usize| {
        let mut log = Vec::new();
        let mut waits = 0;
        let mut left = answers.iter();
        let out = run(
            &steps,
            &mut |r| {
                log.push(ddt_clip::hex_text(r));
                left.next().map(|a| hex(a)).ok_or("no answer".into())
            },
            &mut |_| {
                waits += 1;
                waits != stop_at
            },
        );
        (out, log.join(" "))
    };
    assert_eq!(
        go(&["700A01", "700A01", "700A02", "720A"], 0),
        (Outcome::Done("".into()), "300A 300A01 300A01 320A00".into())
    );
    // stopped: the pump is still switched off
    assert_eq!(
        go(&["700A01", "700A01", "720A"], 2),
        (Outcome::Stopped, "300A 300A01 320A00".into())
    );
    // refused at once: nothing was started, nothing more is sent
    assert_eq!(
        go(&["7F3022"], 0),
        (Outcome::Refused(hex("7F3022")), "300A".into())
    );
    assert_eq!(
        go(&["700A01", "700B09", "720A"], 0),
        (
            Outcome::Unexpected(hex("700B09")),
            "300A 300A01 320A00".into()
        )
    );
    let mut endless = |r: &[u8]| Ok(hex(if r[0] == 0x32 { "720A" } else { "700A01" }));
    assert_eq!(run(&steps, &mut endless, &mut |_| true), Outcome::TooLong);
}

#[test]
fn vin_procedures_become_commands() {
    let (_f, e) = body("vin");
    let vin = "VF1BG0F0638123456";
    let sent = |name: &str| {
        let c = &e.commands[name];
        assert_eq!(e.input_format(c), Format::Vin);
        let v = e.encode(c, Format::Vin, vin).unwrap();
        let steps = e.plan(c, Some(&v), &HashMap::new()).unwrap();
        assert_eq!(steps.len(), 1);
        steps[0].request.clone()
    };
    let with_sum = |head: &str| [hex(head), vin.as_bytes().to_vec(), hex("F8E1")].concat();
    // the length in the data (19 bytes) and the kind of the procedure
    assert_eq!(sent("V010"), with_sum("2EF190"));
    assert_eq!(sent("V011"), with_sum("3B81"));
    // a file that is missing: never sent
    let lost = &e.commands["V012"];
    assert_eq!(lost.vin, None);
    assert_eq!(
        e.plan(lost, Some(&[1]), &HashMap::new()),
        Err(PlanError::Scenario)
    );

    // the present VIN and its check sum
    let c = &e.commands["V010"];
    assert_eq!(e.plan_reads(c), [hex("22F190")]);
    let now = |sum: &str| {
        let r = [hex("62F190"), vin.as_bytes().to_vec(), hex(sum)].concat();
        let n = e.vin_now(c, &HashMap::from([(hex("22F190"), r)])).unwrap();
        assert_eq!(n.text, vin);
        n.crc_ok
    };
    assert_eq!(now("F8E1"), Some(true));
    assert_eq!(now("E1F8"), Some(false));
    assert_eq!(now("0000"), None);
    assert_eq!(e.vin_now(c, &HashMap::new()), None);
}

#[test]
fn breaking_off_ends_what_was_started() {
    let steps = |l: &[&str]| -> Vec<Step> {
        l.iter()
            .map(|r| Step {
                request: hex(r),
                wait: 100,
                answers: Vec::new(),
                again: None,
            })
            .collect()
    };
    // stop in the wait after step `at`; `dead`: this request is refused
    let go = |l: &[&str], at: usize, dead: &str| {
        let mut log: Vec<String> = Vec::new();
        let mut n = 0;
        let out = run(
            &steps(l),
            &mut |r| {
                log.push(ddt_clip::hex_text(r));
                if ddt_clip::hex_text(r) == dead {
                    return Ok(vec![0x7F, r[0], 0x22]);
                }
                Ok(vec![r[0] + 0x40])
            },
            &mut |_| {
                n += 1;
                n != at
            },
        );
        (out, log.join(" "))
    };
    let ok =
        |l: &[&str], at, sent: &str| assert_eq!(go(l, at, ""), (Outcome::Stopped, sent.into()));
    // every way the data has of switching off
    ok(&["30052001", "300511"], 1, "30052001 300511");
    ok(&["300500", "300501"], 1, "300500 300501");
    ok(&["300500FF", "30050000"], 1, "300500FF 30050000");
    ok(&["310A00", "320A00"], 1, "310A00 320A00");
    ok(&["31010203", "31020203"], 1, "31010203 31020203");
    ok(&["2F61FE0380", "2F61FE0300"], 1, "2F61FE0380 2F61FE0300");
    // only the last word on each output, not the steps between
    ok(
        &["2F61FE0380", "2F61FE0300", "2F61FE0380", "2F61FE00"],
        1,
        "2F61FE0380 2F61FE00",
    );
    // outputs that were never driven, resets and sessions are left alone
    ok(
        &["300520", "300511", "300620", "300611", "1101", "10C0"],
        1,
        "300520 300511",
    );
    // nothing is done once more
    ok(&["300A00", "300A00", "300A00"], 1, "300A00");
    ok(&["300520", "300511"], 2, "300520 300511");
    // refused: earlier outputs are ended, the refused one was not started
    assert_eq!(
        go(&["300520", "300620", "300511", "300611"], 0, "300620"),
        (
            Outcome::Refused(hex("7F3022")),
            "300520 300620 300511".into()
        )
    );
    // the module does not accept the end: tried twice, then reported
    assert_eq!(
        go(&["300520", "300511"], 1, "300511"),
        (
            Outcome::LeftOn(hex("300511")),
            "300520 300511 300511".into()
        )
    );
}

#[test]
fn forms_change_only_their_bits() {
    let (_f, e) = body("form");
    let c = &e.commands["S002"];
    let form = c.form.as_ref().unwrap();
    assert_eq!(form.fields[0].label, "Karosszéria");
    assert_eq!(e.plan_reads(c), [hex("2201BB")]);
    let now = HashMap::from([(hex("2201BB"), hex("6201BBA1EF"))]);
    assert_eq!(e.form_now(form, &now), [Some(0), Some(0)]);
    let sent = |picks: &[Option<usize>]| {
        e.plan_form(c, picks, &now)
            .map(|s| s.into_iter().map(|s| s.request).collect::<Vec<_>>())
    };
    assert_eq!(sent(&[Some(1), None]), Ok(vec![hex("2E01BBA1FF")]));
    assert_eq!(sent(&[Some(1), Some(1)]), Ok(vec![hex("2E01BBA2FF")]));
    // nothing changed, nothing to send
    assert_eq!(sent(&[Some(0), Some(0)]), Err(PlanError::NoValue));
    assert_eq!(sent(&[None, None]), Err(PlanError::NoValue));
    // never without the present value
    assert_eq!(
        e.plan_form(c, &[Some(1), None], &HashMap::new()),
        Err(PlanError::NoCurrent)
    );
    let short = HashMap::from([(hex("2201BB"), hex("6201BBA1"))]);
    assert_eq!(e.form_now(form, &short), [None, None]);
    // bits that are not those of the shown value: not offered
    let bad = &e.commands["S003"];
    assert!(bad.form.is_none() && !bad.scenario.is_empty());
    assert!(bad.why_not.contains("somewhere else"), "{}", bad.why_not);
}

/// Plays the user and the control unit.
struct Player {
    battery: u8,
    answer: Sent,
    actions: Vec<Action>,
    sent: Vec<Vec<u8>>,
    views: Vec<View>,
}

impl Host for Player {
    fn read(&mut self, q: &[u8]) -> Option<Vec<u8>> {
        (q == hex("2201AA")).then(|| vec![0x62, 1, 0xAA, self.battery])
    }
    fn send(&mut self, _: &Command, steps: &[Step]) -> Sent {
        self.sent.extend(steps.iter().map(|s| s.request.clone()));
        self.answer.clone()
    }
    fn show(&mut self, v: &View) {
        self.views.push(v.clone());
    }
    fn ask(&mut self, _: &str, _: &str, b: &[i64]) -> Option<i64> {
        b.first().copied()
    }
    fn action(&mut self, wait: Option<std::time::Duration>) -> Option<Action> {
        match wait {
            Some(_) => None,
            None => Some(self.actions.pop().unwrap_or(Action::Exit)),
        }
    }
    fn wait(&mut self, _: u64) -> bool {
        true
    }
}

#[test]
fn scripts_run() {
    let (_f, e) = body("script");
    assert_eq!(e.commands["S004"].why_not, "");
    let script = e.commands["S004"].script.clone().unwrap();
    assert!(script.sends());
    let play = |battery, answer, actions| {
        let mut p = Player {
            battery,
            answer,
            actions,
            sent: vec![],
            views: vec![],
        };
        let end = script::run(&script, &e, &mut p);
        let texts: Vec<String> = p
            .views
            .last()
            .unwrap()
            .rows
            .iter()
            .map(|r| r.text.clone())
            .collect();
        (end, p.sent, texts, p.views)
    };
    let confirm = || vec![Action::Button(2)];
    let (end, sent, texts, views) = play(125, Sent::Done, confirm());
    assert_eq!(end, End::Finished);
    assert_eq!(sent, [hex("300A"), hex("320A00")]);
    assert_eq!(texts, ["Karosszéria", "n=5"]);
    assert_eq!(views[0].title, "Autó");
    assert_eq!(views[0].buttons[0].id, 2);
    // a value under the limit, and closing without sending anything
    let (end, sent, texts, _) = play(100, Sent::Done, vec![]);
    assert_eq!((end, sent.len()), (End::Closed, 0));
    assert_eq!(texts[1], "low");
    // refused: the script goes to its label and stays open
    let (end, _, texts, _) = play(125, Sent::Refused(Some(0x22)), confirm());
    assert_eq!((end, texts[1].as_str()), (End::Closed, "low"));
    // the user said no
    assert_eq!(play(125, Sent::Stop, confirm()).0, End::Closed);
    // a button that is not there does nothing
    assert!(play(125, Sent::Done, vec![Action::Button(9)]).1.is_empty());
    // something unknown in it: not offered
    let odd = &e.commands["S005"];
    assert!(odd.script.is_none());
    assert!(odd.why_not.contains("Table"), "{}", odd.why_not);
}
