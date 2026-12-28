//! Guided procedures that come with a script: screens, buttons, texts, and
//! what to read and send when something happens.
//!
//! This is an own interpreter for the script files of the folder. It never
//! sends anything itself: reads and commands go to the [`Host`], which asks
//! the user before every command. A script that uses something this
//! interpreter does not know is not offered at all, so none can break off
//! half way because of it (see [`Script::load`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use roxmltree::Document;

use crate::command::{vin_crc, Step};
use crate::db::{ClipDb, Texts};
use crate::ecu::{Command, Ecu, Item, Kind};
use crate::eval::Replies;
use crate::{container, decode_text, hex_bytes, hex_text};

// ---------- the files ----------

/// A piece of a file, kept without its text.
#[derive(Debug, Clone, Default)]
struct Node {
    tag: String,
    attrs: HashMap<String, String>,
    kids: Vec<Node>,
}

impl Node {
    fn parse(xml: &str) -> Result<Self, String> {
        let doc = Document::parse(xml).map_err(|e| e.to_string())?;
        Ok(Self::of(doc.root_element()))
    }

    fn of(n: roxmltree::Node) -> Self {
        Self {
            tag: n.tag_name().name().to_string(),
            attrs: n
                .attributes()
                .map(|a| (a.name().to_string(), a.value().to_string()))
                .collect(),
            kids: n
                .children()
                .filter(|c| c.is_element())
                .map(Self::of)
                .collect(),
        }
    }

    fn get(&self, name: &str) -> &str {
        self.attrs.get(name).map_or("", String::as_str)
    }

    fn has(&self, name: &str) -> bool {
        self.attrs.contains_key(name)
    }

    fn all<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Node> {
        self.kids.iter().filter(move |k| k.tag == tag)
    }

    /// The first expression inside.
    fn inner(&self) -> Option<&Node> {
        self.kids
            .iter()
            .find(|k| k.tag == "Object" || k.tag == "Function")
    }

    fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Node)) {
        f(self);
        for k in &self.kids {
            k.walk(f);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Value(Item),
    /// name of the command
    Command(String),
}

#[derive(Debug, Clone)]
struct Query {
    /// asked again and again while its screen is open
    always: bool,
    /// kind, name of the data
    items: Vec<(String, String)>,
}

/// A field of a screen.
#[derive(Debug, Clone, Default)]
struct Widget {
    name: String,
    class: String,
    value: String,
    visible: bool,
    enabled: bool,
    items: Vec<String>,
    index: Option<usize>,
    max: i64,
}

#[derive(Debug, Clone)]
struct Event {
    key: String,
    event: String,
    args: Vec<(String, Node)>,
    run: String,
}

#[derive(Debug, Clone)]
struct Screen {
    name: String,
    widgets: Vec<Widget>,
    objects: Vec<Node>,
    events: Vec<Event>,
}

/// A script with everything it needs, checked.
#[derive(Debug)]
pub struct Script {
    pub name: String,
    ecu_name: String,
    blocks: HashMap<String, Node>,
    /// label -> the block it is in
    labels: HashMap<String, String>,
    scenario: String,
    title: Option<Node>,
    globals: Vec<Node>,
    events: Vec<Event>,
    screens: Vec<Screen>,
    first: usize,
    texts: HashMap<String, String>,
    codes: HashMap<String, String>,
    consts: HashMap<String, String>,
    /// name of the data -> what it is in this control unit
    data: HashMap<String, Target>,
    queries: HashMap<String, Query>,
}

fn param(n: &Node) -> (String, String) {
    (n.get("name").to_string(), n.get("value").to_string())
}

fn events(n: &Node) -> Vec<Event> {
    n.all("Events")
        .flat_map(|l| l.all("Event"))
        .filter_map(|e| {
            let key = match e.get("objectName") {
                "" => e.get("objectRef"),
                n => n,
            };
            Some(Event {
                key: key.to_string(),
                event: e.get("eventName").to_string(),
                args: e
                    .all("Argument")
                    .filter_map(|a| Some((a.get("name").to_string(), a.inner()?.clone())))
                    .collect(),
                run: e.all("Procedure").next()?.get("id").to_string(),
            })
        })
        .collect()
}

/// The fields of a screen file, in its order.
fn widgets(xml: &str) -> Result<Vec<Widget>, String> {
    // they start with an empty document type
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = Document::parse_with_options(xml, options).map_err(|e| e.to_string())?;
    let mut out: Vec<Widget> = Vec::new();
    for w in doc.descendants().filter(|n| n.has_tag_name("widget")) {
        let class = w.attribute("class").unwrap_or("");
        if matches!(class, "QWidget" | "QLayoutWidget") {
            continue;
        }
        let prop = |name: &str| {
            w.children()
                .find(|p| p.has_tag_name("property") && p.attribute("name") == Some(name))
                .and_then(|p| p.children().find(|c| c.is_element()))
                .and_then(|c| c.text())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let name = prop("name");
        if name.is_empty() || out.iter().any(|x| x.name == name) {
            continue;
        }
        out.push(Widget {
            name,
            class: class.to_string(),
            value: prop("text"),
            visible: prop("shown") != "false",
            enabled: true,
            max: 100,
            ..Widget::default()
        });
    }
    Ok(out)
}

const VALUES: [&str; 5] = ["Int", "Float", "Hexa", "String", "Boolean"];

/// Things a script can declare; the others would need files or devices this
/// application does not have.
const OBJECTS: [&str; 15] = [
    "Screen",
    "Scenario",
    "ECU",
    "Trace",
    "Delay",
    "Beep",
    "Timer",
    "Clock",
    "Query",
    "Data",
    "Label",
    "ComboBox",
    "LineEdit",
    "ProgressBar",
    "Led",
];

const METHODS: [&str; 50] = [
    "Equal",
    "NotEqual",
    "Greater",
    "Lower",
    "GreaterOrEqual",
    "LowerOrEqual",
    "Add",
    "Sub",
    "Mul",
    "Div",
    "Round",
    "And",
    "Or",
    "FromFloat",
    "FromInt",
    "FromHexa",
    "FromCodeText",
    "FromSystemVariable",
    "FromAscii",
    "ToAscii",
    "Concat",
    "SubString",
    "Mid",
    "IsNumber",
    "Open",
    "Exit",
    "Send",
    "UpdateDataNameAndSend",
    "AddStdButton",
    "AddCustomButton",
    "RemoveButton",
    "SetEnabledButton",
    "SetFocusButton",
    "SetFocus",
    "AddItem",
    "RemoveAll",
    "Wait",
    "Start",
    "Stop",
    "Log",
    "Connect",
    "Disconnect",
    "Beep",
    "Play",
    "Write",
    "Trace",
    "Info",
    "Warning",
    "Error",
    "Debug",
];

const PROPERTIES: [&str; 11] = [
    "value", "length", "index", "count", "max", "visible", "enabled", "title", "file", "help",
    "print",
];

impl Script {
    /// Read the script `name` for a control unit. `Err`: why it cannot be run.
    fn load(
        db: &ClipDb,
        texts: &Texts,
        ecu: &Ecu,
        name: &str,
        ecu_name: &str,
    ) -> Result<Self, String> {
        let raw = |f: &str| db.scenario_file(f).map_err(|e| e.to_string());
        let file = format!("{name}_Script.bqm");
        let packed = container::read(&file, &raw(&file)?).map_err(|e| e.to_string())?;
        let mut blocks = HashMap::new();
        let mut labels = HashMap::new();
        for (k, v) in packed {
            if v.trim_start().starts_with('<') {
                blocks.insert(k, Node::parse(&v)?);
            } else {
                labels.insert(k, v.trim().to_string());
            }
        }
        let xml = |f: &str| Node::parse(&decode_text(&raw(f)?));

        // name -> number of the text, and the texts
        let mut numbers = HashMap::new();
        xml(&format!("scendata/{name}_Text.xml"))?.walk(&mut |n| {
            if n.tag == "ScmParam" {
                let (k, v) = param(n);
                numbers.insert(k, v);
            }
        });
        let mut codes = HashMap::new();
        for (k, v) in &numbers {
            codes.insert(k.clone(), texts.get(v, v));
        }
        let set = |file: &str, kind: &str| -> HashMap<String, String> {
            let Ok(root) = xml(&format!("ecudata/{file}")) else {
                return HashMap::new();
            };
            let named = |n: &Node, want: &str| {
                n.all("ScmSet")
                    .find(|s| s.get("name").eq_ignore_ascii_case(want))
                    .cloned()
            };
            named(&root, kind)
                .and_then(|k| named(&k, ecu_name))
                .map(|s| s.all("ScmParam").map(param).collect())
                .unwrap_or_default()
        };
        let consts = set(&format!("{name}_Const_{ecu_name}.xml"), "Const");
        let data_codes = set(&format!("{name}_Ecu_{ecu_name}.xml"), "Data");

        let mut queries = HashMap::new();
        xml(&format!("scendata/{name}_Queries.xml"))?.walk(&mut |q| {
            if q.tag == "Query" {
                queries.insert(
                    q.get("name").to_string(),
                    Query {
                        always: q.get("refresh") == "always",
                        items: q
                            .all("EcuDataSet")
                            .flat_map(|s| &s.kids)
                            .map(|d| (d.tag.clone(), d.get("name").to_string()))
                            .collect(),
                    },
                );
            }
        });

        let root = blocks.get("Script").ok_or("no start")?;
        let main = root.all("Object").next().ok_or("no start")?.clone();
        let mut screens = Vec::new();
        let mut globals = Vec::new();
        let mut first = None;
        for o in main.all("Objects").flat_map(|l| l.all("Object")) {
            if o.get("type") != "Screen" {
                globals.push(o.clone());
                continue;
            }
            if o.get("method") == "Open" && first.is_none() {
                first = Some(screens.len());
            }
            let file = o
                .all("SetProperty")
                .find(|p| p.get("name") == "file")
                .map_or("", |p| p.get("value"));
            let widgets = if file.is_empty() {
                Vec::new()
            } else {
                widgets(&decode_text(&raw(&format!("screens/{name}_PC_{file}"))?))?
            };
            screens.push(Screen {
                name: o.get("name").to_string(),
                widgets,
                objects: o
                    .all("Objects")
                    .flat_map(|l| l.all("Object"))
                    .cloned()
                    .collect(),
                events: events(o),
            });
        }
        let mut me = Self {
            name: name.to_string(),
            ecu_name: ecu_name.to_string(),
            labels,
            scenario: main.get("name").to_string(),
            title: main
                .all("SetProperty")
                .find(|p| p.get("name") == "title")
                .cloned(),
            events: events(&main),
            globals,
            screens,
            first: first.ok_or("no first screen")?,
            texts: codes,
            codes: HashMap::new(),
            consts,
            data: HashMap::new(),
            queries,
            blocks,
        };
        me.resolve_data(ecu, &data_codes)?;
        me.check(texts)?;
        Ok(me)
    }

    fn resolve_data(&mut self, e: &Ecu, codes: &HashMap<String, String>) -> Result<(), String> {
        // queries whose data the script names itself
        let mut open: HashSet<&str> = HashSet::new();
        for b in self.blocks.values() {
            b.walk(&mut |n| {
                if n.get("method") == "UpdateDataNameAndSend" {
                    open.insert(match n.get("name") {
                        "" => n.get("ref"),
                        x => x,
                    });
                }
            });
        }
        let mut out = HashMap::new();
        for (name, q) in &self.queries {
            for (kind, data) in &q.items {
                let code = codes.get(data).unwrap_or(data);
                match target(e, kind, code) {
                    Some(t) => {
                        out.insert(data.clone(), t);
                    }
                    None if open.contains(name.as_str()) => {}
                    None => return Err(format!("the control unit has no {kind} {code}")),
                }
            }
        }
        self.data = out;
        Ok(())
    }

    /// Everything the script uses is known.
    fn check(&mut self, texts: &Texts) -> Result<(), String> {
        let mut bad: Option<String> = None;
        let mut codes = HashMap::new();
        for b in self.blocks.values() {
            b.walk(&mut |n| {
                let mut no = |what: String| {
                    bad.get_or_insert(what);
                };
                match n.tag.as_str() {
                    "Object" => {
                        let (ty, m) = (n.get("type"), n.get("method"));
                        let known = ty.is_empty()
                            || VALUES.contains(&ty)
                            || OBJECTS.contains(&ty)
                            || matches!(ty, "MessageBox" | "Button");
                        if !known {
                            no(format!("object {ty}"));
                        }
                        if !m.is_empty() && !METHODS.contains(&m) {
                            no(format!("method {ty}.{m}"));
                        }
                        let p = n.get("getProperty");
                        if !p.is_empty() && !PROPERTIES.contains(&p) {
                            no(format!("property {p}"));
                        }
                        let r = n.get("ref");
                        if r.starts_with("C_") && !self.consts.contains_key(r) {
                            no(format!("constant {r} is missing"));
                        }
                        if ty == "Query" && !r.is_empty() && !self.queries.contains_key(r) {
                            no(format!("{r} is missing"));
                        }
                        if m == "FromSystemVariable" {
                            n.walk(&mut |x| {
                                if x.get("value") == "VIN" {
                                    no("the VIN of the workshop system".into());
                                }
                            });
                        }
                        // numbers of texts that are used directly
                        if m == "FromCodeText" {
                            n.walk(&mut |x| {
                                let v = x.get("value");
                                if !v.is_empty() {
                                    codes.insert(v.to_string(), texts.get(v, v));
                                }
                            });
                        }
                    }
                    "Function"
                        if !matches!(
                            n.get("name"),
                            "inverted_crc_ccitt" | "checksum" | "random"
                        ) =>
                    {
                        no(format!("function {}", n.get("name")));
                    }
                    "GotoLabel" if !self.labels.contains_key(n.get("name")) => {
                        no(format!("label {} is missing", n.get("name")));
                    }
                    "Then" | "Else" | "Procedure"
                        if n.has("id") && !self.blocks.contains_key(n.get("id")) =>
                    {
                        no(format!("{} is missing", n.get("id")));
                    }
                    "Script" | "Objects" | "Events" | "Event" | "Procedure" | "Argument"
                    | "SetProperty" | "If" | "Then" | "Else" | "GotoLabel" | "Label" | "Break"
                    | "Function" => {}
                    t => no(format!("statement {t}")),
                }
            });
        }
        // constants and texts can be numbers of texts too
        for v in self.consts.values() {
            codes.insert(v.clone(), texts.get(v, v));
        }
        self.codes = codes;
        bad.map_or(Ok(()), Err)
    }

    fn screen(&self, name: &str) -> Option<usize> {
        self.screens.iter().position(|s| s.name == name)
    }

    /// Can it change something in the car? Else it only reads.
    pub fn sends(&self) -> bool {
        self.queries
            .values()
            .flat_map(|q| &q.items)
            .any(|i| i.0 == "Command")
    }
}

fn target(e: &Ecu, kind: &str, code: &str) -> Option<Target> {
    let code = code.trim();
    if kind == "Command" {
        return e
            .commands
            .iter()
            .find(|(_, c)| c.code.eq_ignore_ascii_case(code) && !c.services.is_empty())
            .map(|(n, _)| Target::Command(n.clone()));
    }
    let kind = match kind {
        "Parameter" => Kind::Parameter,
        "State" => Kind::State,
        "Identification" => Kind::Ident,
        _ => return None,
    };
    e.values
        .values()
        .find(|q| q.kind == kind && q.code.eq_ignore_ascii_case(code))
        .map(|q| {
            Target::Value(Item {
                kind,
                name: q.name.clone(),
            })
        })
}

/// Find the scripts of the guided procedures.
pub(crate) fn resolve(db: &ClipDb, texts: &Texts, e: &mut Ecu) {
    let mut out = Vec::new();
    for (name, c) in &e.commands {
        let s = &c.scenario;
        if !s.to_lowercase().starts_with("scenengine:") {
            continue;
        }
        let part = |key: &str| {
            let s = s.split_once('#')?.1;
            s.split('&').find_map(|p| {
                let (k, v) = p.split_once('=')?;
                k.eq_ignore_ascii_case(key).then(|| v.trim())
            })
        };
        let r = match (part("scen"), part("ecu")) {
            (Some(n), Some(id)) => Script::load(db, texts, e, n, id),
            _ => Err("no name".into()),
        };
        out.push((name.clone(), r));
    }
    for (name, r) in out {
        if let Some(c) = e.commands.get_mut(&name) {
            match r {
                Ok(s) => c.script = Some(Arc::new(s)),
                Err(why) => c.why_not = why,
            }
        }
    }
}

// ---------- values ----------

#[derive(Debug, Clone, PartialEq)]
enum V {
    Int(i64),
    Float(f64),
    Hexa(String),
    Text(String),
    Bool(bool),
}

impl V {
    fn num(&self) -> f64 {
        match self {
            V::Int(i) => *i as f64,
            V::Float(f) => *f,
            V::Hexa(h) => u128::from_str_radix(h.trim(), 16).map_or(0.0, |n| n as f64),
            V::Text(t) => t.trim().replace(',', ".").parse().unwrap_or(0.0),
            V::Bool(b) => f64::from(u8::from(*b)),
        }
    }

    fn int(&self) -> i64 {
        match self {
            V::Int(i) => *i,
            v => v.num() as i64,
        }
    }

    fn text(&self) -> String {
        match self {
            V::Int(i) => i.to_string(),
            V::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", *f as i64),
            V::Float(f) => {
                let s = format!("{f:.6}");
                s.trim_end_matches('0').trim_end_matches('.').to_string()
            }
            V::Hexa(h) | V::Text(h) => h.clone(),
            V::Bool(b) => u8::from(*b).to_string(),
        }
    }

    fn hexa(&self) -> String {
        match self {
            V::Int(_) | V::Float(_) => format!("{:X}", self.int()),
            v => v.text().trim().to_uppercase(),
        }
    }

    fn truth(&self) -> bool {
        match self {
            V::Bool(b) => *b,
            V::Text(t) => matches!(t.trim().to_lowercase().as_str(), "1" | "true"),
            v => v.num() != 0.0,
        }
    }

    fn to(self, ty: &str) -> V {
        match ty {
            "Int" => V::Int(self.int()),
            "Float" => V::Float(self.num()),
            "Hexa" => V::Hexa(self.hexa()),
            "Boolean" => V::Bool(self.truth()),
            "String" => V::Text(self.text()),
            _ => self,
        }
    }

    fn ty(&self) -> &'static str {
        match self {
            V::Int(_) => "Int",
            V::Float(_) => "Float",
            V::Hexa(_) => "Hexa",
            V::Text(_) => "String",
            V::Bool(_) => "Boolean",
        }
    }

    fn literal(ty: &str, text: &str) -> V {
        let zero = if text.trim().is_empty() { "0" } else { text };
        match ty {
            "Int" | "Float" => V::Text(zero.into()).to(ty),
            "Hexa" => V::Hexa(zero.trim().to_uppercase()),
            "Boolean" => V::Bool(V::Text(text.into()).truth()),
            _ => V::Text(text.to_string()),
        }
    }
}

fn compare(a: &V, b: &V, ty: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    match ty {
        "Int" | "Float" | "Hexa" => a.num().partial_cmp(&b.num()).unwrap_or(Equal),
        "Boolean" => a.truth().cmp(&b.truth()),
        _ => a.text().trim().cmp(b.text().trim()),
    }
}

// ---------- running ----------

/// What the user can press or fill in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Button(i64),
    /// field, text, and whether Enter was pressed
    Edit(String, String, bool),
    Choose(String, usize),
    Push(String),
    /// close the procedure
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Text,
    Edit,
    Choice,
    Push,
    Progress,
    Lamp,
}

