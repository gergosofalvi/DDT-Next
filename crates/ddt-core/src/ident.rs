//! ECU identification (port of `ecu_ident.py`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    Can,
    Kwp2000,
    Iso8,
    /// Entries with an empty protocol in the database are DoIP ECUs.
    Doip,
    Unknown,
}

impl Protocol {
    pub fn from_db(p: &str) -> Self {
        let u = p.to_uppercase();
        if u.contains("CAN") {
            Protocol::Can
        } else if u.contains("KWP") {
            Protocol::Kwp2000
        } else if u.contains("ISO8") {
            Protocol::Iso8
        } else if u.contains("UNKNOWN") {
            Protocol::Doip
        } else {
            Protocol::Unknown
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EcuIdent {
    pub diagversion: String,
    pub supplier: String,
    pub soft: String,
    pub version: String,
    pub name: String,
    pub group: String,
    pub href: String,
    pub protocol: Protocol,
    pub projects: Vec<String>,
    pub addr: String,
    pub zipped: bool,
}

fn norm(s: &str, ignore_case: bool) -> String {
    let t = s.trim();
    if ignore_case {
        t.to_lowercase()
    } else {
        t.to_string()
    }
}

fn prefix_of(full: &str, prefix: &str) -> bool {
    // Python: prefix != full[:len(prefix)]  (character based)
    let n = prefix.chars().count();
    full.chars().take(n).eq(prefix.chars())
}

fn hex_eq(a: &str, b: &str) -> bool {
    match (
        u64::from_str_radix(a.trim(), 16),
        u64::from_str_radix(b.trim(), 16),
    ) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

impl EcuIdent {
    pub fn hash(&self) -> String {
        format!(
            "{}{}{}{}",
            self.diagversion, self.supplier, self.soft, self.version
        )
    }

    /// Exact match against an identification read from the ECU (Python `checkWith`).
    /// The stored fields may be prefixes of the values the ECU reports.
    pub fn check_with(
        &self,
        diagversion: &str,
        supplier: &str,
        soft: &str,
        version: &str,
        ignore_case: bool,
    ) -> bool {
        if self.diagversion.is_empty() || !hex_eq(&self.diagversion, diagversion) {
            return false;
        }
        prefix_of(
            &norm(supplier, ignore_case),
            &norm(&self.supplier, ignore_case),
        ) && prefix_of(&norm(soft, ignore_case), &norm(&self.soft, ignore_case))
            && prefix_of(
                &norm(version, ignore_case),
                &norm(&self.version, ignore_case),
            )
    }

    /// Minimal match: supplier and soft only (Python `checkApproximate`).
    pub fn check_approximate(&self, supplier: &str, soft: &str, ignore_case: bool) -> bool {
        !self.diagversion.is_empty()
            && norm(&self.supplier, ignore_case) == norm(supplier, ignore_case)
            && norm(&self.soft, ignore_case) == norm(soft, ignore_case)
    }
}
