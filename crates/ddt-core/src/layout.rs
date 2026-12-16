//! ECU screen layouts (`<ecu>.json.layout` in `ecu.zip` / `json/`),
//! the format `param_widget.py` and `ui/displaymod/*` render.
//!
//! Coordinates are DDT units; the Python app divides them by `uiscale` (8 by default).

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Rect {
    #[serde(default)]
    pub left: f64,
    #[serde(default)]
    pub top: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Font {
    #[serde(default)]
    pub name: String,
    #[serde(default = "d_size")]
    pub size: f64,
    #[serde(default, deserialize_with = "de_flag")]
    pub bold: bool,
    #[serde(default, deserialize_with = "de_flag")]
    pub italic: bool,
}

fn d_size() -> f64 {
    8.0
}

impl Default for Font {
    fn default() -> Self {
        Font {
            name: String::new(),
            size: 8.0,
            bold: false,
            italic: false,
        }
    }
}

impl Font {
    /// Pixel size used by the Python app: `int(size / uiscale * 14)`.
    pub fn pixel_size(&self, uiscale: f64) -> f64 {
        (self.size / uiscale * 14.0).trunc()
    }
}

/// "1"/"0", true/false or numbers.
fn de_flag<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Bool(b) => b,
        serde_json::Value::String(s) => s.trim() == "1" || s.eq_ignore_ascii_case("true"),
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        _ => false,
    })
}

fn de_string_lenient<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Label {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub color: String,
    /// "0" left, "1" right, "2" centre
    #[serde(default, deserialize_with = "de_string_lenient")]
    pub alignment: String,
    #[serde(default)]
    pub fontcolor: String,
    #[serde(default)]
    pub bbox: Rect,
    #[serde(default)]
    pub font: Font,
}

impl Label {
    /// `::pic:folder\name` labels show a picture from `graphics/` in ecu.zip.
    pub fn picture(&self) -> Option<String> {
        self.text
            .strip_prefix("::pic:")
            .map(|p| p.replace('\\', "/"))
    }
}

/// A data value shown read-only (`displays`) or editable (`inputs`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Field {
    /// The data name (also its caption).
    #[serde(default)]
    pub text: String,
    /// Request that reads (display) or writes (input) the data.
    #[serde(default)]
    pub request: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub fontcolor: String,
    /// Width of the caption part, in DDT units.
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub rect: Rect,
    #[serde(default)]
    pub font: Font,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SendStep {
    #[serde(rename = "RequestName", default)]
    pub request_name: String,
    #[serde(rename = "Delay", default, deserialize_with = "de_string_lenient")]
    pub delay: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Button {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub uniquename: String,
    #[serde(default)]
    pub rect: Rect,
    #[serde(default)]
    pub font: Font,
    #[serde(default)]
    pub messages: Vec<String>,
    #[serde(default)]
    pub send: Vec<SendStep>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Screen {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub displays: Vec<Field>,
    #[serde(default)]
    pub inputs: Vec<Field>,
    #[serde(default)]
    pub buttons: Vec<Button>,
    /// Requests sent when the screen opens.
    #[serde(default)]
    pub presend: Vec<SendStep>,
}

/// A parsed `.layout` file. Categories and screens keep the file order.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    pub categories: Vec<(String, Vec<String>)>,
    pub screens: Vec<Screen>,
}

impl Layout {
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            categories: Ordered<Vec<String>>,
            #[serde(default)]
            screens: Ordered<Screen>,
        }
        let raw: Raw = serde_json::from_slice(bytes)?;
        let screens = raw
            .screens
            .0
            .into_iter()
            .map(|(name, mut s)| {
                s.name = name;
                s
            })
            .collect();
        Ok(Layout {
            categories: raw.categories.0,
            screens,
        })
    }

    pub fn screen(&self, name: &str) -> Option<&Screen> {
        self.screens.iter().find(|s| s.name == name)
    }
}

/// A JSON object read as an ordered list of entries.
#[derive(Debug, Clone)]
pub struct Ordered<T>(pub Vec<(String, T)>);

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Ordered(Vec::new())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for V<T> {
            type Value = Ordered<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, T>()? {
                    out.push((k, v));
                }
                Ok(Ordered(out))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

/// Parse "rgb(r,g,b)" (layout colours). Also accepts "#rrggbb".
pub fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        let mut it = inner.split(',').map(|p| {
            p.trim()
                .parse::<f64>()
                .ok()
                .map(|v| v.clamp(0.0, 255.0) as u8)
        });
        let (r, g, b) = (it.next()??, it.next()??, it.next()??);
        return Some((r, g, b));
    }
    if let Some(h) = t.strip_prefix('#') {
        if h.len() == 6 {
            let v = u32::from_str_radix(h, 16).ok()?;
            return Some(((v >> 16) as u8, (v >> 8) as u8, v as u8));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_layout_in_order() {
        let j = br#"{"screens":{"B":{"width":100,"height":50,"color":"rgb(1,2,3)","labels":[{"text":"::pic:abs\\abs1","bbox":{"left":1,"top":2,"width":3,"height":4},"font":{"name":"Arial","size":8.0,"bold":"1","italic":"0"},"alignment":"2","color":"","fontcolor":""}],"presend":[],"displays":[],"inputs":[],"buttons":[{"text":"Read","uniquename":"Read_0","rect":{"left":0,"top":0,"width":1,"height":1},"font":{"name":"x","size":8.25},"messages":[""],"send":[{"Delay":"0","RequestName":"R1"}]}]},"A":{}},
              "categories":{"Z":["B"],"Y":["A"]}}"#;
        let l = Layout::from_json(j).unwrap();
        assert_eq!(l.categories[0].0, "Z");
        assert_eq!(l.screens[0].name, "B");
        assert_eq!(
            l.screens[0].labels[0].picture().as_deref(),
            Some("abs/abs1")
        );
        assert!(l.screens[0].labels[0].font.bold);
        assert_eq!(l.screens[0].buttons[0].send[0].request_name, "R1");
        assert_eq!(parse_color("rgb(255,0,128)"), Some((255, 0, 128)));
    }
}
