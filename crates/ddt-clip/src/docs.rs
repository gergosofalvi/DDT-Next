//! The repair sheets of the CLIP folder (`CLIP/Documentation`).
//!
//! `DocDb<vehicle>/SIE` holds one small XML file for each sheet. Its name says
//! what it is about: `C000_040_006_O_505004_104_0005.xml` is component
//! `C000_040_006_O`, fault `5050-04`, sheet type 104, variant 0005. A sheet
//! that fits several vehicles is in the folder of each, with the same name and
//! the same content, so it is kept once here.
//!
//! Everything only reads files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use roxmltree::{Document, Node};

use crate::db::ClipDb;
use crate::{decode_text, ClipError};

/// The part of the car a sheet is about, or a symptom or a method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// "C000_040_006_O"
    pub id: String,
    pub name: String,
    pub group: Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// control units
    Module,
    /// everything else that can be repaired or replaced
    Part,
    /// what the customer notices
    Symptom,
    /// functions and general methods
    Method,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sheet {
    /// file name without its ending
    pub name: String,
    /// index in [`Docs::components`]
    pub component: usize,
    /// "505004": fault number and failure type; "" for a sheet without a fault
    pub fault: String,
    /// 104 confirming a fault, 106 diagnosis, ...
    pub kind: u16,
    /// indexes in [`Docs::vehicles`]
    pub vehicles: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocVehicle {
    /// "159", as in `TCOM_159.Xml`
    pub number: String,
    dir: PathBuf,
}

/// All sheets of the folder by name.
#[derive(Debug, Default)]
pub struct Docs {
    pub vehicles: Vec<DocVehicle>,
    pub components: Vec<Component>,
    /// sorted by name, so the sheets of a component and of a fault are together
    pub sheets: Vec<Sheet>,
    /// control unit number -> component id
    links: HashMap<String, String>,
}

/// The sheets about one fault of a component, or its sheets without a fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub component: usize,
    pub fault: String,
    /// indexes in [`Docs::sheets`], in the order of the work
    pub sheets: Vec<usize>,
}

/// "5050-04"
pub fn fault_number(fault: &str) -> String {
    match (fault.get(..4), fault.get(4..)) {
        (Some(a), Some(b)) if !b.is_empty() => format!("{a}-{b}"),
        _ => fault.to_string(),
    }
}

/// The fault as generic scan tools show it: "C1050".
pub fn obd_code(fault: &str) -> String {
    match fault.get(..4).and_then(|h| u16::from_str_radix(h, 16).ok()) {
        Some(n) => {
            let letter = ["P", "C", "B", "U"][usize::from(n >> 14)];
            format!("{letter}{:04X}", n & 0x3FFF)
        }
        None => String::new(),
    }
}

/// A typed fault code as the start of [`Sheet::fault`]: "C1050", "c1050-04",
/// "5050", "5050-04" and "505004". None when it cannot be one.
pub fn typed_fault(word: &str) -> Option<String> {
    let w: String = word
        .chars()
        .filter(|c| *c != '-')
        .collect::<String>()
        .to_uppercase();
    if !w.is_ascii() {
        return None;
    }
    let hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    let top = match w.as_bytes().first()? {
        b'P' => 0,
        // these two are hex digits as well: "C1050" has five characters
        b'C' if w.len() % 2 == 1 => 1,
        b'B' if w.len() % 2 == 1 => 2,
        b'U' => 3,
        _ => {
            let digits = w.bytes().any(|b| b.is_ascii_digit());
            return (digits && hex(&w) && (w.len() == 4 || w.len() == 6)).then_some(w);
        }
    };
    let rest = &w[1..];
    if !hex(rest) || (rest.len() != 4 && rest.len() != 6) {
        return None;
    }
    let n = u16::from_str_radix(&rest[..4], 16).ok()?;
    (n < 0x4000).then(|| format!("{:04X}{}", n | (top << 14), &rest[4..]))
}

/// Order of the sheets in the work.
fn rank(kind: u16) -> usize {
    [104, 401, 402, 106, 111, 108, 110, 102, 502]
        .iter()
        .position(|k| *k == kind)
        .unwrap_or(99)
}

