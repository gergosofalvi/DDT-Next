//! Vehicle catalogue (a trimmed `resources/projects.json`): vehicle names,
//! project codes, and ECU group names per diagnostic address.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Vehicle {
    /// shown in the vehicle picker (the code, unless the user supplies names)
    pub name: String,
    /// Project code used in db.json `projects`, e.g. "X61".
    pub code: String,
}

/// First words in `projects.json` that are not a brand: factory test and
/// training entries.
const NOT_A_BRAND: [&str; 3] = ["contrôle", "controle", "ddt_training"];

impl Vehicle {
    /// The brand, which is the first word of a name like "Brand Model [X1]".
    /// None when the vehicle has no name, or a name without a brand.
    pub fn brand(&self) -> Option<&str> {
        let (brand, model) = self.name.split_once(' ')?;
        let known = !model.starts_with('[')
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
}

/// Is this a project code? The database also has placeholders like "#TEXT".
pub fn is_project_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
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
    /// The built-in catalogue has codes only.
    pub fn apply_names(&mut self, bytes: &[u8]) -> usize {
        let other = Self::from_projects_json(bytes)
            .ok()
            .filter(|c| !c.vehicles.is_empty())
            .or_else(|| Self::from_json(bytes).ok());
        let Some(other) = other else { return 0 };
        let mut n = 0;
        for v in &mut self.vehicles {
            if let Some(o) = other.vehicles.iter().find(|o| o.code == v.code) {
                if o.name != v.code {
                    v.name = o.name.clone();
                    n += 1;
                }
            }
        }
        n
    }

    /// Sort the vehicles by name. Names from `projects.json` start with the
    /// project code ("[X1] - Model"), which would sort by code: the code is
    /// moved behind the name ("Model [X1]").
    pub fn sort_by_name(&mut self) {
        for v in &mut self.vehicles {
            let moved = v
                .name
                .strip_prefix('[')
                .and_then(|r| r.split_once("] - "))
                .map(|(code, name)| format!("{} [{code}]", name.trim()));
            if let Some(name) = moved {
                v.name = name;
            }
        }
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

    #[test]
    fn names_come_only_from_a_names_list() {
        let mut c = VehicleCatalog::from_json(
            br#"{"vehicles":[{"code":"X1","name":"X1"},{"code":"X2","name":"X2"}],"groups":{}}"#,
        )
        .unwrap();
        assert_eq!(c.vehicles[0].name, "X1");
        let n = c.apply_names(br#"{"vehicles":[{"code":"X1","name":"[X1] - Model One"}]}"#);
        assert_eq!(n, 1);
        assert_eq!(c.vehicles[0].name, "[X1] - Model One");
        assert_eq!(c.vehicles[1].name, "X2");
    }

    #[test]
    fn vehicles_are_sorted_by_name() {
        let mut c = VehicleCatalog::from_json(
            br#"{"vehicles":[{"code":"A1","name":"[A1] - Zeta"},{"code":"X9","name":"X9"},
                {"code":"B2","name":"[B2] - alpha"},{"code":"C3","name":"[C3] - Beta 2"}]}"#,
        )
        .unwrap();
        c.sort_by_name();
        let names: Vec<&str> = c.vehicles.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["alpha [B2]", "Beta 2 [C3]", "X9", "Zeta [A1]"]);
    }

    #[test]
    fn vehicles_are_grouped_by_brand() {
        let mut c = VehicleCatalog::from_json(
            br#"{"vehicles":[{"code":"A1","name":"[A1] - Zeta One"},{"code":"X9","name":"X9"},
                {"code":"B2","name":"[B2] - Acme Van / Bus"},{"code":"C3","name":"[C3] - Acme Two"},
                {"code":"D4","name":"[D4] - Ddt_Training Bench"},{"code":"E5","name":"[E5] - Solo"}]}"#,
        )
        .unwrap();
        c.sort_by_name();
        assert_eq!(
            c.brands(),
            [(Some("Acme"), 2), (Some("Zeta"), 1), (None, 3)]
        );
        let models: Vec<&str> = c.vehicles.iter().map(Vehicle::model).collect();
        assert_eq!(
            models,
            [
                "Two [C3]",
                "Van / Bus [B2]",
                "Ddt_Training Bench [D4]",
                "Solo [E5]",
                "X9",
                "One [A1]"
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
