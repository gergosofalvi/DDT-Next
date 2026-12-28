//! Guided procedures that are a form: a few lists to choose from, each one
//! some bits of a stored value. The data names the present value, the bits
//! and the command that writes the whole value back.

use roxmltree::{Document, Node};

use crate::command::{PlanError, Step};
use crate::db::{ClipDb, Texts};
use crate::decode_text;
use crate::ecu::{Command, Ecu, Item, Kind};
use crate::eval::{cut, Replies};

/// One list of the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    /// byte of the value, from 0
    byte: usize,
    mask: u8,
    /// text, bits
    pub choices: Vec<(String, u8)>,
    /// which of the values it belongs to
    write: usize,
}

/// A stored value: how it is read and what writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Write {
    now: Item,
    command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub fields: Vec<Field>,
    writes: Vec<Write>,
}

fn sets<'a, 'i>(n: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(|c| c.has_tag_name("ScmSet"))
}

fn params<'a, 'i: 'a>(n: Node<'a, 'i>) -> impl Iterator<Item = (&'a str, &'a str)> {
    n.children()
        .filter(|c| c.has_tag_name("ScmParam"))
        .filter_map(|p| Some((p.attribute("name")?.trim(), p.attribute("value")?.trim())))
}

fn param<'a, 'i: 'a>(n: Node<'a, 'i>, name: &str) -> Option<&'a str> {
    params(n)
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|p| p.1)
}

fn set<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    sets(n).find(|s| {
        s.attribute("name")
            .is_some_and(|a| a.eq_ignore_ascii_case(name))
    })
}

/// "0101" as bits.
fn bits(s: &str) -> Option<u8> {
    (s.len() == 8).then(|| u8::from_str_radix(s, 2).ok())?
}

fn by_code<'a>(e: &'a Ecu, kinds: &[Kind], code: &str) -> Option<&'a crate::ecu::Quantity> {
    e.values
        .values()
        .find(|q| kinds.contains(&q.kind) && q.code.eq_ignore_ascii_case(code))
}

/// `Err`: why the form cannot be used.
fn read(e: &Ecu, texts: &Texts, xml: &str) -> Result<Form, String> {
    let doc = Document::parse(xml).map_err(|x| x.to_string())?;
    let root = doc.root_element();
    let screens = set(root, "Screens").ok_or("no screens")?;
    let commands = set(root, "Commands").ok_or("no commands")?;
    let mut form = Form {
        fields: Vec::new(),
        writes: Vec::new(),
    };
    for (command, list) in params(commands) {
        let mut parts = list.split(',').map(str::trim).filter(|p| !p.is_empty());
        let now = parts.next().ok_or("a command without a value")?;
        let now = by_code(e, &[Kind::Ident], now).ok_or_else(|| format!("{now} is missing"))?;
        let now = Item {
            kind: now.kind,
            name: now.name.clone(),
        };
        let (place, len) = whole_field(e, &now).ok_or("the value is not whole bytes")?;
        if !e
            .commands
            .values()
            .any(|c| c.code.eq_ignore_ascii_case(command) && !c.services.is_empty())
        {
            return Err(format!("{command} is missing"));
        }
        for name in parts {
            // "ComboBox2.1": the first list of the second screen
            let (screen, nr) = name
                .strip_prefix("ComboBox")
                .and_then(|n| n.split_once('.'))
                .ok_or_else(|| format!("unknown field {name}"))?;
            let combo = set(screens, &format!("Screenx.{screen}"))
                .and_then(|s| set(s, &format!("ComboBox{nr}")))
                .ok_or_else(|| format!("{name} is missing"))?;
            let msk = param(combo, "msk").ok_or_else(|| format!("{name} has no bits"))?;
            let (byte, mask) = msk
                .split_once(',')
                .and_then(|(b, m)| Some((b.trim().parse::<usize>().ok()?, bits(m.trim())?)))
                .filter(|(b, m)| (1..=len).contains(b) && *m != 0)
                .ok_or_else(|| format!("{name}: unknown bits {msk:?}"))?;
            let byte = byte - 1;
            // the bits have to be the ones the shown value is computed from
            let state = param(combo, "defaultStateRef").unwrap_or("");
            if let Some(q) = by_code(e, &[Kind::State, Kind::Parameter], state) {
                let item = Item {
                    kind: q.kind,
                    name: q.name.clone(),
                };
                let there = e.fields(&item, None);
                let own = e.fields(&now, None);
                let fits = there.iter().all(|(r, _, p, m)| {
                    let first = p.byte * 8 + p.bit;
                    own.iter().any(|o| o.0 == *r)
                        && (first..first + m.bits)
                            .all(|b| b / 8 == place + byte && mask >> (7 - b % 8) & 1 == 1)
                });
                if !fits {
                    return Err(format!("{name}: {state} is stored somewhere else"));
                }
            }
            let items = set(combo, "items").ok_or_else(|| format!("{name} has no choices"))?;
            let mut choices = Vec::new();
            for (text, b) in params(items) {
                let b = bits(b)
                    .filter(|b| b & !mask == 0)
                    .ok_or_else(|| format!("{name}: bad choice {b:?}"))?;
                choices.push((texts.get(text, text), b));
            }
            if choices.is_empty() {
                return Err(format!("{name} has no choices"));
            }
            let label = param(combo, "labelCodeText").unwrap_or("");
            form.fields.push(Field {
                label: texts.get(label, label),
                byte,
                mask,
                choices,
                write: form.writes.len(),
            });
        }
        form.writes.push(Write {
            now,
            command: command.to_string(),
        });
    }
    if form.fields.is_empty() {
        return Err("no fields".into());
    }
    Ok(form)
}

