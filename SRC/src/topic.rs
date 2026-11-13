// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Where things are on the bus: which device a topic belongs to, where a
//! command to a VISA unit goes, and which capture slot a device fills.

pub const PROTOCOLS_ROOT: &str = "APK.audio/System/Protocols";
pub const CAPTURES_ROOT: &str = "APK.audio/System/Captures";
/// What the recorder listens to: every live message under every protocol's device tree.
pub const SOURCE_FILTER: &str = "APK.audio/System/Protocols/+/Device/#";
pub const READING: &str = "Reading";
/// Where other programs ask the recorder to write to a unit for them, behind its gate
/// (askers/relay.rs) — the contract's UNIT_GATE_TOPIC (contracts/src/unit-gate.ts).
pub const RELAY_TOPIC: &str = apkaudio_contracts::capture_rule::UNIT_GATE_TOPIC;
/// RECORD / STOP (owner, 2026-11-07: "how is that still looping? I don't recall hitting
/// record"). Retained `1` / `0` (or `{"on": true}`), pressed on the OS taskbar. Stopped,
/// no asker of the recorder's own sends a thing; the relay still serves everyone else.
pub const RECORD_TOPIC: &str = "APK.audio/System/Protocols/capture-recorder/incoming/record";

/// F (FOCUS) and K (KILL), one retained topic per device: `<root>/<capture segment>`
/// (owner, 2026-11-12, the Capture Timeline's two buttons beside a track's name).
/// The payload names the device (`{"device": "visa/DMM/34401A/DevttyUSB0", "on": true}`),
/// because a capture segment cannot be turned back into its key; an empty retained
/// payload (or `"on": false`) lets go. Retained, so every page and a restarted recorder agree.
///   FOCUS  that unit's reads (READ ALWAYS, ROUND ROBIN) back to back, still one exchange
///          in flight, still behind the relay and any asker whose own turn has come.
///   KILL   nothing of the recorder's own is asked of it and nothing it says is kept,
///          until let go. The relay still serves a person's own write.
pub const FOCUS_ROOT: &str = "APK.audio/System/Protocols/capture-recorder/incoming/focus";
pub const KILL_ROOT: &str = "APK.audio/System/Protocols/capture-recorder/incoming/kill";
/// Ⓡ ARM (owner 2026-11-12: "record should really capture only the ones with the record
/// enabled … everything else should be a best effort when idle"): `{device, on: true,
/// leaves: [...]}` — the unit (and those of its items; none listed = the whole track) armed.
/// An armed unit is asked on its cadence; an unarmed one only while no armed unit has an
/// exchange in flight. Empty payload disarms.
pub const ARM_ROOT: &str = "APK.audio/System/Protocols/capture-recorder/incoming/arm";
pub const ARM_FILTER: &str = "APK.audio/System/Protocols/capture-recorder/incoming/arm/+";
pub const FOCUS_FILTER: &str = "APK.audio/System/Protocols/capture-recorder/incoming/focus/+";
pub const KILL_FILTER: &str = "APK.audio/System/Protocols/capture-recorder/incoming/kill/+";

/// MUTE / UNMUTE one reading (src/repeats.rs): `{device, leaf, on, by, why}`, NOT retained —
/// the recorder's `muted` table is what holds a mute across restarts, so a stale retained
/// copy can never re-mute what a person unmuted since. A retained copy is ignored.
pub const MUTE_TOPIC: &str = "APK.audio/System/Protocols/capture-recorder/incoming/mute";
/// The recorder's own word on repeating and muted readings, RETAINED (src/repeats.rs):
/// `{ts, repeat_count, proof_every_s, ask_every_s, repeating: [...], muted: [...]}` —
/// what the Capture Timeline and the OS Recording page read; they ask nothing themselves.
pub const REPEATS_TOPIC: &str = "APK.audio/System/Protocols/capture-recorder/incoming/repeats";

/// Which control a topic is (`"focus"` / `"kill"`) and its device segment, else None.
pub fn control_of(topic: &str) -> Option<(&'static str, String)> {
    for (name, root) in [("focus", FOCUS_ROOT), ("kill", KILL_ROOT), ("arm", ARM_ROOT)] {
        if let Some(seg) = topic.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
            if !seg.is_empty() && !seg.contains('/') {
                return Some((name, seg.to_string()));
            }
        }
    }
    None
}

/// A control payload: `Some(device)` when it says on (and names a unit whose segment is
/// this topic's), `None` when it lets go. Anything unreadable lets go: off is safe.
pub fn control_device(segment: &str, payload: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(payload).ok()?;
    if !v.get("on").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return None;
    }
    let device = v.get("device").and_then(serde_json::Value::as_str)?.trim().to_string();
    (!device.is_empty() && capture_segment(&device) == segment).then_some(device)
}

/// Whether a RECORD_TOPIC payload says record. Anything unreadable is STOP: off is safe.
pub fn record_on(payload: &[u8]) -> bool {
    let text = String::from_utf8_lossy(payload);
    let t = text.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
        if let Some(on) = v.get("on") {
            return on.as_bool().unwrap_or(false);
        }
        if let Some(b) = v.as_bool() {
            return b;
        }
    }
    matches!(t.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "record")
}

