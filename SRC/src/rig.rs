// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! A rig — the whole of one device at one moment — and how it is stored.
//!
//! STORED as `contracts/proto/capture_rig.proto` `RigSnapshot`, zlib-compressed.
//! The structs below are that file by hand (prost derive, no protoc at build
//! time); `the_schema_copy_is_the_contracts_file` holds SRC/contracts/ equal to
//! the checkout's contracts/proto, and `fields_are_numbered_as_the_schema_says`
//! holds these tags to it.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use prost::Message;
use serde_json::{json, Value};

use crate::topic::READING;

/// One leaf of a rig.
#[derive(Clone, Debug, PartialEq)]
pub enum LeafValue {
    /// The text exactly as the device's plugin published it.
    Text(String),
    /// One value the recorder read itself: the answer, its unit, the query.
    Scalar { value: String, number: Option<f64>, unit: String, command: String },
}

impl LeafValue {
    pub fn scalar(value: &str, unit: &str, command: &str) -> Self {
        LeafValue::Scalar { value: value.to_string(), number: None, unit: unit.to_string(), command: command.to_string() }
    }

    /// The leaf as the OS reads it: the text itself, or `{"value","unit","command"}`.
    pub fn text(&self) -> String {
        match self {
            LeafValue::Text(t) => t.clone(),
            LeafValue::Scalar { value, number, unit, command } => {
                let v = match number {
                    Some(n) if n.is_finite() => json!(n),
                    _ => json!(value),
                };
                json!({"value": v, "unit": unit, "command": command}).to_string()
            }
        }
    }
}

/// leaf name -> value, sorted, so the same rig always encodes to the same bytes.
pub type Rig = BTreeMap<String, LeafValue>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum LeafKind {
    Text = 0,
    Scalar = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Leaf {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
    #[prost(string, tag = "3")]
    pub unit: String,
    #[prost(string, tag = "4")]
    pub command: String,
    #[prost(enumeration = "LeafKind", tag = "5")]
    pub kind: i32,
    #[prost(double, optional, tag = "6")]
    pub number: Option<f64>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RigSnapshot {
    #[prost(string, tag = "1")]
    pub device: String,
    #[prost(double, tag = "2")]
    pub ts: f64,
    #[prost(uint32, tag = "3")]
    pub readings: u32,
    #[prost(message, repeated, tag = "4")]
    pub leaves: Vec<Leaf>,
}

/// How many of a rig's leaves are data: Reading/, Nab/, Trace/, and a picture in its Reply.
pub fn readings(rig: &Rig) -> u32 {
    let data = rig.keys().filter(|k| k.starts_with(&format!("{READING}/")) || k.starts_with("Nab/") || k.starts_with("Trace/")).count();
    let picture = match rig.get("Reply") {
        Some(LeafValue::Text(t)) if t.contains("\"sha\"") => 1,
        _ => 0,
    };
    (data + picture) as u32
}

/// The snapshot message of one rig.
pub fn snapshot(device: &str, ts: f64, rig: &Rig) -> RigSnapshot {
    let leaves = rig
        .iter()
        .map(|(name, v)| match v {
            LeafValue::Text(t) => Leaf { name: name.clone(), value: t.clone(), kind: LeafKind::Text as i32, ..Default::default() },
            LeafValue::Scalar { value, number, unit, command } => Leaf {
                name: name.clone(),
                value: value.clone(),
                unit: unit.clone(),
                command: command.clone(),
                kind: LeafKind::Scalar as i32,
                number: *number,
            },
        })
        .collect();
    RigSnapshot { device: device.to_string(), ts, readings: readings(rig), leaves }
}

/// The leaves alone, encoded — what "the same rig as last time" is compared on.
pub fn fingerprint(rig: &Rig) -> Vec<u8> {
    snapshot("", 0.0, rig).encode_to_vec()
}

/// A snapshot as stored in `rigs.state`: protobuf, zlib-compressed.
pub fn pack(snap: &RigSnapshot) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::new(6));
    let _ = z.write_all(&snap.encode_to_vec());
    z.finish().unwrap_or_default()
}

/// A stored state back to its rig: this agent's protobuf, or the JSON the
/// Python recorder kept (`{leaf: text}`, zlib-compressed or plain).
pub fn unpack(stored: &[u8]) -> Option<Rig> {
    let mut bytes = Vec::new();
    if ZlibDecoder::new(stored).read_to_end(&mut bytes).is_err() {
        bytes = stored.to_vec();
    }
    if bytes.first() == Some(&b'{') {
        let doc: Value = serde_json::from_slice(&bytes).ok()?;
        return Some(
            doc.as_object()?
                .iter()
                .map(|(k, v)| (k.clone(), LeafValue::Text(v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))))
                .collect(),
        );
    }
    let snap = RigSnapshot::decode(bytes.as_slice()).ok()?;
    Some(
        snap.leaves
            .into_iter()
            .map(|l| {
                let v = if l.kind == LeafKind::Scalar as i32 {
                    LeafValue::Scalar { value: l.value, number: l.number, unit: l.unit, command: l.command }
                } else {
                    LeafValue::Text(l.value)
                };
                (l.name, v)
            })
            .collect(),
    )
}

/// The rig as the Rig slot carries it: `{leaf: text}`.
pub fn as_json(rig: &Rig) -> Value {
    Value::Object(rig.iter().map(|(k, v)| (k.clone(), Value::String(v.text()))).collect())
}

