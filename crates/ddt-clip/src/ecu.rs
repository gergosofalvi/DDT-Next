//! One control unit, put together from its two files: the model (`FG`, names
//! and screens) and the services (`SG`, requests and formulas).

use std::collections::{BTreeMap, HashMap};

use roxmltree::{Document, Node};

use crate::db::{all, child, FaultKind, Texts, Unit};
use crate::formula::Formula;
use crate::hex_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Parameter,
    State,
    Ident,
    Command,
    Fault,
}

impl Kind {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "Parameter" => Self::Parameter,
            "State" => Self::State,
            "Identification" => Self::Ident,
            "Command" => Self::Command,
            "Default" => Self::Fault,
            _ => return None,
        })
    }
}

/// A reference to an item of the control unit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
}

/// A titled part of a screen.
#[derive(Debug, Clone, Default)]
pub struct Group {
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone)]
pub struct Screen {
    /// "DE" faults, "ID" identification, "SY" main values, "LC" reading the
    /// configuration, "SP" values by function, "AC" actuator tests, "CF"
    /// configuration, "VP" vehicle parameters, "RZ" resets, "SC"/"SCS"/"EZ"
    /// scenarios, "ED" more about a fault
    pub name: String,
    pub groups: Vec<Group>,
}

/// An expression; `Err` when it could not be read.
pub type Calc = Result<Formula, String>;

#[derive(Debug, Clone)]
pub struct Quantity {
    pub kind: Kind,
    pub name: String,
    /// the number used in workshop manuals, such as "PR013"
    pub code: String,
    pub label: String,
    /// name in the file itself, mostly English, whatever the language
    pub original: String,
    pub unit: String,
    /// decimals to show
    pub digits: Option<usize>,
    pub limits: Option<(f64, f64)>,
    /// value -> text (states)
    pub meanings: Vec<(String, String)>,
    pub help: Vec<String>,
    pub calc: Option<Calc>,
}