/// Entries of a folder by lower-case name.
fn listed(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect()
}

fn inside(dir: &Path, name: &str) -> Option<PathBuf> {
    listed(dir)
        .into_iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, p)| p)
}

/// `name` split into component, fault, type.
fn parts(name: &str) -> Option<(&str, &str, u16)> {
    let (id, rest) = (name.get(..14)?, name.get(14..)?);
    let mut p = rest.strip_prefix('_')?.split('_');
    let (fault, kind) = (p.next()?, p.next()?);
    let ok = fault.len() == 6 && fault.bytes().all(|b| b.is_ascii_hexdigit());
    Some((id, fault, kind.parse().ok().filter(|_| ok)?))
}

/// An attribute of the first tag, without reading the whole document.
fn attribute(text: &str, name: &str) -> Option<String> {
    let head = &text[text.find("<servinfo")?..];
    let head = &head[..head.find("<title").unwrap_or(head.len())];
    let at = head.find(&format!(" {name}=\""))? + name.len() + 3;
    let raw = &head[at..at + head[at..].find('"')?];
    Some(
        unescape(raw)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let known = rest.find(';').filter(|e| *e < 10).and_then(|e| {
            let c = match &rest[1..e] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                n => {
                    let n = n.strip_prefix('#')?;
                    let code = match n.strip_prefix('x') {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, e))
        });
        match known {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// "C000_040_006_O-ABS-ESP computer" without the number. Some names repeat
/// it, with a number of the author: "…_O-C000_040_026_O-PS-1369116-name".
fn plain_name(organ: &str) -> String {
    let mut s = organ;
    while s.len() > 15 && s.is_char_boundary(15) && parts_id(&s[..14]) && s.as_bytes()[14] == b'-' {
        s = &s[15..];
    }
    if let Some(r) = s.strip_prefix("PS-") {
        if let Some((n, name)) = r.split_once('-') {
            if n.bytes().all(|b| b.is_ascii_digit()) {
                s = name;
            }
        }
    }
    let s = s.trim();
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn parts_id(s: &str) -> bool {
    s.bytes().enumerate().all(|(i, b)| match i {
        0 | 13 => b.is_ascii_uppercase(),
        4 | 8 | 12 => b == b'_',
        _ => b.is_ascii_digit(),
    })
}

/// Names of control units say so.
fn is_module(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("computer") || n.contains("module") || n.contains("control unit")
}

/// Run `f` for every index on a few threads; false when it was stopped.
pub(crate) fn on_threads(count: usize, stop: &AtomicBool, f: impl Fn(usize) + Sync) -> bool {
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(6));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= count {
                        break;
                    }
                    f(i);
                }
            });
        }
    });
    !stop.load(Ordering::Relaxed)
}

impl Docs {
    /// The folder of the sheets inside a data folder.
    pub fn find(data: &Path) -> Option<PathBuf> {
        let clip = inside(data, "clip").unwrap_or_else(|| data.to_path_buf());
        let docs = inside(&clip, "documentation")?;
        let any = listed(&docs)
            .iter()
            .any(|(n, p)| vehicle_number(n).is_some() && inside(p, "sie").is_some());
        any.then_some(docs)
    }

