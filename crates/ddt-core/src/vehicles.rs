//! Vehicle catalogue (a trimmed `resources/projects.json`): vehicle names,
//! project codes, and ECU group names per diagnostic address.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Vehicle {
    /// shown in the vehicle picker (the code when no list names it)
    pub name: String,
    /// Project code used in db.json `projects`, e.g. "X61".
    pub code: String,
}

/// First words in `projects.json` that are not a brand: factory test and
/// training entries.
const NOT_A_BRAND: [&str; 4] = ["contrôle", "controle", "ddt_training", "partners"];

impl Vehicle {
    /// The brand, which is the first word of a name like "Brand Model".
    /// None when the vehicle has no name, or a name without a brand.
    pub fn brand(&self) -> Option<&str> {
        let (brand, model) = self.name.split_once(' ')?;
        let known = !model.trim().is_empty()
            && brand.chars().any(char::is_alphabetic)
            && !NOT_A_BRAND.contains(&brand.to_lowercase().as_str());
        known.then_some(brand)
    }

    /// The name without the brand.
    pub fn model(&self) -> &str {
        match self.brand() {
            Some(b) => self.name[b.len()..].trim_start(),
            None => &self.name,
        }
    }

    /// Name and project code as shown to the user: "Brand Model / X1", or only
    /// the code when the vehicle has no name.
    pub fn label(&self) -> String {
        self.with_code(&self.name)
    }

    /// Like `label`, without the brand: "Model / X1".
    pub fn model_label(&self) -> String {
        self.with_code(self.model())
    }

    fn with_code(&self, name: &str) -> String {
        if self.model().eq_ignore_ascii_case(&self.code) {
            // "Brand X1" says the code already
            name.to_string()
        } else {
            format!("{name} / {}", self.code)
        }
    }

    /// Does the vehicle fit a search? Every word has to be found, in the name
    /// or in the code, in any order. Case, accents and punctuation do not
    /// matter, "Model 5" finds "Model V" and the other way round.
    pub fn matches(&self, query: &str) -> bool {
        let query = fold(query);
        let wanted: Vec<&str> = words(&query).collect();
        let name = fold(&self.name);
        let code = fold(&self.code);
        // written together: "model5"
        let joined = |s: &str, numbers: bool| -> String {
            words(s)
                .map(|w| if numbers { roman_to_digit(w) } else { w })
                .collect()
        };
        let one_word = joined(&query, false);
        if joined(&name, false).contains(&one_word) || joined(&name, true).contains(&one_word) {
            return true;
        }
        wanted.iter().all(|w| {
            let number = roman_to_digit(w);
            // next to other words a single character is a generation, not any
            // digit of a code
            if wanted.len() > 1 && number.chars().count() == 1 {
                return words(&name).any(|n| n.starts_with(w) || roman_to_digit(n) == number);
            }
            name.contains(w)
                || code.contains(w)
                || words(&name).any(|n| roman_to_digit(n) == number)
                || is_body_code(w, &code)
        })
    }
}

/// Lower case without accents, for searching.
fn fold(s: &str) -> String {
    use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};
    s.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// Generations are written "V" or "5".
fn roman_to_digit(word: &str) -> &str {
    match word {
        "ii" => "2",
        "iii" => "3",
        "iv" => "4",
        "v" => "5",
        "vi" => "6",
        "vii" => "7",
        "viii" => "8",
        _ => word,
    }
}

/// The type code in the car's papers has the body style as its first letter,
/// project codes have an X there: "BJA" is project "XJA".
fn is_body_code(word: &str, code: &str) -> bool {
    word.len() == 3
        && word.bytes().all(|b| b.is_ascii_alphabetic())
        && code
            .strip_prefix('x')
            .and_then(|c| c.strip_prefix(&word[1..]))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("ph"))
}