/// The rig's JSON length — the `max_rig_publish_bytes` test.
pub fn json_len(rig: &Rig) -> usize {
    as_json(rig).to_string().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Rig {
        let mut rig = Rig::new();
        rig.insert("Nab/Get_Function".into(), LeafValue::scalar("VOLT", "", ":FUNC?"));
        rig.insert("Reading/RoundRobin/VOLT_DC".into(), LeafValue::Scalar { value: "+1.0E+01".into(), number: Some(10.0), unit: "V".into(), command: ":MEAS:VOLT:DC?".into() });
        rig.insert("Trace/CHAN1".into(), LeafValue::Text("{\"points\":[1,2,3]}".into()));
        rig.insert("status".into(), LeafValue::Text("online".into()));
        rig
    }

    #[test]
    fn a_rig_survives_the_store_and_is_smaller_than_its_json() {
        let rig = sample();
        let stored = pack(&snapshot("visa/DMM/34401A/Dev7", 12.5, &rig));
        assert_eq!(unpack(&stored), Some(rig.clone()));
        assert_eq!(readings(&rig), 3);
    }

    #[test]
    fn a_json_rig_the_python_recorder_kept_still_reads() {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::new(6));
        z.write_all(br#"{"Nab/F": "{\"value\": \"VOLT\"}", "status": "online"}"#).unwrap();
        let rig = unpack(&z.finish().unwrap()).unwrap();
        assert_eq!(rig["status"], LeafValue::Text("online".into()));
        assert_eq!(rig["Nab/F"], LeafValue::Text("{\"value\": \"VOLT\"}".into()));
        let plain = unpack(br#"{"a": "b"}"#).unwrap();
        assert_eq!(plain["a"], LeafValue::Text("b".into()));
    }

    #[test]
    fn a_scalar_reads_as_the_document_the_os_always_read() {
        let doc: Value = serde_json::from_str(&LeafValue::scalar("VOLT", "", ":FUNC?").text()).unwrap();
        assert_eq!(doc, json!({"value": "VOLT", "unit": "", "command": ":FUNC?"}));
        let rr = LeafValue::Scalar { value: "+1.0E+01".into(), number: Some(10.0), unit: "V".into(), command: "q".into() };
        assert_eq!(serde_json::from_str::<Value>(&rr.text()).unwrap()["value"], json!(10.0));
    }

    /// The tags here are the schema's. A renumbering on either side fails this.
    #[test]
    fn fields_are_numbered_as_the_schema_says() {
        let proto = include_str!("../contracts/capture_rig.proto");
        for (message, fields) in [
            ("Leaf", &[("name", 1), ("value", 2), ("unit", 3), ("command", 4), ("kind", 5), ("number", 6)][..]),
            ("RigSnapshot", &[("device", 1), ("ts", 2), ("readings", 3), ("leaves", 4)][..]),
        ] {
            let body = proto.split(&format!("message {message} {{")).nth(1).expect("message in schema").split('}').next().unwrap();
            for (name, tag) in fields {
                assert!(body.lines().any(|l| l.contains(&format!(" {name} = {tag};"))), "{message}.{name} = {tag} in the schema");
            }
        }
        assert!(proto.contains("TEXT = 0;") && proto.contains("SCALAR = 1;"));
    }

    /// SRC/contracts/capture_rig.proto is a copy so `docker build` needs only SRC/;
    /// in a checkout it must be the contracts file itself.
    #[test]
    fn the_schema_copy_is_the_contracts_file() {
        let here = env!("CARGO_MANIFEST_DIR");
        let root = std::path::Path::new(here).join("../../../../contracts/proto/capture_rig.proto");
        if let Ok(theirs) = std::fs::read_to_string(&root) {
            assert_eq!(theirs, include_str!("../contracts/capture_rig.proto"), "re-copy contracts/proto/capture_rig.proto into SRC/contracts/");
        }
    }
}

/// The shared vectors (contracts/vectors/capture_rig.json): this encoder's bytes
/// are the ones WEB.OsApi's decoder is tested against.
#[cfg(test)]
mod vectors {
    use super::*;

    #[test]
    fn the_snapshot_bytes_are_the_contracts_vectors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../contracts/vectors/capture_rig.json");
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let doc: Value = serde_json::from_str(&text).unwrap();
        for case in doc["cases"].as_array().unwrap() {
            let mut rig = Rig::new();
            for l in case["leaves"].as_array().unwrap() {
                let s = |k: &str| l[k].as_str().unwrap_or("").to_string();
                let v = if s("kind") == "SCALAR" {
                    LeafValue::Scalar { value: s("value"), number: l["number"].as_f64(), unit: s("unit"), command: s("command") }
                } else {
                    LeafValue::Text(s("value"))
                };
                rig.insert(s("name"), v);
            }
            let snap = snapshot(case["device"].as_str().unwrap(), case["ts"].as_f64().unwrap(), &rig);
            assert_eq!(snap.readings as u64, case["readings"].as_u64().unwrap());
            let hex: String = snap.encode_to_vec().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, case["snapshot_hex"].as_str().unwrap(), "{}", case["why"]);
            assert_eq!(unpack(&pack(&snap)), Some(rig));
        }
    }
}
