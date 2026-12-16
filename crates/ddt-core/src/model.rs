//! ECU file model (the JSON format stored in `ecu.zip` and `./json/`).
//!
//! Field names and defaults mirror `ecu_file.py`, `ecu_request.py`,
//! `ecu_data.py`, `ecu_device.py` and `data_item.py`.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Deserializer, Serialize};

use crate::codec::{self, CodecError};

/// Byte order as written in the database ("Little" / "Big" / "").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
    /// Not specified: the ECU default applies (big endian unless the ECU says "Little").
    Unset,
}

impl Endian {
    pub fn from_db(s: &str) -> Self {
        match s {
            "Little" => Endian::Little,
            "Big" => Endian::Big,
            _ => Endian::Unset,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutoIdent {
    #[serde(default)]
    pub diagversion: String,
    #[serde(default)]
    pub supplier: String,
    #[serde(default)]
    pub soft: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Obd {
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub send_id: Option<String>,
    #[serde(default)]
    pub recv_id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_int_lenient")]
    pub baudrate: Option<i64>,
    #[serde(default)]
    pub funcaddr: Option<String>,
    #[serde(default)]
    pub funcname: Option<String>,
    #[serde(default)]
    pub fastinit: Option<bool>,
    #[serde(default)]
    pub kw1: Option<String>,
    #[serde(default)]
    pub kw2: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EcuDevice {
    pub name: String,
    #[serde(default)]
    pub dtc: i64,
    #[serde(default)]
    pub dtctype: i64,
    #[serde(default)]
    pub devicedata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DataItem {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub firstbyte: i64,
    #[serde(default)]
    pub bitoffset: i64,
    #[serde(default, rename = "ref")]
    pub is_ref: bool,
    #[serde(default)]
    pub endian: String,
}

impl DataItem {
    pub fn endian(&self) -> Endian {
        Endian::from_db(&self.endian)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EcuData {
    #[serde(skip)]
    pub name: String,
    /// A few database entries carry negative counts; such data never decodes.
    #[serde(default = "d_bitscount")]
    pub bitscount: i64,
    #[serde(default)]
    pub scaled: bool,
    #[serde(default)]
    pub signed: bool,
    #[serde(default)]
    pub byte: bool,
    #[serde(default)]
    pub binary: bool,
    #[serde(default = "d_one_i64")]
    pub bytescount: i64,
    #[serde(default)]
    pub bytesascii: bool,
    #[serde(default = "d_one_f64")]
    pub step: f64,
    #[serde(default)]
    pub offset: f64,
    #[serde(default = "d_one_f64")]
    pub divideby: f64,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub description: String,
    /// value -> label, in document order (keys are integers stored as strings in JSON).
    /// Later duplicates win, as with the Python dicts.
    #[serde(default, deserialize_with = "de_lists", serialize_with = "ser_lists")]
    pub lists: Vec<(i128, String)>,
}

fn d_bitscount() -> i64 {
    8
}
fn d_one_i64() -> i64 {
    1
}
fn d_one_f64() -> f64 {
    1.0
}

impl Default for EcuData {
    fn default() -> Self {
        serde_json::from_str("{}").expect("defaults")
    }
}

impl EcuData {
    /// Reverse lookup: label -> value (Python `EcuData.items`). Last one wins.
    pub fn item_value(&self, label: &str) -> Option<i128> {
        self.lists
            .iter()
            .rev()
            .find(|(_, v)| v == label)
            .map(|(k, _)| *k)
    }

    /// Value -> label (Python `EcuData.lists`). Last one wins.
    pub fn list_label(&self, value: i128) -> Option<&str> {
        self.lists
            .iter()
            .rev()
            .find(|(k, _)| *k == value)
            .map(|(_, v)| v.as_str())
    }

    pub fn display_value(
        &self,
        stream: &str,
        item: &DataItem,
        ecu_endian: Endian,
    ) -> Option<String> {
        codec::get_display_value(self, stream, item, ecu_endian)
    }

    pub fn hex_value(&self, stream: &str, item: &DataItem, ecu_endian: Endian) -> Option<String> {
        codec::get_hex_value(self, stream, item, ecu_endian)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EcuRequest {
    pub name: String,
    #[serde(default)]
    pub minbytes: i64,
    #[serde(default)]
    pub shiftbytescount: i64,
    #[serde(default)]
    pub replybytes: String,
    #[serde(default)]
    pub manualsend: bool,
    #[serde(default)]
    pub sentbytes: String,
    #[serde(default)]
    pub deny_sds: Vec<String>,
    #[serde(default)]
    pub sendbyte_dataitems: BTreeMap<String, DataItem>,
    #[serde(default, rename = "receivebyte_dataitems")]
    pub dataitems: BTreeMap<String, DataItem>,
}

impl EcuRequest {
    /// `sentbytes` split in 2-char chunks (Python `get_formatted_sentbytes`).
    pub fn formatted_sentbytes(&self) -> Vec<String> {
        let b = self.sentbytes.as_bytes();
        b.chunks(2)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EcuFile {
    #[serde(default)]
    pub autoidents: Vec<AutoIdent>,
    #[serde(default)]
    pub ecuname: String,
    #[serde(default)]
    pub obd: Option<Obd>,
    #[serde(default, rename = "endian")]
    pub endianness: String,
    #[serde(default)]
    pub devices: Vec<EcuDevice>,
    #[serde(default, deserialize_with = "de_requests")]
    pub requests: Vec<EcuRequest>,
    #[serde(default)]
    pub data: BTreeMap<String, EcuData>,
    #[serde(skip)]
    request_index: HashMap<String, usize>,
}

impl EcuFile {
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let mut f: EcuFile = serde_json::from_slice(bytes)?;
        for (k, d) in f.data.iter_mut() {
            d.name = k.clone();
        }
        for r in f.requests.iter_mut() {
            for (k, di) in r
                .sendbyte_dataitems
                .iter_mut()
                .chain(r.dataitems.iter_mut())
            {
                di.name = k.clone();
            }
        }
        f.request_index = f
            .requests
            .iter()
            .enumerate()
            .map(|(i, r)| (r.name.clone(), i))
            .collect();
        Ok(f)
    }

    pub fn endian(&self) -> Endian {
        Endian::from_db(&self.endianness)
    }

    pub fn protocol(&self) -> &str {
        self.obd.as_ref().map(|o| o.protocol.as_str()).unwrap_or("")
    }

    pub fn request(&self, name: &str) -> Option<&EcuRequest> {
        self.request_index.get(name).map(|&i| &self.requests[i])
    }

    /// Build the byte stream of a request with the given inputs
    /// (Python `EcuRequest.build_data_stream`). Inputs may be a list label,
    /// a hex string (unscaled) or a decimal number (scaled).
    ///
    /// Unlike Python, an input that cannot be encoded is an error: the request
    /// is never sent half-built.
    pub fn build_request_stream(
        &self,
        request: &EcuRequest,
        inputs: &[(&str, &str)],
    ) -> Result<Vec<String>, CodecError> {
        let mut stream = request.formatted_sentbytes();
        for (k, v) in inputs {
            let item = request
                .sendbyte_dataitems
                .get(*k)
                .ok_or_else(|| CodecError::UnknownDataItem((*k).to_string()))?;
            let data = self
                .data
                .get(*k)
                .ok_or_else(|| CodecError::UnknownData((*k).to_string()))?;
            let owned;
            let v = match data.item_value(v) {
                Some(n) => {
                    owned = format!("{:X}", n);
                    owned.as_str()
                }
                None => *v,
            };
            codec::set_value(data, v, &mut stream, item, self.endian())?;
        }
        Ok(stream)
    }

    /// Decode every receive data item from a reply (Python `get_values_from_stream`).
    pub fn decode_reply(
        &self,
        request: &EcuRequest,
        stream: &str,
    ) -> Result<BTreeMap<String, Option<String>>, CodecError> {
        let mut out = BTreeMap::new();
        for (k, item) in &request.dataitems {
            let data = self
                .data
                .get(k)
                .ok_or_else(|| CodecError::UnknownData(k.clone()))?;
            out.insert(k.clone(), data.display_value(stream, item, self.endian()));
        }
        Ok(out)
    }
}

fn de_lists<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(i128, String)>, D::Error> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = Vec<(i128, String)>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a map of integer keys to labels")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut m: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some((k, v)) = m.next_entry::<String, String>()? {
                let n = k
                    .trim()
                    .parse::<i128>()
                    .map_err(|_| serde::de::Error::custom(format!("invalid list key {k:?}")))?;
                out.push((n, v));
            }
            Ok(out)
        }
    }
    d.deserialize_map(V)
}

fn ser_lists<S: serde::Serializer>(v: &[(i128, String)], s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let mut m = s.serialize_map(Some(v.len()))?;
    for (k, l) in v {
        m.serialize_entry(&k.to_string(), l)?;
    }
    m.end()
}

fn de_requests<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<EcuRequest>, D::Error> {
    Vec::<EcuRequest>::deserialize(d)
}

fn de_opt_int_lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Null => None,
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}
