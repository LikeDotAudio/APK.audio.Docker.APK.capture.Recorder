// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The contracts this agent is held to that the SDK tag does not ship yet:
//! the capture SLOTS (contracts/src/capture-rule.ts → topic_grammar.json
//! `captureSlots`) and the state vocabulary (contracts/tokens/state.json).
//!
//! COPIES in SRC/contracts/, so `docker build` needs only SRC/. In a checkout
//! `the_copies_are_the_contracts` fails the moment either drifts.

use std::sync::OnceLock;

use serde_json::Value;

fn slots() -> &'static Value {
    static S: OnceLock<Value> = OnceLock::new();
    S.get_or_init(|| serde_json::from_str::<Value>(include_str!("../contracts/capture_slots.json")).expect("capture_slots.json")["captureSlots"].clone())
}

fn words() -> &'static Value {
    static W: OnceLock<Value> = OnceLock::new();
    W.get_or_init(|| serde_json::from_str(include_str!("../contracts/state_words.json")).expect("state_words.json"))
}

/// The tone a state word is drawn in — `good`, `dead` or `kinda` (contracts tokens.state_tone).
pub fn state_tone(word: &str) -> String {
    let w = words();
    w["words"].get(word.trim().to_lowercase()).or(w.get("default")).and_then(Value::as_str).unwrap_or("kinda").to_string()
}

fn holds(kind: &str, v: Option<&Value>) -> bool {
    let nullable = kind.ends_with("|null");
    let base = kind.trim_end_matches("|null");
    match v {
        None | Some(Value::Null) => nullable,
        Some(v) => match base {
            "string" => v.is_string(),
            "number" => v.as_f64().map(f64::is_finite).unwrap_or(false),
            "array" => v.is_array(),
            "object" => v.is_object(),
            _ => false,
        },
    }
}

/// Why `doc` may not fill the `kind` slot; empty when it may (capture_rule.capture_problems).
pub fn problems(kind: &str, doc: &Value) -> Vec<String> {
    let Some(slot) = slots().get(kind) else {
        return vec![format!("{kind:?} is not a capture kind")];
    };
    let Some(obj) = doc.as_object() else {
        return vec!["not an object".into()];
    };
    let mut out = Vec::new();
    for (name, t) in slot["fields"].as_object().into_iter().flatten() {
        let t = t.as_str().unwrap_or("");
        if !obj.contains_key(name) {
            out.push(format!("{kind}: missing {name}"));
        } else if !holds(t, obj.get(name)) {
            out.push(format!("{kind}: {name} must be {t}"));
        }
    }
    for (name, t) in slot["optional"].as_object().into_iter().flatten() {
        let t = t.as_str().unwrap_or("");
        if obj.contains_key(name) && !holds(t, obj.get(name)) {
            out.push(format!("{kind}: {name} must be {t}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rig_fills_its_slot_and_a_half_made_one_does_not() {
        assert!(problems("Rig", &json!({"device": "visa/a/b/c", "ts": 1.0, "rig": {}})).is_empty());
        assert_eq!(problems("Rig", &json!({"device": "visa/a/b/c", "rig": {}})), vec!["Rig: missing ts"]);
        assert!(!problems("Nope", &json!({})).is_empty());
        assert!(problems("Attention", &json!({"device": "d", "leaf": "status", "word": "offline", "ts": 2, "was": null})).is_empty());
    }

    #[test]
    fn offline_is_dead_and_online_is_good() {
        assert_eq!(state_tone("Offline"), "dead");
        assert_eq!(state_tone("online"), "good");
        assert_eq!(state_tone("no such word"), "kinda");
    }

    #[test]
    fn the_copies_are_the_contracts() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../contracts");
        if let Ok(g) = std::fs::read_to_string(root.join("python/apkaudio_contracts/topic_grammar.json")) {
            let g: Value = serde_json::from_str(&g).unwrap();
            for (kind, slot) in g["captureSlots"].as_object().unwrap() {
                assert_eq!(slots()[kind]["fields"], slot["fields"], "{kind} fields: re-copy capture_slots.json");
                assert_eq!(slots()[kind]["optional"], slot["optional"], "{kind} optional: re-copy capture_slots.json");
            }
            assert_eq!(slots().as_object().unwrap().len(), g["captureSlots"].as_object().unwrap().len());
        }
        if let Ok(s) = std::fs::read_to_string(root.join("tokens/state.json")) {
            let s: Value = serde_json::from_str(&s).unwrap();
            assert_eq!(words()["words"], s["words"], "re-copy state_words.json");
            assert_eq!(words()["default"], s["default"]);
        }
    }
}