/// (device, leaf) for a topic under `System/Protocols/<p>/Device/…`, else None.
///
/// A reading `…/<box>/Reading/<name…>` belongs to `<box>` however deep it is
/// nested; a single level is the device's own `document`; any other leaf
/// belongs to its parent level. The key is `<protocol>/<rest…>` — the plugin's
/// own naming (a serial, a port), never an IP it happens to have.
pub fn split_topic(topic: &str) -> Option<(String, String)> {
    let rest = topic.strip_prefix(PROTOCOLS_ROOT)?.strip_prefix('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 3 || parts[1] != "Device" {
        return None;
    }
    let proto = parts[0];
    let rest = &parts[2..];
    if let Some(at) = rest.iter().skip(1).position(|p| *p == READING).map(|i| i + 1) {
        return Some((format!("{proto}/{}", rest[..at].join("/")), rest[at..].join("/")));
    }
    if rest.len() == 1 {
        return Some((format!("{proto}/{}", rest[0]), "document".to_string()));
    }
    Some((format!("{proto}/{}", rest[..rest.len() - 1].join("/")), rest[rest.len() - 1].to_string()))
}

/// Where a command to a VISA unit is written: `…/visa/Device/<Family>/<Model>/<Dev>/Write`.
pub fn write_topic(device: &str) -> String {
    let rest = device.split_once('/').map(|(_, r)| r).unwrap_or(device);
    format!("{PROTOCOLS_ROOT}/visa/Device/{rest}/Write")
}

/// contracts topics.rs `sanitize_segment`: one legal level, never empty, never a wildcard.
pub fn sanitize_segment(raw: &str) -> String {
    apkaudio_contracts::topics::sanitize_segment(raw)
}

/// A device key as one capture level (contracts capture_rule::capture_segment):
/// `visa/DMM/34401A/DevttyUSB0` -> `visa-DMM-34401A-DevttyUSB0`.
pub fn capture_segment(device: &str) -> String {
    apkaudio_contracts::capture_rule::capture_segment(device)
}

/// `System/Captures/<kind>/<capture>`.
pub fn slot_topic(kind: &str, device: &str) -> String {
    format!("{CAPTURES_ROOT}/{kind}/{}", capture_segment(device))
}

/// A VISA unit (`visa/<Family>/<Model>/<Dev…>`), not a model- or family-level key.
pub fn is_unit(device: &str) -> bool {
    device.starts_with("visa/") && device.split('/').count() >= 4
}

/// `visa/<Family>/<Model>` — the units of one model share what they qualified.
pub fn model_of(device: &str) -> String {
    device.split('/').take(3).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(rest: &str) -> String {
        format!("{PROTOCOLS_ROOT}/{rest}")
    }

    #[test]
    fn a_reading_belongs_to_its_box() {
        assert_eq!(split_topic(&t("visa/Device/DMM/34401A/DevttyUSB0/Reading/volts")),
                   Some(("visa/DMM/34401A/DevttyUSB0".into(), "Reading/volts".into())));
    }

    #[test]
    fn a_nested_reading_still_belongs_to_its_box() {
        assert_eq!(split_topic(&t("visa/Device/Oscilloscope/54641D/Dev716/Reading/trigger_settings/level")),
                   Some(("visa/Oscilloscope/54641D/Dev716".into(), "Reading/trigger_settings/level".into())));
    }

    #[test]
    fn any_other_leaf_belongs_to_its_parent() {
        assert_eq!(split_topic(&t("visa/Device/DMM/34401A/DevttyUSB0/Reply")),
                   Some(("visa/DMM/34401A/DevttyUSB0".into(), "Reply".into())));
        assert_eq!(split_topic(&t("nic/Device/eth0")), Some(("nic/eth0".into(), "document".into())));
    }

    #[test]
    fn outside_the_device_tree_is_not_recorded() {
        assert_eq!(split_topic(&t("visa/incoming/api")), None);
        assert_eq!(split_topic("APK.audio/System/Captures/Rig/x"), None);
    }

    #[test]
    fn a_control_topic_names_its_device_and_only_an_on_payload_holds_it() {
        let seg = capture_segment("visa/DMM/34401A/DevttyUSB0");
        assert_eq!(control_of(&format!("{FOCUS_ROOT}/{seg}")), Some(("focus", seg.clone())));
        assert_eq!(control_of(&format!("{KILL_ROOT}/{seg}")), Some(("kill", seg.clone())));
        assert_eq!(control_of(&format!("{ARM_ROOT}/{seg}")), Some(("arm", seg.clone())));
        assert_eq!(control_of(&format!("{KILL_ROOT}/a/b")), None);
        assert_eq!(control_of(RECORD_TOPIC), None);
        assert_eq!(control_of(MUTE_TOPIC), None);
        assert_eq!(control_device(&seg, br#"{"device":"visa/DMM/34401A/DevttyUSB0","on":true}"#), Some("visa/DMM/34401A/DevttyUSB0".into()));
        assert_eq!(control_device(&seg, br#"{"device":"visa/DMM/34401A/DevttyUSB0","on":false}"#), None);
        assert_eq!(control_device(&seg, b""), None, "an empty retained payload lets go");
        assert_eq!(control_device(&seg, br#"{"device":"visa/LCR/4263A/Dev711","on":true}"#), None, "not this topic's unit");
    }

    #[test]
    fn a_capture_level_is_one_legal_segment() {
        assert_eq!(capture_segment("visa/DMM/34401A/DevttyUSB0"), "visa-DMM-34401A-DevttyUSB0");
        assert!(!capture_segment("visa/a b/#").contains(['/', '#', '+', ' ']));
        assert_eq!(write_topic("visa/DMM/34401A/Dev7"), format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Write"));
    }
}
