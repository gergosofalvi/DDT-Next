//! Translations. The Slint UI uses `@tr(...)`; Rust-side strings use [`tr`].
//! Both read the same gettext catalogues in `lang/<code>/LC_MESSAGES/ddt-app.po`.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

/// (code, native name). Same languages as DDT4All; the order matches the UI combo box.
pub const LANGUAGES: [(&str, &str); 16] = [
    ("en", "English"),
    ("hu", "Magyar"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("pt", "Português"),
    ("ro", "Română"),
    ("ru", "Русский"),
    ("sr", "Srpski"),
    ("tr", "Türkçe"),
    ("cs_CZ", "Čeština"),
    ("uk_UA", "Українська"),
    ("zh_CN", "中文"),
];

macro_rules! po {
    ($code:literal) => {
        (
            $code,
            include_str!(concat!("../lang/", $code, "/LC_MESSAGES/ddt-app.po")),
        )
    };
}

const CATALOGS: [(&str, &str); 15] = [
    po!("hu"),
    po!("de"),
    po!("fr"),
    po!("es"),
    po!("it"),
    po!("nl"),
    po!("pl"),
    po!("pt"),
    po!("ro"),
    po!("ru"),
    po!("sr"),
    po!("tr"),
    po!("cs_CZ"),
    po!("uk_UA"),
    po!("zh_CN"),
];

static CURRENT: RwLock<usize> = RwLock::new(0);
static PARSED: OnceLock<Vec<HashMap<String, String>>> = OnceLock::new();

fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s);
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Minimal .po reader: msgid / msgstr with continuation lines, no plurals or contexts.
pub fn parse_po(src: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let (mut id, mut s, mut cur) = (String::new(), String::new(), 0u8);
    let mut flush = |id: &mut String, s: &mut String| {
        if !id.is_empty() && !s.is_empty() {
            map.insert(std::mem::take(id), std::mem::take(s));
        }
        id.clear();
        s.clear();
    };
    for line in src.lines() {
        let l = line.trim();
        if let Some(r) = l.strip_prefix("msgid ") {
            flush(&mut id, &mut s);
            id = unquote(r);
            cur = 1;
        } else if let Some(r) = l.strip_prefix("msgstr ") {
            s = unquote(r);
            cur = 2;
        } else if l.starts_with('"') {
            match cur {
                1 => id.push_str(&unquote(l)),
                2 => s.push_str(&unquote(l)),
                _ => {}
            }
        } else if l.is_empty() || l.starts_with('#') {
            cur = 0;
        }
    }
    flush(&mut id, &mut s);
    map
}

fn catalogs() -> &'static Vec<HashMap<String, String>> {
    PARSED.get_or_init(|| CATALOGS.iter().map(|(_, src)| parse_po(src)).collect())
}

/// Select by index in [`LANGUAGES`]. Also switches the Slint UI language.
pub fn set_language(index: usize) {
    let index = index.min(LANGUAGES.len() - 1);
    *CURRENT.write().unwrap() = index;
    let code = LANGUAGES[index].0;
    let _ = slint::select_bundled_translation(if code == "en" { "" } else { code });
}

pub fn current_index() -> usize {
    *CURRENT.read().unwrap()
}

/// Best language for a system locale such as "hu-HU" or "zh-Hans-CN".
pub fn index_for_locale(locale: &str) -> usize {
    let l = locale.replace('-', "_").to_lowercase();
    let primary = l.split('_').next().unwrap_or("");
    LANGUAGES
        .iter()
        .position(|(c, _)| c.to_lowercase() == l)
        .or_else(|| {
            LANGUAGES
                .iter()
                .position(|(c, _)| c.split('_').next() == Some(primary))
        })
        .unwrap_or(0)
}

/// Translate a Rust-side UI string.
pub fn tr(s: &str) -> String {
    let i = current_index();
    if i == 0 {
        return s.to_string();
    }
    catalogs()
        .get(i - 1)
        .and_then(|m| m.get(s))
        .cloned()
        .unwrap_or_else(|| s.to_string())
}

/// Translate and fill `{}` placeholders in order.
pub fn trf(s: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = tr(s);
    for a in args {
        if let Some(p) = out.find("{}") {
            out.replace_range(p..p + 2, &a.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn po_parser() {
        let m = parse_po("msgid \"\"\nmsgstr \"x\"\n\nmsgid \"Open…\"\nmsgstr \"Megnyitás…\"\n\nmsgid \"a\"\n\"b\"\nmsgstr \"c\\\"d\"\n");
        assert_eq!(m.get("Open…").map(String::as_str), Some("Megnyitás…"));
        assert_eq!(m.get("ab").map(String::as_str), Some("c\"d"));
    }
    #[test]
    fn locale_pick() {
        assert_eq!(LANGUAGES[index_for_locale("hu-HU")].0, "hu");
        assert_eq!(LANGUAGES[index_for_locale("zh-Hans-CN")].0, "zh_CN");
        assert_eq!(LANGUAGES[index_for_locale("uk-UA")].0, "uk_UA");
        assert_eq!(LANGUAGES[index_for_locale("ja-JP")].0, "en");
    }
    #[test]
    fn every_catalog_has_every_rust_string() {
        for (code, src) in CATALOGS {
            let m = parse_po(src);
            assert!(m.len() > 50, "{code} has only {} translations", m.len());
        }
    }
}
