//! The CLIP folder: vehicles, control units and languages.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use roxmltree::{Document, Node};

use crate::ecu::Ecu;
use crate::{container, decode_text, hex_bytes, ClipError};

/// How a control unit reports its faults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FaultKind {
    /// `57 n`, then code (2 bytes) and status for each fault
    StdA,
    /// `59 02 mask`, then code (2), failure type and status for each fault
    StdB,
    /// like `StdB`
    Uds,
    /// every fault is computed from values that are read normally
    FailFlag,
    #[default]
    None,
}

impl FaultKind {
    fn parse(s: &str) -> Self {
        match s {
            "STD_A" => Self::StdA,
            "STD_B" => Self::StdB,
            "UDS" => Self::Uds,
            "FAILFLAG" => Self::FailFlag,
            _ => Self::None,
        }
    }
}

/// One identification frame: this request must give these bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub request: Vec<u8>,
    /// (index in the whole reply, mask, value)
    pub bytes: Vec<(usize, u8, u8)>,
}

impl Ident {
    pub fn matches(&self, reply: &[u8]) -> bool {
        !self.bytes.is_empty()
            && reply.first() == self.request.first().map(|s| s.wrapping_add(0x40)).as_ref()
            && self
                .bytes
                .iter()
                .all(|(i, mask, v)| reply.get(*i).is_some_and(|b| b & mask == v & mask))
    }
}

/// A control unit of `Uces.Xml`.
#[derive(Debug, Clone, Default)]
pub struct Unit {
    /// number of the control unit, such as "10666"
    pub id: String,
    /// technical name
    pub doc: String,
    pub faults: FaultKind,
    /// diagnostic address, two hex digits
    pub address: String,
    model: String,
    services: String,
    pub start: Vec<u8>,
    pub stop: Vec<u8>,
    pub keep_alive: Vec<u8>,
    pub idents: Vec<Ident>,
    /// it has a protocol of the old one-wire line, so CAN cannot reach it
    pub one_wire: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanIds {
    /// hex, as in the file: "0745" or "18DA15F1"
    pub tx: String,
    pub rx: String,
}

/// A control unit a vehicle can have.
#[derive(Debug, Clone)]
pub struct Fitted {
    pub unit: Arc<Unit>,
    pub family: u32,
}

/// A vehicle of the folder, without its control units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleRef {
    pub name: String,
    /// project code, such as "XJA"
    pub code: String,
    file: PathBuf,
}

impl VehicleRef {
    /// Number of the vehicle in the folder: "159" of `TCOM_159.Xml`.
    pub fn number(&self) -> String {
        let stem = self.file.file_stem().unwrap_or_default().to_string_lossy();
        stem.rsplit('_').next().unwrap_or("").to_string()
    }
}

/// The CAN network of a vehicle on the diagnostic socket.
#[derive(Debug, Clone, Default)]
pub struct Vehicle {
    pub ids: BTreeMap<String, CanIds>,
    pub units: Vec<Fitted>,
    /// 250 kbit/s instead of 500
    pub slow: bool,
    /// control units on the one-wire line only: this application cannot reach them
    pub one_wire: usize,
}

pub struct ClipDb {
    root: PathBuf,
    /// lower-case name -> path, for every folder that is used
    files: HashMap<String, PathBuf>,
    units: HashMap<String, Arc<Unit>>,
    /// family number -> (text number, default text)
    families: BTreeMap<u32, (String, String)>,
    pub vehicles: Vec<VehicleRef>,
    /// language codes there are text files for
    pub languages: Vec<String>,
    language: String,
    texts: Arc<Texts>,
}

/// Texts of one language by number.
#[derive(Debug, Default)]
pub struct Texts(HashMap<String, String>);

impl Texts {
    pub fn new(m: HashMap<String, String>) -> Self {
        Self(m)
    }

    /// Text of a number, else the default text of the file.
    pub fn get(&self, code: &str, default: &str) -> String {
        match self.0.get(code.trim()) {
            Some(t) if !t.is_empty() => t.clone(),
            _ => default.trim().to_string(),
        }
    }

    /// Text of a node with `codetext` and `defaultText`.
    pub(crate) fn of(&self, n: Node) -> String {
        self.get(
            n.attribute("codetext").unwrap_or(""),
            n.attribute("defaultText").unwrap_or(""),
        )
    }
}

fn io(p: &Path, e: std::io::Error) -> ClipError {
    ClipError::Io(p.display().to_string(), e)
}