    /// Read the names of all sheets and of their components.
    pub fn open(root: &Path) -> Result<Self, ClipError> {
        let mut dirs: Vec<(String, PathBuf)> = Vec::new();
        let mut links = HashMap::new();
        for (n, p) in listed(root) {
            if let Some(number) = vehicle_number(&n) {
                if let Some(sie) = inside(&p, "sie") {
                    dirs.push((number, sie));
                }
            } else if n.to_lowercase().ends_with("doclinks") {
                links = read_links(&p);
            }
        }
        dirs.sort();
        let mut names: BTreeMap<String, Vec<u16>> = BTreeMap::new();
        for (i, (_, dir)) in dirs.iter().enumerate() {
            let rd =
                std::fs::read_dir(dir).map_err(|e| ClipError::Io(dir.display().to_string(), e))?;
            for e in rd.flatten() {
                let n = e.file_name();
                let Some(n) = n.to_str() else { continue };
                // macOS leaves "._name" files on foreign disks
                let ending = n.len().checked_sub(4).filter(|at| n.is_char_boundary(*at));
                let Some(at) = ending.filter(|at| n[*at..].eq_ignore_ascii_case(".xml")) else {
                    continue;
                };
                if parts(&n[..at]).is_some() && !n.starts_with('.') {
                    names.entry(n[..at].to_string()).or_default().push(i as u16);
                }
            }
        }
        let vehicles = dirs
            .into_iter()
            .map(|(number, dir)| DocVehicle { number, dir })
            .collect();
        let mut d = Self {
            vehicles,
            links,
            ..Self::default()
        };
        // the names are sorted, so each component comes in one piece
        for (name, vehicles) in names {
            let Some((id, fault, kind)) = parts(&name) else {
                continue;
            };
            if d.components.last().map(|c| c.id.as_str()) != Some(id) {
                d.components.push(Component {
                    id: id.to_string(),
                    name: String::new(),
                    group: Group::Part,
                });
            }
            let fault = if fault == "000000" { "" } else { fault };
            d.sheets.push(Sheet {
                component: d.components.len() - 1,
                fault: fault.to_uppercase(),
                kind,
                vehicles,
                name,
            });
        }
        d.name_components();
        Ok(d)
    }

    fn name_components(&mut self) {
        let mut first = vec![usize::MAX; self.components.len()];
        for (i, s) in self.sheets.iter().enumerate().rev() {
            first[s.component] = i;
        }
        let names: Vec<_> = first.iter().map(|_| std::sync::OnceLock::new()).collect();
        on_threads(first.len(), &AtomicBool::new(false), |i| {
            let name = self
                .text(first[i])
                .ok()
                .and_then(|t| attribute(&t, "Organe"))
                .map(|o| plain_name(&o));
            let _ = names[i].set(name.unwrap_or_default());
        });
        let linked: HashSet<&String> = self.links.values().collect();
        for (c, n) in self.components.iter_mut().zip(names) {
            c.name = n.into_inner().unwrap_or_default();
            c.group = match c.id.as_bytes()[13] {
                b'S' => Group::Symptom,
                b'F' => Group::Method,
                _ if linked.contains(&c.id) || is_module(&c.name) => Group::Module,
                _ => Group::Part,
            };
            if c.name.is_empty() {
                c.name = c.id.clone();
            }
        }
    }

    /// Component of a control unit, by its number in `Uces.Xml`.
    pub fn component_of(&self, unit: &str) -> Option<usize> {
        let id = self.links.get(unit)?;
        self.components.iter().position(|c| &c.id == id)
    }

    /// The control units are linked to their components.
    pub fn has_links(&self) -> bool {
        !self.links.is_empty()
    }

    pub fn vehicle(&self, number: &str) -> Option<u16> {
        let at = self.vehicles.iter().position(|v| v.number == number)?;
        u16::try_from(at).ok()
    }

    /// The XML of a sheet.
    pub fn text(&self, sheet: usize) -> Result<String, ClipError> {
        let s = self
            .sheets
            .get(sheet)
            .ok_or_else(|| ClipError::Missing(sheet.to_string()))?;
        let mut last = ClipError::Missing(s.name.clone());
        for v in &s.vehicles {
            let p = self.vehicles[usize::from(*v)]
                .dir
                .join(format!("{}.xml", s.name));
            match std::fs::read(&p) {
                Ok(b) => return Ok(decode_text(&b)),
                Err(e) => last = ClipError::Io(p.display().to_string(), e),
            }
        }
        Err(last)
    }

    /// Vehicles, engines and equipment a sheet is for: "X79/K9K/658".
    pub fn applies(&self, sheet: usize) -> Vec<String> {
        let text = self.text(sheet).ok();
        let a = text.and_then(|t| attribute(&t, "sieconfigid"));
        let a = a.unwrap_or_default();
        a.split_whitespace().map(str::to_string).collect()
    }