/// A line of the present screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub kind: RowKind,
    pub text: String,
    pub enabled: bool,
    pub items: Vec<String>,
    pub index: Option<usize>,
    /// progress from 0 to 1, or a lamp that is on
    pub level: f32,
}

/// A button of the bottom line. The numbers of the usual ones have a meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub id: i64,
    /// None: 0 back, 1 next, 2 confirm, 3 finish
    pub label: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct View {
    pub title: String,
    pub rows: Vec<Row>,
    pub buttons: Vec<Button>,
}

/// How a command of a script ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    Done,
    /// with the reason byte of the module, when it gave one
    Refused(Option<u8>),
    /// the user did not want it, or stopped: the procedure ends
    Stop,
}

/// What a script needs from the application.
pub trait Host {
    /// Send a read. None: no answer or refused.
    fn read(&mut self, request: &[u8]) -> Option<Vec<u8>>;
    /// Ask the user, then send the steps of a command.
    fn send(&mut self, command: &Command, steps: &[Step]) -> Sent;
    fn show(&mut self, view: &View);
    /// A question with the numbers of its buttons: 1 OK, 2 cancel, 3 yes,
    /// 4 no, 5 abort, 6 retry, 7 ignore. None: close the procedure.
    fn ask(&mut self, title: &str, text: &str, buttons: &[i64]) -> Option<i64>;
    /// What the user did. With a time: None when nothing came until then.
    fn action(&mut self, wait: Option<Duration>) -> Option<Action>;
    /// Wait; false when the user wants to stop.
    fn wait(&mut self, ms: u64) -> bool;
}