#[derive(Debug, Clone)]
pub struct Fault {
    pub name: String,
    pub code: String,
    pub label: String,
    /// the fault number the module sends (two bytes), if it sends numbers
    pub dtc: Option<u16>,
    /// more values stored with the fault
    pub stored: Vec<Item>,
    /// values worth looking at now
    pub current: Vec<Item>,
    pub help: Vec<String>,
    /// value of `kind_calc` -> text ("short circuit to ground")
    pub meanings: Vec<(String, String)>,
    pub exists: Option<Calc>,
    pub period: Option<Calc>,
    pub character: Option<Calc>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Input {
    #[default]
    None,
    /// (value in hex, text)
    Choice(Vec<(String, String)>),
    /// anything the user types
    Free,
}

#[derive(Debug, Clone)]
pub struct Command {
    pub name: String,
    pub code: String,
    /// "AC", "CF", "VP", "RZ", "SC"
    pub group: String,
    pub label: String,
    /// what must be done before it
    pub before: String,
    /// what to check after it
    pub after: String,
    pub input: Input,
    /// values it changes
    pub shows: Vec<Item>,
    pub statuses: Vec<(String, String)>,
    /// guided procedure instead of plain requests
    pub scenario: String,
    pub services: Vec<String>,
    /// it writes the VIN
    pub vin: Option<crate::vin::VinWrite>,
    /// a guided procedure that is a form
    pub form: Option<crate::form::Form>,
    /// a guided procedure that is a script, ready to run
    pub script: Option<std::sync::Arc<crate::script::Script>>,
    /// why a guided procedure cannot be used, for the check of a folder
    pub why_not: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// from 0
    pub byte: usize,
    /// from the highest bit of that byte
    pub bit: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mnemonic {
    pub little: bool,
    pub signed: bool,
    pub bits: usize,
    pub services: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Param {
    /// "DTC", "Snapshot", "n", "a", "r"
    pub kind: String,
    /// where it goes in the request, from 0
    pub at: usize,
    pub size: Option<usize>,
}

/// A reply that means something: beginning of the reply, status number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub bytes: Vec<u8>,
    pub status: String,
    /// the module is still working: ask again
    pub busy: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exchange {
    pub request: Vec<u8>,
    /// wait after it, ms
    pub delay: Option<u64>,
    pub params: Vec<Param>,
    pub answers: Vec<Answer>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Service {
    pub delay: u64,
    pub start: Exchange,
    pub again: Option<Exchange>,
    pub places: HashMap<String, Place>,
}

/// Layout of a value that is read with `22 id` and written with `2E id`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataId {
    pub bytes: usize,
    pub places: HashMap<String, Place>,
}

#[derive(Debug, Clone, Default)]
pub struct Ecu {
    pub id: String,
    pub doc: String,
    pub label: String,
    pub faults_as: FaultKind,
    pub screens: Vec<Screen>,
    pub values: HashMap<Item, Quantity>,
    pub faults: BTreeMap<String, Fault>,
    pub commands: HashMap<String, Command>,
    /// commands that clear the faults
    pub erasers: Vec<String>,
    pub services: HashMap<String, Service>,
    pub mnemonics: HashMap<String, Mnemonic>,
    pub data_ids: HashMap<String, DataId>,
    /// request of the fault codes
    pub fault_request: Vec<u8>,
    /// parts of the files that could not be read
    pub problems: Vec<String>,
}

fn attr(n: Node, name: &str) -> String {
    n.attribute(name).unwrap_or("").trim().to_string()
}

fn number(n: Node, name: &str) -> Option<usize> {
    n.attribute(name)?.trim().parse().ok()
}

fn refs(n: Node, tag: &str) -> Vec<Item> {
    child(n, tag).map(items).unwrap_or_default()
}

fn items(n: Node) -> Vec<Item> {
    n.children()
        .filter(|c| c.has_tag_name("DataRef"))
        .filter_map(|r| {
            Some(Item {
                kind: Kind::parse(r.attribute("type")?)?,
                name: attr(r, "name"),
            })
        })
        .collect()
}

fn meanings(n: Option<Node>, texts: &Texts) -> Vec<(String, String)> {
    n.into_iter()
        .flat_map(|n| all(n, "Correspondance").collect::<Vec<_>>())
        .map(|c| (attr(c, "value"), texts.of(c)))
        .collect()
}

fn help(n: Node, texts: &Texts) -> Vec<String> {
    n.children()
        .filter(|c| c.has_tag_name("Helps"))
        .flat_map(|h| all(h, "Line").collect::<Vec<_>>())
        .map(|line| {
            let parts: Vec<String> = all(line, "Label").map(|l| texts.of(l)).collect();
            let words: Vec<&str> = parts.iter().flat_map(|p| p.split_whitespace()).collect();
            words.join(" ").replace(" : ", ": ")
        })
        .filter(|l| !l.trim().is_empty())
        .collect()
}

fn label(n: Node, texts: &Texts) -> String {
    child(n, "Label").map(|l| texts.of(l)).unwrap_or_default()
}

fn screens(root: Node, texts: &Texts) -> Vec<Screen> {
    let Some(list) = child(root, "Screens") else {
        return Vec::new();
    };
    list.children()
        .filter(|c| c.has_tag_name("Screen"))
        .map(|s| {
            let mut groups = Vec::new();
            let mut add = |title: String, n: Node| {
                let items = items(n);
                if !items.is_empty() {
                    groups.push(Group { title, items });
                }
            };
            add(String::new(), s);
            for f in s.children().filter(|c| c.has_tag_name("Function")) {
                let name = texts.of(f);
                add(name.clone(), f);
                for sub in f.children().filter(|c| c.has_tag_name("SubFunction")) {
                    add(format!("{name} › {}", texts.of(sub)), sub);
                }
            }
            Screen {
                name: attr(s, "name"),
                groups,
            }
        })
        .collect()
}

/// `<Value>` and `<MnemoList>` of a node.
fn calc(n: Node) -> Option<Calc> {
    let text = child(n, "Value")?.text()?;
    if text.trim().is_empty() {
        return None;
    }
    let names: Vec<String> = child(n, "MnemoList")
        .into_iter()
        .flat_map(|l| all(l, "Mnemo").collect::<Vec<_>>())
        .map(|m| attr(m, "name"))
        .collect();
    Some(Formula::parse(text, &names))
}

fn answers(n: Option<Node>) -> Vec<Answer> {
    let Some(r) = n.and_then(|n| child(n, "Response")) else {
        return Vec::new();
    };
    r.descendants()
        .filter(|c| matches!(c.tag_name().name(), "Simple" | "Resp" | "RepeatInProgress"))
        .filter_map(|c| {
            Some(Answer {
                bytes: hex_bytes(c.attribute("val")?)?,
                status: attr(c, "status"),
                busy: c.has_tag_name("RepeatInProgress"),
            })
        })
        .collect()
}

fn exchange(n: Node) -> Option<Exchange> {
    let r = child(n, "Request")?;
    let bytes = hex_bytes(r.attribute("val")?)?;
    if bytes.is_empty() {
        return None;
    }
    Some(Exchange {
        request: bytes,
        delay: number(r, "nextDelay").map(|d| d as u64),
        params: all(r, "Param")
            .filter_map(|p| {
                Some(Param {
                    kind: attr(p, "type"),
                    at: number(p, "pos")?.checked_sub(1)?,
                    size: number(p, "size").filter(|s| *s > 0),
                })
            })
            .collect(),
        answers: answers(Some(n)),
    })
}

fn places(n: Node) -> HashMap<String, Place> {
    all(n, "MnemoLocation")
        .filter_map(|l| {
            Some((
                attr(l, "name"),
                Place {
                    byte: number(l, "startByte")?.checked_sub(1)?,
                    bit: number(l, "startBit").unwrap_or(0),
                },
            ))
        })
        .collect()
}

fn service_ids(n: Node) -> Vec<String> {
    all(n, "ServiceID").map(|s| attr(s, "name")).collect()
}

/// What the services file says about an item.
#[derive(Default)]
struct Behaviour {
    calc: Option<Calc>,
    dtc: Option<u16>,
    period: Option<Calc>,
    character: Option<Calc>,
    services: Vec<String>,
}

impl Ecu {
    pub(crate) fn read(
        u: &Unit,
        model: Node,
        packed: &HashMap<String, String>,
        texts: &Texts,
    ) -> Self {
        let mut e = Ecu {
            id: u.id.clone(),
            doc: u.doc.clone(),
            label: texts.of(model),
            faults_as: u.faults,
            screens: screens(model, texts),
            ..Self::default()
        };
        let mut how: HashMap<String, Behaviour> = HashMap::new();
        for (key, text) in packed {
            if text.starts_with('<') {
                match Document::parse(text) {
                    Ok(d) => e.packed(key, d.root_element(), &mut how),
                    Err(x) => e.problems.push(format!("{key}: {x}")),
                }
            }
        }
        // the request that lists the fault codes: the one that carries the
        // fault number
        let extract = packed
            .get("ExtractDBDTCCode")
            .or(packed.get("ExtractCode"))
            .and_then(|t| Document::parse(t).ok())
            .and_then(|d| {
                let m = all(d.root_element(), "Mnemo").next()?;
                Some(attr(m, "name"))
            });
        if let Some(m) = extract {
            let ids = e.mnemonics.get(&m).map(|m| m.services.as_slice());
            let list = ids.unwrap_or(&[]).iter().filter_map(|s| e.services.get(s));
            let request = list
                .filter(|s| s.places.contains_key(&m) && s.start.params.is_empty())
                .map(|s| &s.start.request)
                .find(|r| matches!(r[..], [0x17 | 0x18, ..] | [0x19, 0x02, ..]));
            e.fault_request = request.cloned().unwrap_or_default();
        }
        if let Some(datas) = child(model, "Datas") {
            for d in datas.children().filter(Node::is_element) {
                e.items(d, &mut how, texts);
            }
        }
        e.problems.sort();
        e
    }

    fn packed(&mut self, key: &str, n: Node, how: &mut HashMap<String, Behaviour>) {
        let (group, name) = key.split_once('\\').unwrap_or((key, ""));
        match n.tag_name().name() {
            "Service" => {
                let Some(start) = child(n, "Start").and_then(exchange) else {
                    self.problems.push(format!("{key}: no request"));
                    return;
                };
                let s = Service {
                    delay: number(n, "delay").unwrap_or(0) as u64,
                    start,
                    again: child(n, "Repeat").and_then(exchange),
                    places: places(n),
                };
                self.services.insert(attr(n, "serviceID"), s);
            }
            "Mnemonic" => {
                let Some(d) = child(n, "MnemoDatas") else {
                    return;
                };
                let m = Mnemonic {
                    little: attr(d, "littleEndian") == "1",
                    signed: attr(d, "type").starts_with('S'),
                    bits: number(d, "bitsLength").unwrap_or(0),
                    services: service_ids(n),
                };
                self.mnemonics.insert(attr(n, "name"), m);
            }
            "DataIds" => {
                for d in all(n, "DataId") {
                    let id = DataId {
                        bytes: number(d, "dataBitLength").unwrap_or(0).div_ceil(8),
                        places: places(d),
                    };
                    self.data_ids.insert(attr(d, "id").to_uppercase(), id);
                }
            }
            "Parameter" | "State" | "Identification" | "Command" | "DTCFault" | "BitBitFault" => {
                let id = if name.is_empty() { group } else { name };
                let inner = |which: &str| {
                    all(n, "Interpretation")
                        .find(|i| i.attribute("name") == Some(which))
                        .and_then(calc)
                };
                let b = Behaviour {
                    calc: child(n, "Computation").and_then(calc),
                    dtc: n.attribute("codeDTC").and_then(|c| c.trim().parse().ok()),
                    period: inner("InfoPeriod"),
                    character: inner("InfoComp"),
                    services: service_ids(n),
                };
                for c in [&b.calc, &b.period, &b.character].into_iter().flatten() {
                    if let Err(x) = c {
                        self.problems.push(format!("{key}: {x}"));
                    }
                }
                how.insert(id.to_string(), b);
            }
            _ => {}
        }
    }

    fn items(&mut self, list: Node, how: &mut HashMap<String, Behaviour>, texts: &Texts) {
        for n in list.children().filter(Node::is_element) {
            let name = attr(n, "name");
            let code = attr(n, "codeMR");
            let kind = match n.tag_name().name() {
                "Parameter" => Kind::Parameter,
                "State" => Kind::State,
                "Identification" => Kind::Ident,
                "Command" => {
                    let b = how.remove(&name).unwrap_or_default();
                    let mut c = command(n, name.clone(), code, b, texts);
                    let typed = |p: &Param| matches!(p.kind.as_str(), "n" | "a" | "r");
                    if c.input == Input::None
                        && c.services
                            .iter()
                            .filter_map(|s| self.services.get(s))
                            .any(|s| s.start.params.iter().any(typed))
                    {
                        c.input = Input::Free;
                    }
                    self.commands.insert(name, c);
                    continue;
                }
                "Default" => {
                    let b = how.remove(&name).unwrap_or_default();
                    let f = Fault {
                        code,
                        label: label(n, texts),
                        dtc: b.dtc,
                        stored: refs(n, "MemorisedInfo"),
                        current: refs(n, "CurrentInfo"),
                        help: help(n, texts),
                        meanings: meanings(child(n, "Caracterisation"), texts),
                        exists: b.calc,
                        period: b.period,
                        character: b.character,
                        name: name.clone(),
                    };
                    self.faults.insert(name, f);
                    continue;
                }
                "Eraser" => {
                    self.erasers = items(n).into_iter().map(|i| i.name).collect();
                    continue;
                }
                _ => continue,
            };
            let b = how.remove(&name).unwrap_or_default();
            let limit = |a| child(n, "Limits")?.attribute(a)?.trim().parse::<f64>().ok();
            let q = Quantity {
                kind,
                name: name.clone(),
                code,
                label: label(n, texts),
                original: child(n, "Label")
                    .map(|l| attr(l, "defaultText"))
                    .unwrap_or_default(),
                unit: child(n, "Unit").map(|u| texts.of(u)).unwrap_or_default(),
                digits: child(n, "Format")
                    .and_then(|f| f.text())
                    .and_then(|t| t.trim().parse().ok())
                    .filter(|d| *d <= 6),
                limits: limit("min").zip(limit("max")).filter(|(a, b)| a < b),
                meanings: meanings(child(n, "Interpretation"), texts),
                help: help(n, texts),
                calc: b.calc,
            };
            self.values.insert(Item { kind, name }, q);
        }
    }

    pub fn screen(&self, name: &str) -> Option<&Screen> {
        self.screens.iter().find(|s| s.name == name)
    }
}

fn command(n: Node, name: String, code: String, b: Behaviour, texts: &Texts) -> Command {
    let text = |tag| child(n, tag).map(|m| texts.of(m)).unwrap_or_default();
    let input = match child(n, "InputList") {
        None => Input::None,
        Some(l) => {
            let choices = meanings(Some(l), texts);
            if choices.is_empty() {
                Input::Free
            } else {
                Input::Choice(choices)
            }
        }
    };
    Command {
        name,
        code,
        group: attr(n, "type"),
        label: label(n, texts),
        before: text("PrerequisiteMessage"),
        after: text("ValidationMessage"),
        input,
        shows: refs(n, "DataList"),
        statuses: meanings(child(n, "StatusInterpretation"), texts),
        scenario: child(n, "Scenario")
            .and_then(|s| s.text())
            .unwrap_or("")
            .trim()
            .to_string(),
        services: b.services,
        vin: None,
        form: None,
        script: None,
        why_not: String::new(),
    }
}
