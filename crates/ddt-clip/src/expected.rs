//! Expected values of the repair sheets, for the values on the screen.
//!
//! The sheets with reference values have tables such as "PR005 SUPPLY VOLTAGE /
//! engine off / 8 V < X < 18 V". The numbers PR005 and ET016 are used again by
//! other modules for something else, so the name has to fit as well. The text
//! is given as it is: whether a value is right depends on its condition, and
//! that is for the reader to judge.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;

use crate::docs::{on_threads, read_sheet, Block, BlockKind, Docs};

/// Kind of the sheets with reference values.
const REFERENCE: u16 = 102;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// name in the sheet
    pub name: String,
    pub condition: String,
    /// "8V < X < 18V"
    pub value: String,
    /// vehicles, engines and equipment it is for
    pub applies: Vec<String>,
    /// indexes in [`Docs::vehicles`]
    pub vehicles: Vec<u16>,
}

#[derive(Debug, Default)]
pub struct Expected {
    /// by number in the workshop manuals: "PR005"
    values: HashMap<String, Vec<Reference>>,
    /// numbers of the vehicles: "159"
    vehicles: Vec<String>,
}

/// "PR005 SUPPLY VOLTAGE" -> its number and its name.
fn numbered(cell: &str) -> Option<(&str, &str)> {
    let (code, name) = cell.trim().split_once(char::is_whitespace)?;
    let digits = code.strip_prefix("PR").or(code.strip_prefix("ET"))?;
    let ok = (3..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    ok.then_some((code, name.trim()))
}

fn one_line(s: &str) -> String {
    s.lines().map(str::trim).collect::<Vec<_>>().join("; ")
}

/// The rows of a sheet: number, name, condition, value.
fn rows(blocks: &[Block]) -> Vec<(String, String, String, String)> {
    let mut out = Vec::new();
    let mut unit = String::new();
    let mut width = 0;
    for b in blocks {
        match b.kind {
            BlockKind::TableHead => {
                width = b.cells.len();
                // "Voltage (V)": the unit is not repeated in the rows
                let head = b.cells.last().map_or("", String::as_str);
                unit = head
                    .split_once('(')
                    .and_then(|(_, u)| u.split_once(')'))
                    .map(|(u, _)| u.trim().to_string())
                    .unwrap_or_default();
            }
            BlockKind::TableRow if width >= 3 && b.cells.len() == width => {
                let Some((code, name)) = numbered(&b.cells[0]) else {
                    continue;
                };
                let mut value = one_line(&b.cells[width - 1]);
                if value.is_empty() {
                    continue;
                }
                if !unit.is_empty() && !value.contains(&unit) {
                    value = format!("{value} {unit}");
                }
                out.push((
                    code.to_string(),
                    name.to_string(),
                    one_line(&b.cells[width - 2]),
                    value,
                ));
            }
            _ => {}
        }
    }
    out
}

fn words(s: &str) -> HashSet<String> {
    s.to_uppercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !matches!(*w, "THE" | "OF" | "AND" | "IN" | "A"))
        .map(str::to_string)
        .collect()
}

/// The names mean the same thing: most words of the shorter one are in both.
fn alike(a: &str, b: &str) -> bool {
    let (a, b) = (words(a), words(b));
    let common = a.intersection(&b).count();
    // sides decide: "front left" is not "front right"
    let side = |w: &HashSet<String>, all: [&str; 2]| all.map(|x| w.contains(x));
    let sides = [
        ["LEFT", "RIGHT"],
        ["FRONT", "REAR"],
        ["UPSTREAM", "DOWNSTREAM"],
        ["INLET", "OUTLET"],
        ["1", "2"],
    ];
    common > 0
        && common * 3 >= a.len().min(b.len()) * 2
        && common * 5 >= a.len().max(b.len()) * 2
        && sides.iter().all(|s| {
            let (x, y) = (side(&a, *s), side(&b, *s));
            !((x[0] && y[1] && !x[1]) || (x[1] && y[0] && !x[0]))
        })
}

impl Expected {
    pub fn read(docs: &Docs) -> Self {
        let sheets: Vec<usize> = (0..docs.sheets.len())
            .filter(|i| docs.sheets[*i].kind == REFERENCE)
            .collect();
        let found: Vec<OnceLock<_>> = sheets.iter().map(|_| OnceLock::new()).collect();
        on_threads(sheets.len(), &AtomicBool::new(false), |i| {
            let Ok(text) = docs.text(sheets[i]) else {
                return;
            };
            if let Ok(b) = read_sheet(&text, &|_| String::new()) {
                let r = rows(&b);
                if !r.is_empty() {
                    let _ = found[i].set((docs.applies(sheets[i]), r));
                }
            }
        });
        let mut out: HashMap<String, Vec<Reference>> = HashMap::new();
        for (i, r) in sheets.iter().zip(found) {
            let Some((applies, rows)) = r.into_inner() else {
                continue;
            };
            for (code, name, condition, value) in rows {
                let l = out.entry(code).or_default();
                let same = l
                    .iter_mut()
                    .find(|r| r.name == name && r.condition == condition && r.value == value);
                let vehicles = &docs.sheets[*i].vehicles;
                match same {
                    Some(r) => {
                        for v in vehicles
                            .iter()
                            .filter(|v| !r.vehicles.contains(v))
                            .copied()
                            .collect::<Vec<_>>()
                        {
                            r.vehicles.push(v);
                        }
                        for a in &applies {
                            if !r.applies.contains(a) {
                                r.applies.push(a.clone());
                            }
                        }
                    }
                    None => l.push(Reference {
                        name,
                        condition,
                        value,
                        applies: applies.clone(),
                        vehicles: vehicles.clone(),
                    }),
                }
            }
        }
        Self {
            values: out,
            vehicles: docs.vehicles.iter().map(|v| v.number.clone()).collect(),
        }
    }

    /// What the sheets expect of a value with this number and English name,
    /// those of the given vehicle ("159") if there are any.
    pub fn get(&self, code: &str, name: &str, vehicle: Option<&str>) -> Vec<&Reference> {
        let vehicle = self
            .vehicles
            .iter()
            .position(|v| Some(v.as_str()) == vehicle);
        let all: Vec<&Reference> = self
            .values
            .get(code)
            .into_iter()
            .flatten()
            .filter(|r| alike(&r.name, name))
            .collect();
        let mine: Vec<&Reference> = all
            .iter()
            .filter(|r| vehicle.is_some_and(|v| r.vehicles.iter().any(|x| usize::from(*x) == v)))
            .copied()
            .collect();
        if mine.is_empty() {
            all
        } else {
            mine
        }
    }

    pub fn len(&self) -> usize {
        self.values.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}