    /// Sheets a link leads to: a name without its variant.
    pub fn linked(&self, name: &str, scope: &dyn Fn(&Sheet) -> bool) -> Vec<usize> {
        let from = self.sheets.partition_point(|s| s.name.as_str() < name);
        self.sheets[from..]
            .iter()
            .enumerate()
            .take_while(|(_, s)| s.name.starts_with(name))
            .filter(|(_, s)| {
                let rest = &s.name[name.len()..];
                (rest.is_empty() || rest.starts_with('_')) && scope(s)
            })
            .map(|(i, _)| from + i)
            .collect()
    }

    /// Group sheets (in the order of [`Docs::sheets`]) by component and fault.
    pub fn entries(&self, sheets: impl IntoIterator<Item = usize>) -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for i in sheets {
            let s = &self.sheets[i];
            match out.last_mut() {
                Some(e) if e.component == s.component && e.fault == s.fault => e.sheets.push(i),
                _ => out.push(Entry {
                    component: s.component,
                    fault: s.fault.clone(),
                    sheets: vec![i],
                }),
            }
        }
        for e in &mut out {
            e.sheets.sort_by_key(|i| (rank(self.sheets[*i].kind), *i));
        }
        out
    }

    /// Everything that fits all words: component names and numbers, fault
    /// codes in any spelling, and what `more` says about a sheet (the name of
    /// its fault, its type). Entries whose component name fits come first.
    pub fn search(
        &self,
        query: &str,
        scope: &dyn Fn(&Sheet) -> bool,
        more: &dyn Fn(&Sheet) -> String,
    ) -> Vec<Entry> {
        let words: Vec<(String, Option<String>)> = query
            .split_whitespace()
            .map(|w| (w.to_lowercase(), typed_fault(w)))
            .collect();
        if words.is_empty() {
            return Vec::new();
        }
        let names: Vec<String> = self
            .components
            .iter()
            .map(|c| format!("{} {}", c.name, c.id).to_lowercase())
            .collect();
        let fits = |s: &Sheet| {
            let mut extra: Option<String> = None;
            words.iter().all(|(w, code)| {
                names[s.component].contains(w)
                    || code
                        .as_ref()
                        .is_some_and(|c| !s.fault.is_empty() && s.fault.starts_with(c))
                    || extra
                        .get_or_insert_with(|| more(s).to_lowercase())
                        .contains(w)
            })
        };
        let hits = self.sheets.iter().enumerate();
        let hits = hits.filter(|(_, s)| scope(s) && fits(s)).map(|(i, _)| i);
        let mut out = self.entries(hits);
        let named = |e: &Entry| words.iter().all(|(w, _)| names[e.component].contains(w));
        out.sort_by_key(|e| !named(e));
        out
    }

    /// Search in what the sheets say. None when it was stopped.
    pub fn search_texts(
        &self,
        query: &str,
        scope: &dyn Fn(&Sheet) -> bool,
        stop: &AtomicBool,
        done: &AtomicUsize,
    ) -> Option<Vec<Entry>> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Some(Vec::new());
        }
        let sheets = self.sheets.iter().enumerate();
        let sheets: Vec<usize> = sheets.filter(|(_, s)| scope(s)).map(|(i, _)| i).collect();
        let hits = std::sync::Mutex::new(Vec::new());
        let all = on_threads(sheets.len(), stop, |i| {
            done.fetch_add(1, Ordering::Relaxed);
            let Ok(t) = self.text(sheets[i]) else { return };
            let t = said(&t).to_lowercase();
            if words.iter().all(|w| t.contains(w)) {
                if let Ok(mut h) = hits.lock() {
                    h.push(sheets[i]);
                }
            }
        });
        let mut hits = hits.into_inner().ok().filter(|_| all)?;
        hits.sort_unstable();
        Some(self.entries(hits))
    }
}

/// A fault name and the vehicles that use it.
type NameOf = (String, Vec<u16>);