/// Is this a project code? The database also has placeholders like "#TEXT".
pub fn is_project_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Names in `projects.json` start with the project code ("[X1] - Model"),
/// other lists may have it at the end ("Model [X1]"). The code is kept apart.
/// Empty when there is nothing but the code.
fn name_without_code<'a>(name: &'a str, code: &str) -> &'a str {
    let name = name.trim();
    let is_code = |c: &str| c.trim().eq_ignore_ascii_case(code);
    let name = name
        .strip_prefix('[')
        .and_then(|r| r.split_once(']'))
        .filter(|(c, _)| is_code(c))
        .map_or(name, |(_, rest)| {
            rest.trim_start().trim_start_matches('-').trim_start()
        });
    let name = name
        .strip_suffix(']')
        .and_then(|r| r.rsplit_once('['))
        .filter(|(_, c)| is_code(c))
        .map_or(name, |(rest, _)| rest.trim_end());
    if is_code(name) {
        ""
    } else {
        name
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct VehicleCatalog {
    #[serde(default)]
    pub vehicles: Vec<Vehicle>,
    /// address -> (short group name, long name)
    #[serde(default)]
    pub groups: BTreeMap<String, (String, String)>,
    /// Diagnostic address -> CAN id the tester sends to (11-bit, Python `dnat`).
    #[serde(default)]
    pub dnat: BTreeMap<String, String>,
    /// Diagnostic address -> CAN id the ECU answers on (Python `snat`).
    #[serde(default)]
    pub snat: BTreeMap<String, String>,
    /// 29-bit variants (Python `dnat_ext` / `snat_ext`).
    #[serde(default)]
    pub dnat_ext: BTreeMap<String, String>,
    #[serde(default)]
    pub snat_ext: BTreeMap<String, String>,
}

impl VehicleCatalog {
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Build the trimmed catalogue from the original DDT4All `projects.json`.
    pub fn from_projects_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct P {
            code: String,
            #[serde(default)]
            addressing: BTreeMap<String, (String, String)>,
            #[serde(default)]
            dnat: BTreeMap<String, String>,
            #[serde(default)]
            snat: BTreeMap<String, String>,
            #[serde(default)]
            dnat_ext: BTreeMap<String, String>,
            #[serde(default)]
            snat_ext: BTreeMap<String, String>,
        }
        #[derive(Deserialize)]
        struct Root {
            projects: crate::layout::Ordered<P>,
        }
        let root: Root = serde_json::from_slice(bytes)?;
        let mut cat = VehicleCatalog::default();
        for (name, p) in root.projects.0 {
            if p.code == "ALL" {
                cat.groups = p.addressing;
                cat.dnat = p.dnat;
                cat.snat = p.snat;
                cat.dnat_ext = p.dnat_ext;
                cat.snat_ext = p.snat_ext;
                continue;
            }
            cat.vehicles.push(Vehicle { name, code: p.code });
        }
        Ok(cat)
    }

    /// Vehicle names from the user's own data (a `projects.json` from
    /// DDT4All, or a `vehicles.json` like ours), matched by project code.
    /// A vehicle that has a name
    /// already keeps it. Returns the number of vehicles named by this list.
    pub fn apply_names(&mut self, bytes: &[u8]) -> usize {
        // some editors on Windows put a byte order mark at the start
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let other = Self::from_projects_json(bytes)
            .ok()
            .filter(|c| !c.vehicles.is_empty())
            .or_else(|| Self::from_json(bytes).ok());
        let Some(other) = other else { return 0 };
        let mut n = 0;
        for v in self.vehicles.iter_mut().filter(|v| v.name == v.code) {
            let named = other
                .vehicles
                .iter()
                .find(|o| o.code.trim().eq_ignore_ascii_case(&v.code))
                .map(|o| name_without_code(&o.name, &v.code))
                .filter(|name| !name.is_empty());
            if let Some(name) = named {
                v.name = name.to_string();
                n += 1;
            }
        }
        n
    }

    /// Sort the vehicles by name.
    pub fn sort_by_name(&mut self) {
        self.vehicles
            .sort_by_cached_key(|v| (v.name.to_lowercase(), v.code.clone()));
    }

    /// The brands in the list with the number of their vehicles, by name.
    /// Vehicles without a known brand are counted under None, at the end.
    pub fn brands(&self) -> Vec<(Option<&str>, usize)> {
        let mut found: BTreeMap<(bool, String), (Option<&str>, usize)> = BTreeMap::new();
        for v in &self.vehicles {
            let brand = v.brand();
            let key = (brand.is_none(), brand.unwrap_or_default().to_lowercase());
            found.entry(key).or_insert((brand, 0)).1 += 1;
        }
        found.into_values().collect()
    }

    pub fn group_name(&self, addr: &str) -> Option<&str> {
        self.groups.get(addr).map(|(s, _)| s.as_str())
    }

    /// CAN ids (tx, rx) for a diagnostic address, 11-bit first (Python `set_can_addr`).
    pub fn can_ids(&self, addr: &str) -> Option<(String, String)> {
        let a = addr.to_uppercase();
        if let (Some(t), Some(r)) = (self.dnat.get(&a), self.snat.get(&a)) {
            return Some((t.clone(), r.clone()));
        }
        if let (Some(t), Some(r)) = (self.dnat_ext.get(&a), self.snat_ext.get(&a)) {
            return Some((t.clone(), r.clone()));
        }
        None
    }

    /// Diagnostic address for a tester CAN id (Python `get_can_addr` / `_ext`).
    pub fn addr_for_tx(&self, tx: &str) -> Option<String> {
        let up = tx.to_uppercase();
        let map = if up.len() == 8 {
            &self.dnat_ext
        } else {
            &self.dnat
        };
        map.iter()
            .find(|(_, v)| v.to_uppercase() == up)
            .map(|(k, _)| k.clone())
    }

    pub fn group_long_name(&self, addr: &str) -> Option<&str> {
        self.groups.get(addr).map(|(_, l)| l.as_str())
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    /// A catalogue as the app makes it: codes from the database, names from a list.
    fn named(list: &[(&str, &str)]) -> VehicleCatalog {
        let mut c = VehicleCatalog {
            vehicles: list
                .iter()
                .map(|(code, _)| Vehicle {
                    name: code.to_string(),
                    code: code.to_string(),
                })
                .collect(),
            ..Default::default()
        };
        let projects: serde_json::Map<String, serde_json::Value> = list
            .iter()
            .map(|(code, name)| (name.to_string(), serde_json::json!({ "code": code })))
            .collect();
        let json = serde_json::json!({ "projects": projects }).to_string();
        c.apply_names(json.as_bytes());
        c.sort_by_name();
        c
    }

    fn found(c: &VehicleCatalog, q: &str) -> Vec<String> {
        c.vehicles
            .iter()
            .filter(|v| v.matches(q))
            .map(Vehicle::label)
            .collect()
    }

    #[test]
    fn names_come_only_from_a_names_list() {
        let mut c = named(&[("X1", "X1"), ("X2", "X2")]);
        assert_eq!(c.vehicles[0].label(), "X1");
        // byte order mark, code in lower case
        let n = c.apply_names(
            b"\xEF\xBB\xBF{\"vehicles\":[{\"code\":\"x1\",\"name\":\"[x1] - Acme One\"}]}",
        );
        assert_eq!(n, 1);
        assert_eq!(c.vehicles[0].label(), "Acme One / X1");
        assert_eq!(c.vehicles[0].model_label(), "One / X1");
        assert_eq!(c.vehicles[1].label(), "X2");
        // a second list only fills the gaps
        let n = c.apply_names(
            br#"{"vehicles":[{"code":"X1","name":"Other"},{"code":"X2","name":"Acme Two [X2]"}]}"#,
        );
        assert_eq!(n, 1);
        assert_eq!(c.vehicles[0].name, "Acme One");
        assert_eq!(c.vehicles[1].name, "Acme Two");
        assert_eq!(c.apply_names(b"not json"), 0);
    }

    #[test]
    fn search_finds_names_and_codes() {
        let c = named(&[
            ("XJA", "[XJA] - Acme Cl\u{e9}o V"),
            ("XJAPH2", "[XJAPH2] - Acme Cl\u{e9}o V Ph2"),
            ("X85", "[X85] - Acme Cl\u{e9}o III"),
            ("X1310", "[X1310] - Zeta Dust/Er II"),
            ("X9", "X9"),
        ]);
        let v5 = ["Acme Cléo V / XJA", "Acme Cléo V Ph2 / XJAPH2"];
        for q in [
            "cléo 5",
            "CLEO V",
            " cleo  5 ",
            "5 cleo",
            "cleo5",
            "cle\u{301}o v",
            "xja",
            "bja",
            "cleo xja",
            "Cléo V / XJA",
            "acme cleo 5",
        ] {
            let hits = found(&c, q);
            assert!(hits.contains(&v5[0].to_string()), "{q}: {hits:?}");
            assert!(!hits.iter().any(|h| h.contains("X85")), "{q}: {hits:?}");
        }
        assert_eq!(found(&c, "cleo 5"), v5);
        assert_eq!(found(&c, "cleo 3"), ["Acme Cléo III / X85"]);
        assert_eq!(found(&c, "cleo ph2"), [v5[1]]);
        assert_eq!(found(&c, "1310"), ["Zeta Dust/Er II / X1310"]);
        assert_eq!(found(&c, "duster 2"), ["Zeta Dust/Er II / X1310"]);
        assert_eq!(found(&c, "dust er 2"), ["Zeta Dust/Er II / X1310"]);
        assert_eq!(found(&c, "x9"), ["X9"]);
        assert_eq!(found(&c, "").len(), 5);
        assert!(found(&c, "nothing").is_empty());
    }

    #[test]
    fn vehicles_are_sorted_by_name() {
        let c = named(&[
            ("A1", "[A1] - Zeta"),
            ("X9", "X9"),
            ("B2", "[B2] - alpha"),
            ("C3", "[C3] - Beta 2"),
        ]);
        let names: Vec<String> = c.vehicles.iter().map(Vehicle::label).collect();
        assert_eq!(names, ["alpha / B2", "Beta 2 / C3", "X9", "Zeta / A1"]);
    }

    #[test]
    fn vehicles_are_grouped_by_brand() {
        let c = named(&[
            ("A1", "[A1] - Zeta One"),
            ("X9", "X9"),
            ("B2", "[B2] - Acme Van / Bus"),
            ("C3", "[C3] - Acme Two"),
            ("D4", "[D4] - Ddt_Training Bench"),
            ("E5", "[E5] - Solo"),
            ("F6", "[F6] - Zeta F6"),
        ]);
        assert_eq!(
            c.brands(),
            [(Some("Acme"), 2), (Some("Zeta"), 2), (None, 3)]
        );
        let models: Vec<String> = c.vehicles.iter().map(Vehicle::model_label).collect();
        assert_eq!(
            models,
            [
                "Two / C3",
                "Van / Bus / B2",
                "Ddt_Training Bench / D4",
                "Solo / E5",
                "X9",
                "F6",
                "One / A1"
            ]
        );
    }

    #[test]
    fn placeholders_are_not_project_codes() {
        assert!(is_project_code("X79PH2"));
        assert!(is_project_code("XCOP_C1A"));
        assert!(!is_project_code("#TEXT"));
        assert!(!is_project_code(""));
    }
}