fn read_text(p: &Path) -> Result<String, ClipError> {
    Ok(decode_text(&std::fs::read(p).map_err(|e| io(p, e))?))
}

fn parse<'a>(p: &Path, text: &'a str) -> Result<Document<'a>, ClipError> {
    Document::parse(text).map_err(|e| ClipError::Format(p.display().to_string(), e.to_string()))
}

pub(crate) fn child<'a, 'i>(n: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(tag))
}

pub(crate) fn all<'a, 'i: 'a>(
    n: Node<'a, 'i>,
    tag: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    n.descendants().filter(move |c| c.has_tag_name(tag))
}

const FOLDERS: [&str; 8] = [
    "Location",
    "Vehicles",
    "EcuRenault",
    "EcuRenault/Sessions",
    "EcuRenault/Scenarios",
    "EcuRenault/Scenarios/Ecudata",
    "EcuRenault/Scenarios/Scendata",
    "EcuRenault/Scenarios/Screens",
];

impl ClipDb {
    /// The CLIP folder inside a data folder: `CLIP`, or the folder itself.
    pub fn find(data: &Path) -> Option<PathBuf> {
        let mut places = vec![data.to_path_buf()];
        if let Ok(rd) = std::fs::read_dir(data) {
            places.extend(rd.flatten().map(|e| e.path()).filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("clip"))
            }));
        }
        places
            .into_iter()
            .rev()
            .find(|p| p.join("EcuRenault").is_dir() && p.join("Vehicles").is_dir())
    }

    /// Read the index files. `language`: wanted text language, such as "HG".
    pub fn open(root: &Path, language: &str) -> Result<Self, ClipError> {
        let mut files = HashMap::new();
        for f in FOLDERS {
            let dir = root.join(f);
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                files.insert(format!("{}/{name}", f.to_lowercase()), e.path());
            }
        }
        let mut languages: Vec<String> = files
            .keys()
            .filter_map(|k| {
                let l = k
                    .strip_prefix("location/diagoncan_")?
                    .strip_suffix(".bqm")?;
                Some(l.to_uppercase())
            })
            .collect();
        languages.sort();
        let mut db = Self {
            root: root.to_path_buf(),
            files,
            units: HashMap::new(),
            families: BTreeMap::new(),
            vehicles: Vec::new(),
            languages,
            language: String::new(),
            texts: Arc::default(),
        };
        db.set_language(language)?;
        db.read_units()?;
        db.read_families()?;
        db.read_vehicles();
        Ok(db)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    pub fn texts(&self) -> &Texts {
        &self.texts
    }

    /// Use the texts of a language; without a file for it English, else the
    /// first there is, else the default texts of the files.
    pub fn set_language(&mut self, wanted: &str) -> Result<(), ClipError> {
        let pick = [wanted, "GB", "EN"]
            .iter()
            .find_map(|w| self.languages.iter().find(|l| l.eq_ignore_ascii_case(w)))
            .or(self.languages.first())
            .cloned();
        let Some(l) = pick else { return Ok(()) };
        if l == self.language {
            return Ok(());
        }
        let name = format!("location/diagoncan_{}.bqm", l.to_lowercase());
        self.texts = Arc::new(Texts(self.packed(&name)?));
        self.language = l;
        Ok(())
    }

    fn path(&self, name: &str) -> Result<&PathBuf, ClipError> {
        self.files
            .get(&name.to_lowercase())
            .ok_or_else(|| ClipError::Missing(name.to_string()))
    }

    fn packed(&self, name: &str) -> Result<HashMap<String, String>, ClipError> {
        let p = self.path(name)?;
        container::read(name, &std::fs::read(p).map_err(|e| io(p, e))?)
    }

    fn read_units(&mut self) -> Result<(), ClipError> {
        let p = self.path("EcuRenault/Uces.Xml")?.clone();
        let text = read_text(&p)?;
        let doc = parse(&p, &text)?;
        for e in all(doc.root_element(), "EcuData") {
            let u = unit(e);
            self.units.insert(u.id.clone(), Arc::new(u));
        }
        Ok(())
    }

    fn read_families(&mut self) -> Result<(), ClipError> {
        let Ok(p) = self.path("EcuRenault/StaticData.Xml").cloned() else {
            return Ok(()); // only names are lost
        };
        let text = read_text(&p)?;
        let doc = parse(&p, &text)?;
        for f in all(doc.root_element(), "EcuFamily") {
            if let Some(id) = f.attribute("idFamily").and_then(|i| i.parse().ok()) {
                let a = |n| f.attribute(n).unwrap_or("").to_string();
                self.families.insert(id, (a("codetext"), a("defaultText")));
            }
        }
        Ok(())
    }

    fn read_vehicles(&mut self) {
        let texts = self.texts.clone();
        let mut out: Vec<VehicleRef> = self
            .files
            .iter()
            .filter(|(k, _)| k.starts_with("vehicles/tcom_") && k.ends_with(".xml"))
            .filter_map(|(_, p)| {
                // the first tag has all that is needed: the rest is read later
                let text = read_text(p).ok()?;
                let at = text.find("<Vehicle")?;
                let tag = format!("{}/>", text[at..].split('>').next()?.trim_end_matches('/'));
                let doc = Document::parse(&tag).ok()?;
                let v = doc.root_element();
                Some(VehicleRef {
                    name: texts.of(v),
                    code: v.attribute("vehTypeCode").unwrap_or("").to_string(),
                    file: p.clone(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.code.cmp(&b.code)));
        self.vehicles = out;
    }

    /// Name of a family of control units ("ABS", "Injection").
    pub fn family_name(&self, id: u32) -> String {
        match self.families.get(&id) {
            Some((code, text)) => self.texts.get(code, text),
            None => id.to_string(),
        }
    }

    pub fn unit(&self, id: &str) -> Option<&Arc<Unit>> {
        self.units.get(id)
    }

    pub fn units(&self) -> impl Iterator<Item = &Arc<Unit>> {
        self.units.values()
    }

    pub fn unit_count(&self) -> usize {
        self.units.len()
    }

    /// Both files of the control unit are there.
    pub fn complete(&self, u: &Unit) -> bool {
        let has = |f: &str| {
            !f.is_empty()
                && self
                    .files
                    .contains_key(&format!("ecurenault/sessions/{}", f.to_lowercase()))
        };
        has(&u.model) && has(&u.services)
    }

    /// The control units and CAN identifiers of a vehicle.
    pub fn vehicle(&self, v: &VehicleRef) -> Result<Vehicle, ClipError> {
        let text = read_text(&v.file)?;
        let doc = parse(&v.file, &text)?;
        let mut out = Vehicle::default();
        let can: Vec<Node> = all(doc.root_element(), "CANNetwork").collect();
        // the diagnostic socket has the diagnostic network on 6 and 14; the
        // second one (13 and 12) belongs to other modules
        let main = can
            .iter()
            .find(|n| n.attribute("canH") == Some("6"))
            .or(can.first());
        if let Some(n) = main {
            out.slow = child(*n, "CANNetworkParams")
                .and_then(|p| p.attribute("brp"))
                .is_some_and(|b| b == "1");
            for id in all(*n, "CanId") {
                let a = |x| id.attribute(x).unwrap_or("").trim().to_uppercase();
                if hex_bytes(&a("idTx")).is_some() && hex_bytes(&a("idRx")).is_some() {
                    let ids = CanIds {
                        tx: a("idTx"),
                        rx: a("idRx"),
                    };
                    out.ids.insert(a("targetAddress"), ids);
                }
            }
            out.units = self.fitted(*n);
        }
        let mut wired: Vec<String> = all(doc.root_element(), "ISONetwork")
            .flat_map(|n| self.fitted(n))
            .map(|f| f.unit.id.clone())
            .filter(|id| !out.units.iter().any(|f| &f.unit.id == id))
            .collect();
        wired.sort();
        wired.dedup();
        out.one_wire = wired.len();
        Ok(out)
    }

    fn fitted(&self, network: Node) -> Vec<Fitted> {
        let mut out: Vec<Fitted> = Vec::new();
        for kind in all(network, "EcuKind") {
            let family = kind
                .attribute("idFamily")
                .and_then(|i| i.parse().ok())
                .unwrap_or(0);
            for r in all(kind, "EcuRef") {
                let Some(u) = r.attribute("name").and_then(|n| self.units.get(n)) else {
                    continue;
                };
                if self.complete(u) {
                    out.push(Fitted {
                        unit: u.clone(),
                        family,
                    });
                }
            }
        }
        out
    }

    /// Read everything about a control unit.
    pub fn load(&self, u: &Unit) -> Result<Ecu, ClipError> {
        let mut e = self.data(u)?;
        crate::vin::resolve(self, &mut e);
        crate::form::resolve(self, &self.texts, &mut e);
        crate::script::resolve(self, &self.texts, &mut e);
        Ok(e)
    }

    /// Faults and values of a control unit, without its guided procedures.
    pub fn data(&self, u: &Unit) -> Result<Ecu, ClipError> {
        let model = self.path(&format!("EcuRenault/Sessions/{}", u.model))?;
        let services = self.packed(&format!("EcuRenault/Sessions/{}", u.services))?;
        let text = read_text(model)?;
        let doc = parse(model, &text)?;
        Ok(Ecu::read(u, doc.root_element(), &services, &self.texts))
    }

    /// Fault numbers of a control unit with their names.
    pub fn fault_names(&self, u: &Unit) -> Result<Vec<(u16, String)>, ClipError> {
        let named = self
            .data(u)?
            .faults
            .into_values()
            .filter(|f| !f.label.is_empty());
        Ok(named.filter_map(|f| Some((f.dtc?, f.label))).collect())
    }

    /// Vehicle numbers by brand, from the lists of the folder
    /// (`TCOMList<brand>.Xml`).
    pub fn brands(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        for (k, p) in &self.files {
            let name = p.file_stem().unwrap_or_default().to_string_lossy();
            // the "EZ" list repeats vehicles of the others
            if !k.starts_with("vehicles/tcomlist") || name.len() <= 8 || k.ends_with("ez.xml") {
                continue;
            }
            let Ok(text) = read_text(p) else { continue };
            let Ok(doc) = parse(p, &text) else { continue };
            let numbers: Vec<String> = all(doc.root_element(), "VehicleModel")
                .filter_map(|n| {
                    let f = n.attribute("fileName")?.to_lowercase();
                    Some(f.strip_prefix("tcom_")?.strip_suffix(".xml")?.to_string())
                })
                .collect();
            out.insert(name[8..].to_string(), numbers);
        }
        out
    }

    /// A text file of the folder, for example a scenario; packed files are
    /// not read here.
    pub fn scenario_file(&self, name: &str) -> Result<Vec<u8>, ClipError> {
        let p = self.path(&format!("EcuRenault/Scenarios/{name}"))?;
        std::fs::read(p).map_err(|e| io(p, e))
    }
}

fn unit(e: Node) -> Unit {
    let text = |tag| {
        child(e, tag)
            .and_then(|n| n.text())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let find = |tag| all(e, tag).next();
    let request = |tag| {
        find(tag)
            .and_then(|n| n.attribute("request"))
            .and_then(hex_bytes)
            .unwrap_or_default()
    };
    let mut idents: Vec<Ident> = Vec::new();
    for ids in all(e, "Ids") {
        let Some(frame) = child(ids, "IdFrame") else {
            continue;
        };
        let Some(req) = frame.attribute("request").and_then(hex_bytes) else {
            continue;
        };
        if req.is_empty() {
            continue;
        }
        let bytes = ids
            .children()
            .filter(|c| c.has_tag_name("IdByte"))
            .filter_map(|b| {
                let hex = |n| u8::from_str_radix(b.attribute(n)?.trim(), 16).ok();
                let rank: usize = b.attribute("rank")?.trim().parse().ok()?;
                // ranks count from 1, after the repeated request
                Some((
                    req.len() + rank.checked_sub(1)?,
                    hex("mask")?,
                    hex("value")?,
                ))
            })
            .collect();
        idents.push(Ident {
            request: req,
            bytes,
        });
    }
    Unit {
        id: e.attribute("name").unwrap_or("").trim().to_string(),
        doc: e
            .attribute("doc")
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        faults: FaultKind::parse(e.attribute("stdType").unwrap_or("").trim()),
        address: find("Address")
            .and_then(|n| n.attribute("targetAddress"))
            .unwrap_or("")
            .trim()
            .to_uppercase(),
        model: text("ModelId"),
        services: text("OptimizerId"),
        start: request("StartDiagSession"),
        stop: request("StopDiagSession"),
        keep_alive: request("KeepAlive"),
        idents,
        one_wire: find("Protocol").is_some(),
    }
}

impl Unit {
    /// All identification frames fit the replies.
    pub fn identified(&self, replies: &dyn Fn(&[u8]) -> Option<Vec<u8>>) -> bool {
        !self.idents.is_empty()
            && self
                .idents
                .iter()
                .all(|i| replies(&i.request).is_some_and(|r| i.matches(&r)))
    }
}
