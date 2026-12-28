//! Writing the VIN. The data has it as a guided procedure, but the procedure
//! only names the parts: which identification shows the present VIN and which
//! hidden command writes the new one. With them it is a plain command.

use roxmltree::Document;

use crate::command::vin_crc;
use crate::db::{all, ClipDb};
use crate::decode_text;
use crate::ecu::{Command, Ecu, Input, Item, Kind};
use crate::eval::Replies;

/// What the procedure says about writing the VIN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VinWrite {
    /// the identification with the present VIN
    pub now: Option<Item>,
    /// the check sum belongs to it, unless the length of the value says
    /// something else
    pub crc: bool,
}

/// The names in a procedure file.
struct Parts {
    write: String,
    read: String,
    crc: bool,
}

/// Values of `<ScmParam name=".." value=".."/>`.
fn parts(text: &str, write: &str, read: &str, crc: impl Fn(Option<&str>) -> bool) -> Option<Parts> {
    let doc = Document::parse(text).ok()?;
    let get = |name: &str| {
        all(doc.root_element(), "ScmParam")
            .find(|n| n.attribute("name") == Some(name))
            .and_then(|n| n.attribute("value"))
            .map(str::trim)
    };
    Some(Parts {
        write: get(write)?.to_string(),
        read: get(read).unwrap_or("").to_string(),
        crc: crc(get("CRC")),
    })
}

fn find(db: &ClipDb, scenario: &str) -> Option<Parts> {
    let s = scenario.to_lowercase();
    let read = |f: &str| db.scenario_file(f).ok().map(|b| decode_text(&b));
    if let Some(file) = s.strip_prefix("scm:scen_ecri_codevin") {
        // two kinds: the older one always writes the check sum
        let newer = file.starts_with("uds");
        let text = read(file.split_once('#')?.1)?;
        return parts(&text, "ConfigurationName", "identVIN", |c| {
            !newer || c == Some("1")
        });
    }
    let name = "configuration du code vin";
    let (_, rest) = s.split_once("scen=")?;
    let (scen, ecu) = rest.split_once("&ecu=")?;
    if !s.starts_with("scenengine:") || scen != name {
        return None;
    }
    let text = read(&format!("ecudata/{name}_ecu_{ecu}.xml"))?;
    parts(&text, "pdd_VP-4-41", "pdd_ID-4-8", |_| true)
}

/// Turn the procedures that write the VIN into plain commands. One that
/// cannot be resolved stays a procedure, which is never sent.
pub(crate) fn resolve(db: &ClipDb, e: &mut Ecu) {
    let mut out: Vec<(String, Command)> = Vec::new();
    for (name, c) in e.commands.iter().filter(|(_, c)| !c.scenario.is_empty()) {
        let Some(p) = find(db, &c.scenario) else {
            continue;
        };
        let target = e
            .commands
            .values()
            .find(|t| t.code.eq_ignore_ascii_case(&p.write));
        let Some(target) = target.filter(|t| !t.services.is_empty()) else {
            continue;
        };
        let now = e
            .values
            .values()
            .find(|q| q.kind == Kind::Ident && q.code.eq_ignore_ascii_case(&p.read))
            .map(|q| Item {
                kind: q.kind,
                name: q.name.clone(),
            });
        let mut new = c.clone();
        new.scenario.clear();
        new.input = Input::Free;
        new.services.clone_from(&target.services);
        new.statuses.clone_from(&target.statuses);
        if new.before.is_empty() {
            new.before.clone_from(&target.before);
        }
        if new.after.is_empty() {
            new.after.clone_from(&target.after);
        }
        new.shows = now.iter().cloned().collect();
        new.vin = Some(VinWrite { now, crc: p.crc });
        out.push((name.clone(), new));
    }
    e.commands.extend(out);
}

/// The present VIN of the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VinNow {
    pub text: String,
    /// The check sum stored after it is the one this program would write.
    /// None: there is none, or the VIN is not a real one.
    pub crc_ok: Option<bool>,
}

fn is_vin(b: &[u8]) -> bool {
    b.len() == 17
        && b.iter()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase() && !b"IOQ".contains(b))
}

impl Ecu {
    /// The VIN in the module, from the replies to [`Ecu::plan_reads`].
    pub fn vin_now(&self, c: &Command, replies: &Replies) -> Option<VinNow> {
        let item = c.vin.as_ref()?.now.as_ref()?;
        let text = self.reading(item, replies, None).text?.trim().to_string();
        let crc_ok = is_vin(text.as_bytes())
            .then(|| {
                self.requests(std::slice::from_ref(item), None)
                    .iter()
                    .filter_map(|q| replies.get(q))
                    .find_map(|r| {
                        let at = r.windows(17).position(|w| w == text.as_bytes())?;
                        let rest = r.get(at + 17..at + 19)?;
                        // filling after the VIN is no check sum
                        let empty = rest.iter().all(|b| *b == rest[0])
                            && matches!(rest[0], 0x00 | 0x20 | 0x55 | 0xAA | 0xFF);
                        (!empty).then(|| rest == vin_crc(text.as_bytes()).to_le_bytes())
                    })
            })
            .flatten();
        Some(VinNow { text, crc_ok })
    }
}