/// Names of the faults, from the control units linked to the components.
#[derive(Debug, Default)]
pub struct FaultNames(HashMap<(usize, u16), Vec<NameOf>>);

impl FaultNames {
    pub fn read(docs: &Docs, db: &ClipDb) -> Self {
        let mut of_unit: HashMap<String, (usize, Vec<u16>)> = HashMap::new();
        for v in &db.vehicles {
            let Some(at) = docs.vehicle(&v.number()) else {
                continue;
            };
            let Ok(car) = db.vehicle(v) else { continue };
            for f in &car.units {
                if let Some(c) = docs.component_of(&f.unit.id) {
                    let e = of_unit.entry(f.unit.id.clone()).or_insert((c, Vec::new()));
                    if !e.1.contains(&at) {
                        e.1.push(at);
                    }
                }
            }
        }
        let mut units: Vec<_> = of_unit.into_iter().collect();
        units.sort();
        let read: Vec<_> = units.iter().map(|_| std::sync::OnceLock::new()).collect();
        on_threads(units.len(), &AtomicBool::new(false), |i| {
            let names = db.unit(&units[i].0).and_then(|u| db.fault_names(u).ok());
            let _ = read[i].set(names.unwrap_or_default());
        });
        let mut out: HashMap<_, Vec<(String, Vec<u16>)>> = HashMap::new();
        for ((_, (component, vehicles)), names) in units.into_iter().zip(read) {
            for (code, name) in names.into_inner().unwrap_or_default() {
                let all = out.entry((component, code)).or_default();
                match all.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, v)) => v.extend(&vehicles),
                    None => all.push((name, vehicles.clone())),
                }
            }
        }
        Self(out)
    }

    /// Name of a fault in these vehicles. Control units can differ: two names
    /// are both given, with more there is no telling which one it is.
    pub fn get(&self, component: usize, fault: &str, scope: &dyn Fn(u16) -> bool) -> String {
        let code = fault.get(..4).and_then(|h| u16::from_str_radix(h, 16).ok());
        let names = code.and_then(|c| self.0.get(&(component, c)));
        let fit: Vec<&str> = names
            .into_iter()
            .flatten()
            .filter(|(_, v)| v.iter().any(|v| scope(*v)))
            .map(|(n, _)| n.as_str())
            .collect();
        if fit.len() > 2 {
            return String::new();
        }
        fit.join(" / ")
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// "159" of "DocDb159"
fn vehicle_number(folder: &str) -> Option<String> {
    let n = folder
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("docdb"))?;
    let n = &folder[n.len()..];
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.to_string())
}

/// Files `Doc_<unit>.xml` that name the component of a control unit.
fn read_links(dir: &Path) -> HashMap<String, String> {
    let Some(units) = inside(dir, "ecus") else {
        return HashMap::new();
    };
    listed(&units)
        .into_iter()
        .filter_map(|(n, p)| {
            let n = n.to_lowercase();
            let unit = n.strip_prefix("doc_")?.strip_suffix(".xml")?.to_string();
            let text = decode_text(&std::fs::read(p).ok()?);
            let at = text.find(" DocLink=\"")? + 10;
            let id = text.get(at..at + 14).filter(|id| parts_id(id))?;
            Some((unit, id.to_string()))
        })
        .collect()
}