/// Why it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// the script closed itself
    Finished,
    /// the user closed it
    Closed,
    /// something in it is not possible
    Broken(String),
}

enum Var {
    Value(V),
    /// a delay, timer and so on: its kind and value
    Thing(String, V),
}

struct Timer {
    due: Instant,
    every: Duration,
    once: bool,
}

struct Engine<'a> {
    s: &'a Script,
    ecu: &'a Ecu,
    host: &'a mut dyn Host,
    globals: HashMap<String, Var>,
    locals: HashMap<String, Var>,
    types: HashMap<String, String>,
    screen: usize,
    widgets: Vec<Widget>,
    buttons: Vec<Button>,
    title: String,
    heading: String,
    data: HashMap<String, V>,
    /// data the script named itself
    renamed: HashMap<String, String>,
    queue: VecDeque<(String, &'static str, Option<V>)>,
    pending: VecDeque<(String, Option<V>)>,
    active: Vec<String>,
    timers: HashMap<String, Timer>,
}

type Res<T> = Result<T, End>;

fn broken<T>(what: impl Into<String>) -> Res<T> {
    Err(End::Broken(what.into()))
}

/// More statements or events without the user than any real script needs.
const MAX_STEPS: usize = 100_000;

/// The numbers scripts compare the end of a command with.
const FINISHED: i64 = 13082;
const IMPOSSIBLE: i64 = 13081;

/// Run a script until it ends.
pub fn run(s: &Script, ecu: &Ecu, host: &mut dyn Host) -> End {
    let mut e = Engine {
        s,
        ecu,
        host,
        globals: HashMap::new(),
        locals: HashMap::new(),
        types: HashMap::new(),
        screen: s.first,
        widgets: Vec::new(),
        buttons: Vec::new(),
        title: String::new(),
        heading: String::new(),
        data: HashMap::new(),
        renamed: HashMap::new(),
        queue: VecDeque::new(),
        pending: VecDeque::new(),
        active: Vec::new(),
        timers: HashMap::new(),
    };
    match e.main() {
        Ok(()) => End::Finished,
        Err(end) => end,
    }
}

