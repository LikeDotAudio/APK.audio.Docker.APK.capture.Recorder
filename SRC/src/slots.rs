// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The contracts this agent is held to, from the SDK tag (sdk-v2.2, ROAD-3554):
//! the capture-slot rule (`apkaudio_contracts::capture_rule`, read from the
//! generated grammar) and the state vocabulary (`tokens::state_tone`). Until
//! sdk-v2.2 these were test-held copies in SRC/contracts/; now nothing is restated.

/// The tone a state word is drawn in — `good`, `dead` or `kinda`.
pub fn state_tone(word: &str) -> String {
    apkaudio_contracts::tokens::state_tone(word).to_string()
}

/// Why `doc` may not fill the `kind` slot; empty when it may.
pub fn problems(kind: &str, doc: &serde_json::Value) -> Vec<String> {
    apkaudio_contracts::capture_rule::problems(kind, doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_contracts_rule_holds_here() {
        assert!(problems("Rig", &json!({"device": "visa/a/b/c", "ts": 1.0, "rig": {}})).is_empty());
        assert_eq!(problems("Rig", &json!({"device": "visa/a/b/c", "rig": {}})), vec!["Rig: missing ts"]);
        assert_eq!(state_tone("Offline"), "dead");
    }
}