/// The words of a sheet without its tags: text, and the names in the tags that
/// point to values, commands and wiring.
fn said(xml: &str) -> String {
    let body = xml.find("<title").map_or(xml, |i| &xml[i..]);
    let mut out = String::with_capacity(body.len() / 2);
    for piece in body.split('<') {
        // the first piece is empty: the body starts with a tag
        let Some((tag, text)) = piece.split_once('>') else {
            continue;
        };
        if tag.starts_with("RN-") {
            for (i, v) in tag.split('"').enumerate() {
                if i % 2 == 1 {
                    out.push_str(v);
                    out.push(' ');
                }
            }
        }
        out.push_str(text);
    }
    let out = unescape(&out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------- one sheet ----------

/// What a tag asks the user to do with the diagnostic tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hint {
    /// look at a value: code, name, control unit
    Value(String, String, String),
    /// run a command: code, name, control unit
    Command(String, String, String),
    /// look at the faults of a control unit
    Faults(String),
    /// clear the faults of a control unit
    Clear(String),
    /// wiring diagram: parts and signal
    Wiring(String),
    /// workshop manual
    Manual(String),
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Title,
    /// a numbered step or a chapter; links lead here
    Step,
    Text,
    Item,
    Note,
    Caution,
    Warning,
    Question,
    Yes,
    No,
    TableHead,
    TableRow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// index of a block of the same sheet
    Step(usize),
    /// name of other sheets, see [`Docs::linked`]
    Sheet(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: BlockKind,
    pub indent: usize,
    pub text: String,
    /// cells of a table row
    pub cells: Vec<String>,
    pub links: Vec<(String, Target)>,
}

struct Reader<'h> {
    hint: &'h dyn Fn(Hint) -> String,
    out: Vec<Block>,
    /// id of a step -> its block
    steps: HashMap<String, usize>,
    /// titles of the steps, known before they are reached
    titles: HashMap<String, String>,
}

/// Text of a run of nodes, and the links in it.
#[derive(Default)]
struct Line {
    text: String,
    links: Vec<(String, Target)>,
}

impl Line {
    fn add(&mut self, t: &str) {
        for (i, w) in t.split_whitespace().enumerate() {
            let space = i > 0 || t.starts_with(char::is_whitespace);
            if space && !self.text.is_empty() && !self.text.ends_with(' ') {
                self.text.push(' ');
            }
            // a link or a hint has a space after it, whatever follows
            if matches!(w, "." | "," | ")") && self.text.ends_with(' ') {
                self.text.pop();
            }
            self.text.push_str(w);
        }
        if t.ends_with(char::is_whitespace) && !self.text.is_empty() && !self.text.ends_with(' ') {
            self.text.push(' ');
        }
    }
}

/// Tags that start a block of their own; everything else is part of a line.
fn is_block(tag: &str) -> bool {
    tag.starts_with("list")
        || tag.starts_with("item")
        || matches!(
            tag,
            "servinfosub"
                | "topic"
                | "zdiagnostic"
                | "testgrp"
                | "test1"
                | "title"
                | "ptxt"
                | "note"
                | "caution"
                | "warning"
                | "question"
                | "result"
                | "action"
                | "table"
                | "tgroup"
                | "thead"
                | "tbody"
                | "row"
                | "entry"
                | "colspec"
        )
}

/// Read a sheet. `hint` words what a tag asks for.
pub fn read_sheet(xml: &str, hint: &dyn Fn(Hint) -> String) -> Result<Vec<Block>, ClipError> {
    let doc = Document::parse(xml).map_err(|e| ClipError::Format("sheet".into(), e.to_string()))?;
    let mut titles = HashMap::new();
    for n in doc.descendants().filter(Node::is_element) {
        if let Some(id) = n.attribute("id") {
            let title = n.children().find(|c| c.has_tag_name("title"));
            let t: String = title
                .iter()
                .flat_map(|t| t.descendants())
                .filter(Node::is_text)
                .filter_map(|t| t.text())
                .collect();
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            titles.insert(id.to_string(), t);
        }
    }
    let mut r = Reader {
        hint,
        out: Vec::new(),
        steps: HashMap::new(),
        titles,
    };
    r.blocks(doc.root_element(), 0, BlockKind::Text, "");
    // links to steps that come later were kept by their id
    for i in 0..r.out.len() {
        let mut links = std::mem::take(&mut r.out[i].links);
        links.retain_mut(|(_, t)| match t {
            Target::Sheet(id) if id.starts_with('#') => match r.steps.get(&id[1..]) {
                Some(at) => {
                    *t = Target::Step(*at);
                    true
                }
                None => false,
            },
            _ => true,
        });
        r.out[i].links = links;
    }
    Ok(r.out)
}

impl Reader<'_> {
    fn push(&mut self, kind: BlockKind, indent: usize, mark: &str, line: Line) {
        let text = line.text.trim();
        if text.is_empty() && line.links.is_empty() {
            return;
        }
        self.out.push(Block {
            kind,
            indent,
            text: format!("{mark}{text}"),
            cells: Vec::new(),
            links: line.links,
        });
    }

    /// The children of `n`: lines and blocks. `mark` goes before the first line.
    fn blocks(&mut self, n: Node, indent: usize, kind: BlockKind, mark: &str) {
        let mut mark = mark.to_string();
        let mut kind = kind;
        let mut line = Line::default();
        let mut number = 0;
        for c in n.children() {
            let tag = c.tag_name().name();
            if !c.is_element() || !is_block(tag) {
                self.inline(c, &mut line);
                continue;
            }
            if !line.text.trim().is_empty() || !line.links.is_empty() {
                self.push(kind, indent, &mark, std::mem::take(&mut line));
                mark.clear();
                // only the first line of an item has its mark
                if kind == BlockKind::Item {
                    kind = BlockKind::Text;
                }
            }
            let before = self.out.len();
            match tag {
                "title" => {
                    let main = c.parent() == Some(c.document().root_element());
                    let mut l = Line::default();
                    self.inline(c, &mut l);
                    let k = if main {
                        BlockKind::Title
                    } else {
                        BlockKind::Step
                    };
                    self.push(k, indent, "", l);
                }
                "servinfosub" | "topic" | "zdiagnostic" | "testgrp" => {
                    if let Some(id) = c.attribute("id") {
                        self.steps.insert(id.to_string(), before);
                    }
                    self.blocks(c, indent, BlockKind::Text, "");
                }
                "note" => self.blocks(c, indent, BlockKind::Note, ""),
                "caution" => self.blocks(c, indent, BlockKind::Caution, ""),
                "warning" => self.blocks(c, indent, BlockKind::Warning, ""),
                "question" => self.blocks(c, indent, BlockKind::Question, ""),
                "result" => {
                    let mut l = Line::default();
                    self.inline(c, &mut l);
                    let no = l.text.trim().eq_ignore_ascii_case("no");
                    let k = if no { BlockKind::No } else { BlockKind::Yes };
                    self.push(k, indent, "", l);
                }
                "action" => self.blocks(c, indent + 1, BlockKind::Text, ""),
                "table" => self.table(c, indent),
                t if t.starts_with("item") => {
                    number += 1;
                    let ordered = n.attribute("type") == Some("ORDERED");
                    let m = if ordered {
                        format!("{number}. ")
                    } else {
                        "• ".to_string()
                    };
                    let k = match kind {
                        BlockKind::Text => BlockKind::Item,
                        k => k,
                    };
                    self.blocks(c, indent, k, &m);
                }
                t if t.starts_with("list") => {
                    let k = match kind {
                        BlockKind::Item => BlockKind::Text,
                        k => k,
                    };
                    self.blocks(c, indent + 1, k, "");
                }
                _ => self.blocks(c, indent, kind, &mark),
            }
            if self.out.len() > before {
                mark.clear();
                if kind == BlockKind::Item {
                    kind = BlockKind::Text;
                }
            }
        }
        self.push(kind, indent, &mark, line);
    }

    fn table(&mut self, table: Node, indent: usize) {
        for g in table.children().filter(Node::is_element) {
            if g.tag_name().name() != "tgroup" {
                self.blocks(g, indent, BlockKind::Text, "");
            }
        }
        for row in table.descendants().filter(|n| n.has_tag_name("row")) {
            let head = row.parent().is_some_and(|p| p.has_tag_name("thead"));
            let mut links = Vec::new();
            let cells: Vec<String> = row
                .children()
                .filter(|n| n.has_tag_name("entry"))
                .map(|e| {
                    // a cell holds the same things as a sheet
                    let from = self.out.len();
                    self.blocks(e, 0, BlockKind::Text, "");
                    let inner = self.out.split_off(from);
                    let mut lines = Vec::new();
                    for b in inner {
                        links.extend(b.links);
                        if b.cells.is_empty() {
                            lines.push(b.text);
                        } else {
                            lines.push(b.cells.join(" | "));
                        }
                    }
                    lines.join("\n")
                })
                .collect();
            if cells.iter().all(String::is_empty) && links.is_empty() {
                continue;
            }
            self.out.push(Block {
                kind: if head {
                    BlockKind::TableHead
                } else {
                    BlockKind::TableRow
                },
                indent,
                text: String::new(),
                cells,
                links,
            });
        }
    }

    fn inline(&mut self, n: Node, line: &mut Line) {
        if n.is_text() {
            line.add(n.text().unwrap_or(""));
            return;
        }
        if !n.is_element() {
            return;
        }
        let a = |k| n.attribute(k).unwrap_or("").trim().to_string();
        let hint = match n.tag_name().name() {
            "intxref" => {
                let id = a("refid");
                let title = self.titles.get(&id).cloned().unwrap_or_default();
                line.add(&format!(" {title} "));
                let label = if title.is_empty() { id.clone() } else { title };
                line.links.push((label, Target::Sheet(format!("#{id}"))));
                return;
            }
            "xref" => {
                let (to, label) = (a("sie-id"), link_name(&a("ref"), &a("sie-id")));
                line.add(&format!(" {label} "));
                if !to.is_empty() {
                    line.links.push((label, Target::Sheet(to)));
                }
                return;
            }
            "RN-CLIP-DISPLAY" => Hint::Value(
                a("STATE-OR-PARAMETER-CODE"),
                a("STATE-OR-PARAMETER-NAME"),
                a("DOMAIN-DESC"),
            ),
            "RN-CLIP-LAUNCH-ACTUATOR" => {
                Hint::Command(a("ACTUATOR-CODE"), a("ACTUATOR-DESC"), a("DOMAIN-DESC"))
            }
            "RN-CLIP-DISPLAY-DEFAULTS" => Hint::Faults(a("DOMAIN-DESC")),
            "RN-CLIP-ERASE-ALL-DEFAULTS" => Hint::Clear(a("DOMAIN-DESC")),
            "RN-NTSE-ACCESS" => {
                let part = |r, d| {
                    let (r, d) = (a(r), a(d));
                    match (r.is_empty(), d.is_empty()) {
                        (false, false) => format!("{r} {d}"),
                        _ => format!("{r}{d}"),
                    }
                };
                let all = [
                    part("PRIMARY-WIRING-DIAGRAM-REF", "PRIMARY-WIRING-DIAGRAM-DESC"),
                    part(
                        "SECONDARY-WIRING-DIAGRAM-REF",
                        "SECONDARY-WIRING-DIAGRAM-DESC",
                    ),
                    part("SIGNAL-CODE-REF", "SIGNAL-CODE-DESC"),
                ];
                let all: Vec<String> = all.into_iter().filter(|p| !p.is_empty()).collect();
                Hint::Wiring(all.join(", "))
            }
            "RN-RDC-ACCESS" => Hint::Manual(a("RDC-ELEMENT-DESC")),
            "RN-END-PROCEDURE" => Hint::End,
            _ => {
                for c in n.children() {
                    self.inline(c, line);
                }
                return;
            }
        };
        let t = (self.hint)(hint);
        line.add(&format!(" {t} "));
    }
}

/// "C000_070_004_O-speed limiter on/off control/000000-Generic/108-Component
/// function check": the names in it, which may hold a slash themselves.
fn link_name(full: &str, id: &str) -> String {
    let fault = parts(id).map_or("", |p| p.1);
    let at = full
        .rfind(&format!("/{fault}"))
        .filter(|_| !fault.is_empty());
    let Some(at) = at else {
        return plain_name(full);
    };
    let kind = full[at + 1..].split_once('/').map_or("", |x| x.1);
    let kind = kind.split_once('-').map_or(kind, |x| x.1);
    let fault = match fault {
        "000000" => String::new(),
        f => format!("{} · ", fault_number(f)),
    };
    format!("{} · {fault}{kind}", plain_name(&full[..at]))
}