impl Engine<'_> {
    fn main(&mut self) -> Res<()> {
        let s = self.s;
        for o in &s.globals {
            self.declare(o, false)?;
        }
        if let Some(t) = &s.title {
            self.title = match t.inner() {
                Some(n) => self.value(n)?.text(),
                None => t.get("value").to_string(),
            };
        }
        self.open(s.first)?;
        let mut shown = None;
        loop {
            self.events()?;
            let view = self.view();
            if shown.as_ref() != Some(&view) {
                self.host.show(&view);
                shown = Some(view);
            }
            let wait = if !self.pending.is_empty() {
                Some(Duration::from_millis(20))
            } else if !self.active.is_empty() || !self.timers.is_empty() {
                Some(Duration::from_millis(100))
            } else {
                None
            };
            if let Some(a) = self.host.action(wait) {
                self.act(a)?;
                continue;
            }
            if wait.is_none() {
                return Err(End::Closed);
            }
            self.tick();
            let batch: Vec<_> = self.pending.drain(..).collect();
            if batch.is_empty() {
                for q in self.active.clone() {
                    self.ask(&q, None)?;
                }
            }
            for (q, p) in batch {
                self.ask(&q, p)?;
            }
        }
    }

    fn act(&mut self, a: Action) -> Res<()> {
        let screen = self.s.screens[self.screen].name.clone();
        match a {
            Action::Exit => return Err(End::Closed),
            Action::Button(id) => {
                if self.buttons.iter().any(|b| b.id == id && b.enabled) {
                    self.post(&screen, "OnLocalBar", Some(V::Int(id)));
                }
            }
            Action::Edit(id, text, enter) => {
                self.widget(&id).value.clone_from(&text);
                if enter {
                    self.post(&id, "OnReturnPressed", Some(V::Text(text)));
                } else {
                    self.post(&id, "OnValueChanged", Some(V::Text(text)));
                }
            }
            Action::Choose(id, i) => {
                let w = self.widget(&id);
                if i < w.items.len() {
                    w.index = Some(i);
                    self.post(&id, "OnSelectedItem", Some(V::Int(i as i64)));
                }
            }
            Action::Push(id) => self.post(&id, "OnCommand", None),
        }
        Ok(())
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let mut names: Vec<String> = self
            .timers
            .iter()
            .filter(|(_, t)| t.due <= now)
            .map(|(n, _)| n.clone())
            .collect();
        names.sort();
        for n in names {
            if let Some(t) = self.timers.get_mut(&n) {
                if t.once {
                    self.timers.remove(&n);
                } else {
                    t.due = now + t.every;
                }
            }
            self.post(&n, "OnTimeout", None);
        }
    }

    fn view(&self) -> View {
        let rows = self
            .widgets
            .iter()
            .filter(|w| w.visible)
            .filter_map(|w| {
                let v = V::Text(w.value.clone());
                let (kind, level) = match w.class.as_str() {
                    "QComboBox" => (RowKind::Choice, 0.0),
                    "QLineEdit" => (RowKind::Edit, 0.0),
                    "QtEzMultiLinePushButton" | "QPushButton" => (RowKind::Push, 0.0),
                    "QProgressBar" => {
                        let max = w.max.max(1) as f64;
                        (RowKind::Progress, (v.num() / max).clamp(0.0, 1.0) as f32)
                    }
                    "SE_Led" => (RowKind::Lamp, f32::from(u8::from(v.truth()))),
                    _ if w.value.trim().is_empty() => return None,
                    _ => (RowKind::Text, 0.0),
                };
                Some(Row {
                    id: w.name.clone(),
                    kind,
                    text: w.value.clone(),
                    enabled: w.enabled,
                    items: w.items.clone(),
                    index: w.index,
                    level,
                })
            })
            .collect();
        View {
            title: if self.heading.is_empty() {
                self.title.clone()
            } else {
                self.heading.clone()
            },
            rows,
            buttons: self.buttons.clone(),
        }
    }

    fn post(&mut self, key: &str, event: &'static str, v: Option<V>) {
        self.queue.push_back((key.to_string(), event, v));
    }

    fn events(&mut self) -> Res<()> {
        let mut n = 0;
        while let Some((key, event, v)) = self.queue.pop_front() {
            n += 1;
            if n > MAX_STEPS / 10 {
                return broken("endless loop");
            }
            let s = self.s;
            let list = s.screens[self.screen].events.iter().chain(&s.events);
            let mut run = Vec::new();
            for e in list.filter(|e| e.key == key && e.event == event) {
                let mut ok = true;
                for (_, want) in &e.args {
                    let want = self.value(want)?;
                    let same = v
                        .as_ref()
                        .is_some_and(|v| compare(v, &want, want.ty()).is_eq());
                    ok &= same;
                }
                if ok {
                    run.push(&e.run);
                }
            }
            for id in run {
                self.block(id)?;
            }
        }
        Ok(())
    }

    fn block(&mut self, id: &str) -> Res<()> {
        let s = self.s;
        let find = |id: &str| s.blocks.get(id).ok_or(End::Broken(format!("no {id}")));
        let mut list = &find(id)?.kids;
        let mut i = 0;
        let mut steps = 0;
        while let Some(st) = list.get(i) {
            steps += 1;
            if steps > MAX_STEPS {
                return broken("endless loop");
            }
            i += 1;
            match st.tag.as_str() {
                "Object" | "Function" => {
                    self.eval(st)?;
                }
                "Break" => return Ok(()),
                "If" => {
                    let Some(cond) = st.inner() else {
                        return broken("a condition is missing");
                    };
                    let way = if self.value(cond)?.truth() {
                        "Then"
                    } else {
                        "Else"
                    };
                    if let Some(b) = st.all(way).next() {
                        // the rest of this block belongs to the other way
                        list = &find(b.get("id"))?.kids;
                        i = 0;
                    }
                }
                "GotoLabel" => {
                    let label = st.get("name");
                    let to = s.labels.get(label).map_or("", String::as_str);
                    list = &find(to)?.kids;
                    let at = list
                        .iter()
                        .position(|x| x.tag == "Label" && x.get("name") == label);
                    let Some(at) = at else {
                        return broken(format!("no {label}"));
                    };
                    i = at + 1;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn open(&mut self, screen: usize) -> Res<()> {
        let s = self.s;
        self.screen = screen;
        self.active.clear();
        self.pending.clear();
        self.timers.clear();
        self.locals.clear();
        self.buttons.clear();
        self.heading.clear();
        self.widgets.clone_from(&s.screens[screen].widgets);
        for o in &s.screens[screen].objects {
            self.declare(o, true)?;
        }
        self.post(&s.screens[screen].name, "OnOpen", None);
        Ok(())
    }

    fn declare(&mut self, o: &Node, local: bool) -> Res<()> {
        let (name, ty) = (o.get("name").to_string(), o.get("type").to_string());
        if ty.is_empty() && self.types.contains_key(&name) {
            self.eval(o)?;
            return Ok(());
        }
        let var = if VALUES.contains(&ty.as_str()) {
            let v = if !o.get("method").is_empty() {
                self.call(o)?.unwrap_or(V::Text(String::new()))
            } else if o.has("value") {
                V::literal(&ty, o.get("value"))
            } else if let Some(n) = o.inner() {
                self.value(n)?
            } else {
                V::literal(&ty, "")
            };
            Var::Value(v.to(&ty))
        } else {
            let mut v = V::literal("Int", o.get("value"));
            for p in o.all("SetProperty").filter(|p| p.get("name") == "value") {
                v = self.property(p)?;
            }
            Var::Thing(ty.clone(), v)
        };
        self.types.insert(name.clone(), ty);
        if local {
            self.locals.insert(name, var);
        } else {
            self.globals.insert(name, var);
        }
        Ok(())
    }

    fn var(&self, name: &str) -> Option<&Var> {
        self.locals.get(name).or_else(|| self.globals.get(name))
    }

    fn assign(&mut self, name: &str, v: V) {
        let v = match self.types.get(name) {
            Some(t) => v.to(t),
            None => v,
        };
        let map = if self.locals.contains_key(name) {
            &mut self.locals
        } else {
            &mut self.globals
        };
        map.insert(name.to_string(), Var::Value(v));
    }

    fn code_text(&self, code: &str) -> String {
        let code = code.trim();
        self.s
            .codes
            .get(code)
            .map_or_else(|| code.to_string(), Clone::clone)
    }

    /// The field; one that is not on the screen is remembered but not shown.
    fn widget(&mut self, name: &str) -> &mut Widget {
        let base = name.split('.').next().unwrap_or(name);
        let at = self
            .widgets
            .iter()
            .position(|w| w.name == name)
            .or_else(|| self.widgets.iter().position(|w| w.name == base));
        let at = at.unwrap_or_else(|| {
            self.widgets.push(Widget {
                name: name.to_string(),
                enabled: true,
                max: 100,
                ..Widget::default()
            });
            self.widgets.len() - 1
        });
        &mut self.widgets[at]
    }

    fn reference(&self, r: &str) -> V {
        if let Some(t) = self.s.texts.get(r) {
            return V::Text(t.clone());
        }
        if let Some(c) = self.s.consts.get(r) {
            let ty = match r.as_bytes().get(2) {
                Some(b'i') => "Int",
                Some(b'f') => "Float",
                Some(b'h') => "Hexa",
                Some(b'b') => "Boolean",
                _ => "String",
            };
            return V::literal(ty, c);
        }
        if let Some(v) = self.data.get(r) {
            return v.clone();
        }
        if let Some(w) = self.widgets.iter().find(|w| w.name == r) {
            return V::Text(w.value.clone());
        }
        match self.var(r) {
            Some(Var::Value(v)) => v.clone(),
            _ => V::Text(String::new()),
        }
    }

    /// An expression that has to give a value.
    fn value(&mut self, n: &Node) -> Res<V> {
        Ok(self.eval(n)?.unwrap_or(V::Text(String::new())))
    }

    fn property(&mut self, p: &Node) -> Res<V> {
        match p.inner() {
            Some(n) => self.value(n),
            None => Ok(V::Text(p.get("value").to_string())),
        }
    }

    fn args(&mut self, n: &Node) -> Res<HashMap<String, V>> {
        let mut out = HashMap::new();
        for a in n.all("Argument") {
            let v = match (a.get("objectName"), a.inner()) {
                ("", Some(i)) => self.value(i)?,
                ("", None) => continue,
                (name, _) => self.reference(name),
            };
            out.insert(a.get("name").to_string(), v);
        }
        Ok(out)
    }

    fn eval(&mut self, n: &Node) -> Res<Option<V>> {
        if n.tag == "Function" {
            return self.function(n).map(Some);
        }
        let (name, r, ty) = (n.get("name"), n.get("ref"), n.get("type"));
        let method = n.get("method");
        if !method.is_empty() {
            let v = self.call(n)?;
            if let Some(v) = v.as_ref().filter(|_| {
                ty.is_empty()
                    && method.starts_with("From")
                    && matches!(self.var(name), Some(Var::Value(_)))
            }) {
                self.assign(name, v.clone());
            }
            return Ok(v);
        }
        if n.all("SetProperty").next().is_some() {
            let target = if name.is_empty() { r } else { name };
            for p in n.all("SetProperty") {
                let v = self.property(p)?;
                self.set_property(target, ty, p.get("name"), v)?;
            }
            return Ok(None);
        }
        if !n.get("getProperty").is_empty() {
            return self.get_property(n).map(Some);
        }
        if !name.is_empty() {
            if let Some(i) = n.inner() {
                let v = self.value(i)?;
                self.assign(name, v.clone());
                return Ok(Some(v));
            }
            return Ok(match self.var(name) {
                Some(Var::Value(v)) => Some(v.clone()),
                _ => None,
            });
        }
        if !r.is_empty() {
            return Ok(Some(self.reference(r).to(ty)));
        }
        if n.has("value") {
            return Ok(Some(V::literal(ty, n.get("value"))));
        }
        match n.inner() {
            Some(i) => Ok(Some(self.value(i)?.to(ty))),
            None => Ok(Some(V::literal(ty, ""))),
        }
    }

    fn get_property(&mut self, n: &Node) -> Res<V> {
        let (name, r, ty) = (n.get("name"), n.get("ref"), n.get("type"));
        let prop = n.get("getProperty");
        let field = matches!(
            ty,
            "ComboBox" | "LineEdit" | "Label" | "ProgressBar" | "Led"
        ) || r.starts_with("M_");
        if field && prop != "length" {
            let w = self.widget(if r.is_empty() { name } else { r });
            let combo = w.class == "QComboBox" || ty == "ComboBox";
            let v = V::Text(w.value.clone());
            return Ok(match prop {
                "index" => V::Int(w.index.map_or(-1, |i| i as i64)),
                "count" => V::Int(w.items.len() as i64),
                "max" => V::Int(w.max),
                "value" if combo => V::Text(
                    w.index
                        .and_then(|i| w.items.get(i).cloned())
                        .unwrap_or_default(),
                ),
                "value" if ty == "Led" => V::Bool(v.truth()),
                "value" if ty == "ProgressBar" => V::Int(v.int()),
                "value" => v,
                p => return broken(format!("property {p}")),
            });
        }
        let base = match (n.inner(), name, r) {
            (Some(i), ..) => self.value(i)?,
            (_, "", r) => self.reference(r),
            (_, name, _) => match self.var(name) {
                Some(Var::Value(v) | Var::Thing(_, v)) => v.clone(),
                None => V::Text(String::new()),
            },
        };
        match prop {
            "value" => Ok(base),
            "length" => Ok(V::Int(base.text().chars().count() as i64)),
            p => broken(format!("property {p}")),
        }
    }

    fn set_property(&mut self, target: &str, ty: &str, prop: &str, v: V) -> Res<()> {
        if matches!(prop, "file" | "help" | "exit" | "print" | "domain") {
            return Ok(());
        }
        if target == self.s.scenario {
            if prop == "title" {
                self.title = v.text();
            }
            return Ok(());
        }
        if self.s.screen(target).is_some() {
            if prop == "title" {
                self.heading = v.text();
            }
            return Ok(());
        }
        let map = if self.locals.contains_key(target) {
            &mut self.locals
        } else {
            &mut self.globals
        };
        match map.get_mut(target) {
            Some(Var::Thing(_, x)) => {
                if prop == "value" {
                    *x = v;
                }
                return Ok(());
            }
            Some(Var::Value(_)) if prop == "value" => {
                self.assign(target, v);
                return Ok(());
            }
            _ => {}
        }
        let w = self.widget(target);
        match prop {
            "value" if ty == "Led" => w.value = V::Bool(v.truth()).text(),
            "value" => w.value = v.text(),
            "visible" => w.visible = v.truth(),
            "enabled" => w.enabled = v.truth(),
            "index" => {
                let i = usize::try_from(v.int()).ok();
                w.index = i.filter(|i| *i < w.items.len());
            }
            "max" => w.max = v.int(),
            "title" => {}
            p => return broken(format!("property {p}")),
        }
        Ok(())
    }

    fn function(&mut self, n: &Node) -> Res<V> {
        let args = self.args(n)?;
        let bytes = || {
            let h = args.get("value").map(V::hexa).unwrap_or_default();
            hex_bytes(&h).ok_or(End::Broken(format!("no whole bytes: {h}")))
        };
        Ok(V::Hexa(match n.get("name") {
            "inverted_crc_ccitt" => hex_text(&vin_crc(&bytes()?).to_le_bytes()),
            "checksum" => {
                let sum = bytes()?.iter().fold(0u8, |a, b| a.wrapping_add(*b));
                hex_text(&[sum])
            }
            "random" => {
                let n = args.get("size").map_or(0, V::int).clamp(0, 64);
                let mut seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64)
                    | 1;
                let mut next = || {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 24) as u8 % 255 + 1
                };
                hex_text(&(0..n).map(|_| next()).collect::<Vec<_>>())
            }
            f => return broken(format!("function {f}")),
        }))
    }

    fn call(&mut self, n: &Node) -> Res<Option<V>> {
        let (method, name, ty) = (n.get("method"), n.get("name"), n.get("type"));
        let target = if name.is_empty() { n.get("ref") } else { name };
        let args = self.args(n)?;
        let int = |k: &str| args.get(k).map_or(0, V::int);
        if let Some(i) = self.s.screen(target) {
            return self.screen_method(i, method, &args).map(|()| None);
        }
        if target == self.s.scenario || ty == "Scenario" {
            return match method {
                "Exit" => Err(End::Finished),
                _ => Ok(None),
            };
        }
        if ty == "Query" || self.s.queries.contains_key(target) {
            return self.query_method(target, method, &args).map(|()| None);
        }
        if ty == "MessageBox" {
            return self.message(n).map(Some);
        }
        if let Some(Var::Thing(kind, v)) = self.var(target) {
            let ms = v.num().max(0.0) as u64;
            match (kind.as_str(), method) {
                ("Delay", "Wait") => {
                    // show what the script wrote before it waits
                    let view = self.view();
                    self.host.show(&view);
                    if !self.host.wait(ms) {
                        return Err(End::Closed);
                    }
                }
                ("Timer", "Start") => {
                    let every = Duration::from_millis(int("timeout").max(50) as u64);
                    let t = Timer {
                        due: Instant::now() + every,
                        every,
                        once: args.get("singleShot").is_some_and(V::truth),
                    };
                    self.timers.insert(target.to_string(), t);
                }
                ("Timer", "Stop") => {
                    self.timers.remove(target);
                }
                // the session is already open
                ("ECU", "Connect" | "Disconnect") | ("Trace" | "Beep" | "Clock", _) => {}
                (k, m) => return broken(format!("{k}.{m}")),
            }
            return Ok(None);
        }
        let field = matches!(
            ty,
            "ComboBox" | "LineEdit" | "Button" | "Label" | "ProgressBar" | "Led"
        );
        if field || n.get("ref").starts_with("M_") {
            let w = self.widget(target);
            match method {
                "AddItem" => {
                    let text = args.get("value").map(V::text).unwrap_or_default();
                    let at = usize::try_from(int("index")).unwrap_or(usize::MAX);
                    w.items.insert(at.min(w.items.len()), text);
                }
                "RemoveAll" => {
                    w.items.clear();
                    w.index = None;
                }
                "SetFocus" => {}
                m => return broken(format!("{ty}.{m}")),
            }
            return Ok(None);
        }

        let base = if n.has("value") {
            Some(V::literal(ty, n.get("value")))
        } else if let Some(i) = n.inner() {
            Some(self.value(i)?)
        } else {
            match self.var(name) {
                Some(Var::Value(v)) => Some(v.clone()),
                _ if !n.get("ref").is_empty() => Some(self.reference(n.get("ref"))),
                _ => None,
            }
        };
        let ty = if !ty.is_empty() {
            ty.to_string()
        } else if let Some(v) = &base {
            v.ty().to_string()
        } else {
            self.types.get(name).cloned().unwrap_or_default()
        };
        let empty = V::Text(String::new());
        let base = base.unwrap_or_else(|| V::literal(&ty, ""));
        let arg = args.get("value").unwrap_or(&empty);
        self.compute(method, &ty, base, arg, &args).map(Some)
    }

    fn compute(&self, method: &str, ty: &str, a: V, b: &V, args: &HashMap<String, V>) -> Res<V> {
        let order = || compare(&a, b, ty);
        let number = |f: f64| V::Float(f).to(if ty == "Int" { "Int" } else { "Float" });
        Ok(match method {
            "Equal" => V::Bool(order().is_eq()),
            "NotEqual" => V::Bool(order().is_ne()),
            "Greater" => V::Bool(order().is_gt()),
            "Lower" => V::Bool(order().is_lt()),
            "GreaterOrEqual" => V::Bool(order().is_ge()),
            "LowerOrEqual" => V::Bool(order().is_le()),
            "Add" => number(a.num() + b.num()),
            "Sub" => number(a.num() - b.num()),
            "Mul" => number(a.num() * b.num()),
            "Div" if b.num() == 0.0 => return broken("division by zero"),
            "Div" => number(a.num() / b.num()),
            "Round" => V::Int(a.num().round() as i64),
            "And" | "Or" if ty == "Hexa" => {
                let (x, y) = (a.hexa(), b.hexa());
                let n = |s: &str| {
                    u128::from_str_radix(s, 16)
                        .map_err(|_| End::Broken(format!("not a hex value: {s}")))
                };
                let r = if method == "And" {
                    n(&x)? & n(&y)?
                } else {
                    n(&x)? | n(&y)?
                };
                V::Hexa(format!("{r:0w$X}", w = x.len().max(y.len())))
            }
            "And" => V::Bool(a.truth() && b.truth()),
            "Or" => V::Bool(a.truth() || b.truth()),
            "FromFloat" | "FromInt" | "FromHexa" => b.clone().to(ty),
            "FromCodeText" => V::Text(self.code_text(&b.text())),
            "FromSystemVariable" => V::Text(if b.text() == "ECU_ID" {
                self.s.ecu_name.clone()
            } else {
                String::new()
            }),
            "FromAscii" => V::Hexa(hex_text(b.text().as_bytes())),
            "ToAscii" => {
                let b = hex_bytes(&a.hexa()).unwrap_or_default();
                V::Text(b.iter().map(|&x| x as char).collect())
            }
            "Concat" if ty == "Hexa" => V::Hexa(a.hexa() + &b.hexa()),
            "Concat" => V::Text(a.text() + &b.text()),
            "SubString" | "Mid" => {
                let from = args.get("index").map_or(0, V::int).max(0) as usize;
                let n = args
                    .get("length")
                    .map_or(usize::MAX, |v| usize::try_from(v.int()).unwrap_or(0));
                let s: String = a.text().chars().skip(from).take(n).collect();
                match a {
                    V::Hexa(_) => V::Hexa(s),
                    _ => V::Text(s),
                }
            }
            "IsNumber" => V::Bool(
                a.text()
                    .trim()
                    .replace(',', ".")
                    .parse::<f64>()
                    .is_ok_and(f64::is_finite),
            ),
            m => return broken(format!("{ty}.{m}")),
        })
    }

    fn screen_method(&mut self, i: usize, method: &str, args: &HashMap<String, V>) -> Res<()> {
        if method == "Open" {
            return self.open(i);
        }
        if i != self.screen {
            return Ok(());
        }
        let id = args.get("id").map_or(0, V::int);
        let at = self.buttons.iter().position(|b| b.id == id);
        match method {
            "AddStdButton" | "AddCustomButton" => {
                let b = Button {
                    id,
                    label: args.get("label").map(V::text),
                    enabled: true,
                };
                match at {
                    Some(i) => self.buttons[i] = b,
                    None => self.buttons.push(b),
                }
            }
            "RemoveButton" => self.buttons.retain(|b| b.id != id),
            "SetEnabledButton" => {
                if let Some(i) = at {
                    self.buttons[i].enabled = args.get("enabled").is_some_and(V::truth);
                }
            }
            "SetFocusButton" | "SetFocus" => {}
            m => return broken(format!("Screen.{m}")),
        }
        Ok(())
    }

    fn message(&mut self, n: &Node) -> Res<V> {
        let mut props = HashMap::new();
        for p in n.all("SetProperty") {
            props.insert(p.get("name"), self.property(p)?);
        }
        let text = |k: &str| props.get(k).map(V::text).unwrap_or_default();
        let mut buttons: Vec<i64> = ["button0", "button1", "button2"]
            .iter()
            .filter_map(|b| props.get(b).map(V::int))
            .filter(|b| *b != 0)
            .collect();
        if buttons.is_empty() {
            buttons.push(1);
        }
        let view = self.view();
        self.host.show(&view);
        match self.host.ask(&text("title"), &text("value"), &buttons) {
            Some(b) => Ok(V::Int(b)),
            None => Err(End::Closed),
        }
    }

    // ---------- the control unit ----------

    fn query_method(&mut self, name: &str, method: &str, args: &HashMap<String, V>) -> Res<()> {
        let Some(q) = self.s.queries.get(name) else {
            return broken(format!("no {name}"));
        };
        match method {
            "UpdateDataNameAndSend" => {
                let code = args.get("dataName").map(V::text).unwrap_or_default();
                for (_, d) in &q.items {
                    self.renamed.insert(d.clone(), code.clone());
                }
            }
            "Send" => {}
            m => return broken(format!("Query.{m}")),
        }
        // answered by the main loop: a script may ask again from its answer
        self.pending
            .push_back((name.to_string(), args.get("parameter").cloned()));
        if q.always && !self.active.iter().any(|a| a == name) {
            self.active.push(name.to_string());
        }
        Ok(())
    }

    fn ask(&mut self, name: &str, parameter: Option<V>) -> Res<()> {
        let s = self.s;
        let Some(q) = s.queries.get(name) else {
            return broken(format!("no {name}"));
        };
        for (kind, data) in &q.items {
            let t = match self.renamed.get(data) {
                Some(code) => target(self.ecu, kind, code),
                None => s.data.get(data).cloned(),
            };
            match t {
                None => return broken(format!("the control unit has no {kind} for {data}")),
                Some(Target::Command(c)) => self.command(name, data, &c, parameter.as_ref())?,
                Some(Target::Value(item)) => {
                    let mut replies = Replies::new();
                    for r in self.ecu.requests(std::slice::from_ref(&item), None) {
                        if let Some(a) = self.host.read(&r) {
                            replies.insert(r, a);
                        }
                    }
                    let r = self.ecu.reading(&item, &replies, None);
                    let v = match item.kind {
                        Kind::Parameter => r.number.map(V::Float),
                        _ => r.text.map(|t| V::Text(t.trim().to_string())),
                    };
                    match v {
                        Some(v) => {
                            self.data.insert(data.clone(), v.clone());
                            self.post(data, "OnValue", Some(v));
                        }
                        None => {
                            let ty = if item.kind == Kind::Parameter {
                                "Float"
                            } else {
                                "String"
                            };
                            self.data.insert(data.clone(), V::literal(ty, ""));
                            self.post(name, "OnIncoherentResponse", None);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn command(&mut self, query: &str, data: &str, name: &str, p: Option<&V>) -> Res<()> {
        let Some(c) = self.ecu.commands.get(name) else {
            return broken(format!("no {name}"));
        };
        let value = match p.map(V::hexa).filter(|h| !h.is_empty()) {
            None => None,
            Some(h) => {
                let h = if h.len() % 2 == 1 { format!("0{h}") } else { h };
                match hex_bytes(&h) {
                    Some(b) => Some(b),
                    None => return broken(format!("{}: not a value: {h}", c.code)),
                }
            }
        };
        let mut now = Replies::new();
        for r in self.ecu.plan_reads(c) {
            if let Some(a) = self.host.read(&r) {
                now.insert(r, a);
            }
        }
        let steps = match self.ecu.plan(c, value.as_deref(), &now) {
            Ok(s) => s,
            Err(e) => return broken(format!("{} {}: {e}", c.code, c.label)),
        };
        match self.host.send(c, &steps) {
            Sent::Done => {
                self.data.insert(data.to_string(), V::Int(FINISHED));
                self.post(data, "OnValue", Some(V::Int(FINISHED)));
            }
            Sent::Refused(why) => {
                self.data.insert(data.to_string(), V::Int(IMPOSSIBLE));
                let why = why.map(|b| V::Hexa(format!("{b:02X}")));
                self.post(query, "OnNack", why);
            }
            Sent::Stop => return Err(End::Closed),
        }
        Ok(())
    }
}
