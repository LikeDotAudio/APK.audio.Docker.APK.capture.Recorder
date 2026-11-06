// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The instrument library — PODS/POD.THICK/INSTRUMENTS — read, never listed.
//!
//! Every command any asker sends comes from a model's own library file,
//! `INSTRUMENTS/<family folder>/<Model>/<Model>.api.json`; the family folder
//! comes from the library's `families.json` (else `INSTRUMENT.<Family>` by
//! convention). Nothing about any device is written in this crate.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Python's truthiness, for the library file's flags (`args: []` is no args).
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A string field, `''` when absent (`str(ep.get('scpi') or '')`).
pub fn text(ep: &Value, key: &str) -> String {
    match ep.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(v) if truthy(Some(v)) => v.to_string(),
        _ => String::new(),
    }
}

/// `scpi_fast` when the endpoint has one, else `scpi`.
pub fn fast(ep: &Value) -> String {
    let f = text(ep, "scpi_fast");
    if f.is_empty() { text(ep, "scpi") } else { f }
}

/// The endpoints of one verb, in the file's order.
pub fn verb<'a>(endpoints: &'a Value, verb: &str) -> Vec<(&'a String, &'a Value)> {
    endpoints.get(verb).and_then(Value::as_object).map(|m| m.iter().collect()).unwrap_or_default()
}

#[derive(Clone, Debug, Default)]
pub struct Library {
    pub root: Option<PathBuf>,
}

impl Library {
    pub fn at(root: Option<PathBuf>) -> Self {
        Library { root: root.filter(|p| p.is_dir()) }
    }

    fn folder(&self, root: &Path, family: &str) -> String {
        std::fs::read_to_string(root.join("families.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|d| d.get("families")?.get(family)?.as_str().map(String::from))
            .unwrap_or_else(|| format!("INSTRUMENT.{family}"))
    }

    /// The whole library file of a VISA unit's model, or None.
    pub fn api(&self, device: &str) -> Option<Value> {
        let parts: Vec<&str> = device.split('/').collect();
        if parts.len() < 4 || parts[0] != "visa" {
            return None;
        }
        let root = self.root.as_ref()?;
        let (family, model) = (parts[1], parts[2]);
        let path = root.join(self.folder(root, family)).join(model).join(format!("{model}.api.json"));
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// The model's `endpoints` (`{verb: {name: endpoint}}`), or `{}`.
    pub fn endpoints(&self, device: &str) -> Value {
        self.api(device)
            .and_then(|mut d| d.get_mut("endpoints").map(Value::take))
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Map::new()))
    }

    /// The model's channel count (`channels`), or 0.
    pub fn channels(&self, device: &str) -> usize {
        match self.api(device).and_then(|d| d.get("channels").cloned()) {
            Some(Value::Number(n)) => n.as_u64().map(|n| n as usize).unwrap_or(0),
            Some(Value::String(s)) if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) => s.parse().unwrap_or(0),
            _ => 0,
        }
    }
}

/// A library in a temporary folder, for tests: `models` = [(family, model, api.json)].
#[cfg(test)]
pub fn fixture(models: &[(&str, &str, Value)]) -> Library {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!("apk-recorder-lib-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    for (family, model, api) in models {
        let dir = root.join(format!("INSTRUMENT.{family}")).join(model);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{model}.api.json")), api.to_string()).unwrap();
    }
    std::fs::create_dir_all(&root).unwrap();
    Library::at(Some(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_models_endpoints_come_from_its_library_file() {
        let lib = fixture(&[("DMM", "34401A", json!({"channels": 1, "endpoints": {"get": {"Get_Function": {"scpi": "FUNC?"}}}}))]);
        assert_eq!(lib.endpoints("visa/DMM/34401A/Dev7")["get"]["Get_Function"]["scpi"], "FUNC?");
        assert_eq!(lib.channels("visa/DMM/34401A/Dev7"), 1);
        assert_eq!(lib.endpoints("visa/DMM/NOPE/Dev7"), json!({}));
        assert_eq!(lib.endpoints("nic/eth0"), json!({}));
    }

    #[test]
    fn truthiness_is_pythons() {
        assert!(!truthy(Some(&json!([]))));
        assert!(truthy(Some(&json!([{"name": "x"}]))));
        assert!(!truthy(Some(&json!(null))));
        assert!(truthy(Some(&json!(true))));
    }
}