/// First byte in the reply and length of a value of whole bytes.
fn whole_field(e: &Ecu, item: &Item) -> Option<(usize, usize)> {
    match e.fields(item, None).as_slice() {
        [(_, _, p, m)] if p.bit == 0 && m.bits > 0 && m.bits % 8 == 0 && !m.little => {
            Some((p.byte, m.bits / 8))
        }
        _ => None,
    }
}

/// Turn the procedures that are a form into commands with fields. One that
/// does not fit stays a procedure, with the reason.
pub(crate) fn resolve(db: &ClipDb, texts: &Texts, e: &mut Ecu) {
    let mut out: Vec<(String, Result<Form, String>)> = Vec::new();
    for (name, c) in &e.commands {
        let s = c.scenario.to_lowercase();
        let Some(file) = s
            .strip_prefix("scm:scen_ecri_generique2#")
            .map(|f| f.split('?').next().unwrap_or(f))
        else {
            continue;
        };
        let form = db
            .scenario_file(file)
            .map_err(|e| e.to_string())
            .and_then(|b| read(e, texts, &decode_text(&b)));
        out.push((name.clone(), form));
    }
    for (name, form) in out {
        let Some(c) = e.commands.get_mut(&name) else {
            continue;
        };
        match form {
            Ok(f) => {
                c.scenario.clear();
                c.shows = f.writes.iter().map(|w| w.now.clone()).collect();
                c.form = Some(f);
            }
            Err(why) => c.why_not = why,
        }
    }
}

impl Ecu {
    /// The value of a write now.
    fn form_value(&self, w: &Write, replies: &Replies) -> Option<Vec<u8>> {
        let f = self.fields(&w.now, None);
        let (q, _, p, m) = f.first()?;
        cut(m, p, replies.get(q)?)
    }

    /// The present choice of every field; None when it could not be read or
    /// is not one of the choices.
    pub fn form_now(&self, form: &Form, replies: &Replies) -> Vec<Option<usize>> {
        form.fields
            .iter()
            .map(|f| {
                let v = self.form_value(form.writes.get(f.write)?, replies)?;
                let b = v.get(f.byte)? & f.mask;
                f.choices.iter().position(|c| c.1 == b)
            })
            .collect()
    }

    /// Everything that would be sent for the picked choices. Values without a
    /// change are not written; all other bits stay as they are.
    pub fn plan_form(
        &self,
        c: &Command,
        picks: &[Option<usize>],
        replies: &Replies,
    ) -> Result<Vec<Step>, PlanError> {
        let form = c.form.as_ref().ok_or(PlanError::Nothing)?;
        let mut out = Vec::new();
        for (i, w) in form.writes.iter().enumerate() {
            let picked: Vec<_> = form
                .fields
                .iter()
                .zip(picks)
                .filter(|(f, _)| f.write == i)
                .filter_map(|(f, p)| Some((f, f.choices.get((*p)?)?.1)))
                .collect();
            if picked.is_empty() {
                continue;
            }
            let old = self.form_value(w, replies).ok_or(PlanError::NoCurrent)?;
            let mut new = old.clone();
            for (f, bits) in picked {
                let b = new.get_mut(f.byte).ok_or(PlanError::NoCurrent)?;
                *b = *b & !f.mask | bits;
            }
            if new == old {
                continue;
            }
            let write = self
                .commands
                .values()
                .find(|x| x.code.eq_ignore_ascii_case(&w.command))
                .ok_or(PlanError::Nothing)?;
            // without a length in the data the reply has to end with the value
            if self.input_len(write).is_none() {
                let f = self.fields(&w.now, None);
                let whole = f.first().is_some_and(|(q, _, p, _)| {
                    replies
                        .get(q)
                        .is_some_and(|r| r.len() == p.byte + old.len())
                });
                if !whole {
                    return Err(PlanError::NoCurrent);
                }
            }
            out.extend(self.steps(write, Some(&new), None)?);
        }
        if out.is_empty() {
            return Err(PlanError::NoValue);
        }
        Ok(out)
    }
}
