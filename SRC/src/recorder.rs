// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! 📼 The recorder — every read the bench makes, kept per device and timestamped.
//!
//! A DATA recorder, not a logger of the application (owner, 2026-11-04): it
//! keeps the devices that report data — readings under `…/Reading/…`, a
//! screen, what its own askers read — and nothing else (`record_other = true`
//! brings the rest back). Four tables in one SQLite file (store.rs):
//!
//!   reads      every live message of a recording device, one row each.
//!   rigs       the WHOLE RIG of one device at one moment, written only when it
//!              differs from the last: at most once per `rig_every_s` for a
//!              device with readings, once per `rig_other_every_s` otherwise,
//!              and at once when an asker lands a snapshot. A protobuf
//!              RigSnapshot (contracts/proto/capture_rig.proto), zlib'd.
//!   attention  a state leaf turning `dead` in the contracts' vocabulary, once
//!              per transition.
//!   screens    a picture in a `/Reply` block, kept once by its hash (blobs).
//!
//! And fills the capture SLOTS on the bus (`System/Captures/<kind>/<device>`,
//! retained, checked against contracts' rule first): Rig (devices with
//! readings), Attention, Qualified, and — restated on every reconnect — Setup.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::Settings;
use crate::repeats::Repeats;
use crate::rig::{self, LeafValue, Rig};
use crate::slots;
use crate::store::{self, Store};
use crate::topic::{self, READING};

/// One message for the bus.
#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
}

/// Cut to `n` characters (Python's `[:n]` on a str).
pub fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// A `/Reply` envelope's field as text, `None` when absent, null or empty.
pub fn field(env: &Value, key: &str) -> Option<String> {
    match env.get(key)? {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(false) => None,
        v => Some(v.to_string()),
    }
}

/// `raw` as text — present even when empty (`env.get('raw') is not None`).
pub fn raw(env: &Value) -> Option<String> {
    match env.get("raw")? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

/// The instrument's own error queue on a reply, when it said anything.
pub fn refused(env: &Value) -> Option<Vec<String>> {
    let list = env.get("instrument_errors")?.as_array()?;
    if list.is_empty() {
        return None;
    }
    Some(list.iter().map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).collect())
}

/// The command a reply echoes, trimmed.
pub fn echoed(env: &Value) -> String {
    match env.get("command") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

/// A stacked query's reply, `"VOLT";+1.0E+01;1` -> [`"VOLT"`, `+1.0E+01`, `1`] —
/// split on `;` outside double quotes (an *IDN? or a string may hold one).
pub fn split_answers(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for ch in raw.trim().chars() {
        if ch == '"' {
            quoted = !quoted;
        }
        if ch == ';' && !quoted {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    out.push(cur.trim().to_string());
    out
}

pub struct Recorder {
    pub s: Settings,
    pub store: Option<Store>,
    pub rigs: BTreeMap<String, Rig>,
    pub dirty: BTreeSet<String>,
    pub has_readings: BTreeSet<String>,
    states: HashMap<(String, String), String>,
    pub note: String,
    pub counts: BTreeMap<String, u64>,
    /// device -> (ts, fingerprint, rig) of the last rig written.
    pub written: BTreeMap<String, (f64, Vec<u8>, Rig)>,
    last_prune: f64,
    qualified: HashMap<String, (i64, f64)>,
    /// Say every slot again at the next flush (start, and every reconnect).
    pub restate: bool,
    /// False: no bus — nothing is asked and nothing is broadcast.
    pub online: bool,
    pub out: Vec<Outgoing>,
    /// The setups a person saved (WEB.OsApi's setups.sqlite), restated as Setup slots.
    pub setups: Option<PathBuf>,
    /// K (KILL) on the Capture Timeline (topic::KILL_ROOT): nothing these units say is
    /// kept — no read, no rig, no attention, no slot — until K is let go.
    pub killed: BTreeSet<String>,
    /// TRUST: unit -> when a real answer last proved it alive (live, never a retained replay).
    pub proven: HashMap<String, f64>,
    /// unit -> since when it is in a GAP (tombstoned: dead, or unproven past trust_s).
    pub gap: BTreeMap<String, (f64, String)>,
    /// unit -> leaf -> when that data leaf last arrived live (a rig keeps only fresh ones).
    fresh: HashMap<String, HashMap<String, f64>>,
    /// When trust was first judged (the recorder's start): a unit never proven within trust_s of it is tombstoned.
    born: Option<f64>,
    /// REPEATING READINGS and the person's mutes (src/repeats.rs): every data row passes `keep_value`.
    pub repeats: Repeats,
}

/// A data leaf: what a rig snapshot claims was measured (vs the unit's document, status…).
pub fn is_data_leaf(leaf: &str) -> bool {
    leaf.starts_with(&format!("{READING}/")) || leaf.starts_with("Nab/") || leaf.starts_with("Trace/")
}

/// A plugin's own refusal to reach the unit — `bounced:`, `held:`, no connected resource.
/// Not the unit speaking: never a reading, and proof it is unreachable (unreachable is dead).
pub fn is_bounce(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("bounced") || t.contains("held:") || t.contains("no connected resource")
}

impl Recorder {
    pub fn new(s: Settings, store: Option<Store>) -> Self {
        let mut states = HashMap::new();
        if let Some(st) = &store {
            for (device, leaf, word) in st.last_attention() {
                states.insert((device, leaf), word);
            }
        }
        let mut counts = BTreeMap::new();
        for k in ["reads", "rigs", "attention"] {
            counts.insert(k.to_string(), 0);
        }
        let repeats = Repeats::new(&s);
        let mut r = Recorder {
            s,
            store,
            rigs: BTreeMap::new(),
            dirty: BTreeSet::new(),
            has_readings: BTreeSet::new(),
            states,
            note: "not started".into(),
            counts,
            written: BTreeMap::new(),
            last_prune: 0.0,
            qualified: HashMap::new(),
            restate: true,
            online: false,
            out: Vec::new(),
            setups: None,
            killed: BTreeSet::new(),
            proven: HashMap::new(),
            gap: BTreeMap::new(),
            fresh: HashMap::new(),
            born: None,
            repeats,
        };
        r.load_mutes();
        r
    }

    /// False while the unit is KILLed: what it says is not recorded.
    pub fn kept(&self, device: &str) -> bool {
        !self.killed.contains(device)
    }

    /// TRUST: a non-VISA device is judged by its own plugin; a VISA unit only while a
    /// real answer proved it alive within trust_s, and not tombstoned since.
    pub fn trusted(&self, device: &str, now: f64) -> bool {
        if !topic::is_unit(device) {
            return true;
        }
        !self.gap.contains_key(device) && self.proven.get(device).map(|t| now - t <= self.s.trust_s).unwrap_or(false)
    }

    /// A real answer from the unit, live: it is alive. A gap ends here.
    pub fn prove(&mut self, device: &str, now: f64) {
        if !topic::is_unit(device) {
            return;
        }
        self.proven.insert(device.to_string(), now);
        if let Some((since, _)) = self.gap.remove(device) {
            println!("   💚 [capture-recorder] {device} answered: recorded again (offline {:.0} s)", now - since);
            self.dirty.insert(device.to_string());
        }
    }

    /// THE TOMBSTONE: the unit is dead (or unproven past trust_s). The gap starts: ONE
    /// NULL per data value — "no data", so every graph breaks its line here rather than
    /// carrying the last value on — an `offline` attention, and from now nothing of it is
    /// kept and no rig is taken until it is proven alive again.
    pub fn tombstone(&mut self, device: &str, now: f64, why: &str) {
        if !topic::is_unit(device) || self.gap.contains_key(device) {
            return;
        }
        self.gap.insert(device.to_string(), (now, why.to_string()));
        self.proven.remove(device);
        self.dirty.remove(device);
        println!("   🪦 [capture-recorder] {device} offline ({why}): its gap starts, nothing kept until it answers");
        // the values it was recording live (never a retained one it only replayed)
        let mut leaves: Vec<String> = self.fresh.remove(device).map(|f| f.into_keys().collect()).unwrap_or_default();
        leaves.sort();
        let already = self.store.as_ref().map(|st| st.in_gap(device)).unwrap_or(true);
        if already || leaves.is_empty() || !self.kept(device) {
            return; // a restart finds the gap's NULL already written; nothing recorded, nothing to close
        }
        let leaves: Vec<String> = leaves.into_iter().filter(|l| self.keep_value(device, l, None, now)).collect();
        if let Some(st) = &mut self.store {
            for leaf in &leaves {
                st.read(now, device, leaf, None);
            }
            st.attention(now, device, "presence", "offline", None);
        }
        self.count("gaps", 1);
        self.fill("Attention", json!({"device": device, "leaf": "presence", "word": "offline", "was": Value::Null, "ts": now}));
        self.commit();
    }

    /// Nothing proven for trust_s: the unit is not trusted any more — tombstoned.
    pub fn decay(&mut self, now: f64) {
        let born = *self.born.get_or_insert(now);
        let stale: Vec<String> = self.proven.iter().filter(|(_, t)| now - **t > self.s.trust_s).map(|(d, _)| d.clone()).collect();
        for d in stale {
            self.tombstone(&d, now, &format!("nothing proven for {:.0} s", self.s.trust_s));
        }
        // a unit seen (its retained topics replayed) but never proven since the start — its
        // document reaped before we came up, so no tombstone ever arrived live — is not alive
        if now - born > self.s.trust_s {
            let never: Vec<String> = self.rigs.keys()
                .filter(|d| topic::is_unit(d) && !self.proven.contains_key(*d) && !self.gap.contains_key(*d))
                .cloned().collect();
            for d in never {
                self.tombstone(&d, now, "never proven since the recorder started");
            }
        }
    }

    pub fn count(&mut self, key: &str, by: u64) {
        *self.counts.entry(key.to_string()).or_insert(0) += by;
    }

    /// A data recorder: a device is kept when it reports data (or record_other is on).
    pub fn records(&self, device: &str) -> bool {
        self.s.record_other || self.has_readings.contains(device)
    }

    pub fn publish(&mut self, topic: String, payload: impl Into<Vec<u8>>, retain: bool) {
        if self.online {
            self.out.push(Outgoing { topic, payload: payload.into(), retain });
        }
    }

    /// A command to a VISA unit (the asker has already passed the per-unit gate).
    pub fn write(&mut self, device: &str, command: &str) {
        self.publish(topic::write_topic(device), command.as_bytes().to_vec(), false);
    }

    /// Fill one capture slot — checked against the contracts' rule first: a
    /// document that does not fill its slot is refused and said in `note`,
    /// never published half-made.
    pub fn fill(&mut self, kind: &str, doc: Value) -> Option<String> {
        if !self.online {
            return None;
        }
        let problems = slots::problems(kind, &doc);
        if !problems.is_empty() {
            self.note = format!("{kind} slot not filled: {}", problems.join("; "));
            return None;
        }
        let device = doc["device"].as_str().unwrap_or_default().to_string();
        let t = topic::slot_topic(kind, &device);
        self.publish(t.clone(), doc.to_string().into_bytes(), true);
        Some(t)
    }

    pub fn commit(&mut self) {
        if let Some(st) = &mut self.store {
            st.commit();
        }
    }

    fn decode(&self, payload: &[u8]) -> Option<String> {
        if payload.is_empty() {
            return None;
        }
        let cut = &payload[..payload.len().min(self.s.max_value_bytes)];
        Some(String::from_utf8_lossy(cut).into_owned())
    }

    /// A `/Reply` envelope, with a binary block taken out and kept once by its hash.
    ///
    /// The VISA agent sends a screen dump as `{block: {bytes, format, base64}}`;
    /// the picture goes to `blobs` once and `screens` every time, and the
    /// envelope kept carries `{sha, bytes, format}` instead. Returns
    /// (envelope or None, payload to store).
    pub fn picture(&mut self, now: f64, device: &str, payload: Vec<u8>) -> (Option<Value>, Vec<u8>) {
        let Ok(mut env) = serde_json::from_slice::<Value>(&payload) else {
            return (None, payload);
        };
        if !env.is_object() {
            return (None, payload);
        }
        let mut payload = payload;
        let b64 = env.get("block").and_then(|b| b.get("base64")).and_then(Value::as_str).unwrap_or("").to_string();
        if !b64.is_empty() && self.kept(device) {
            let clean: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
            let data = base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()).unwrap_or_default();
            if !data.is_empty() {
                let sha = format!("{:x}", Sha256::digest(&data));
                let fmt = env["block"].get("format").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("binary").to_string();
                if let Some(st) = &mut self.store {
                    st.screen(now, device, &sha, &fmt, &data);
                }
                self.count("screens", 1);
                env["block"] = json!({"sha": sha, "bytes": data.len(), "format": fmt});
                self.has_readings.insert(device.to_string()); // a picture is a reading
                payload = env.to_string().into_bytes();
            }
        }
        (Some(env), payload)
    }

    /// One live message, into the rig (and the reads, for a recording device).
    pub fn ingest(&mut self, now: f64, device: &str, leaf: &str, payload: &[u8], retained: bool) {
        const SELF_TEST_LEAF: &str = "SelfTest";
        if !self.kept(device) {
            self.count("killed", 1);
            return;
        }
        // A Write is an attempt, not data; a plugin's bounce is not the unit speaking.
        if leaf == "Write" {
            self.count("attempts", 1);
            return;
        }
        if leaf == "Reply" && is_bounce(&String::from_utf8_lossy(payload)) {
            self.count("bounced", 1);
            return;
        }
        let text = self.decode(payload);
        let rig = self.rigs.entry(device.to_string()).or_default();
        match &text {
            None => {
                rig.remove(leaf);
            }
            Some(t) => {
                rig.insert(leaf.to_string(), LeafValue::Text(t.clone()));
            }
        }
        if leaf.starts_with(&format!("{READING}/")) {
            self.has_readings.insert(device.to_string());
        }
        // The hourly self-test and calibration: kept for good, retained copy or live.
        if leaf == SELF_TEST_LEAF {
            if let (Some(t), Some(st)) = (&text, &mut self.store) {
                if st.self_test(now, device, t) {
                    self.count("self_tests", 1);
                }
            }
        }
        let unit = topic::is_unit(device);
        if unit && !retained && is_data_leaf(leaf) && text.is_some() {
            self.prove(device, now); // a live reading: the plugin got it from the unit
            self.fresh.entry(device.to_string()).or_default().insert(leaf.to_string(), now);
        }
        if unit && !self.trusted(device, now) {
            return; // dead or unproven: the rig holds it, nothing is kept
        }
        self.dirty.insert(device.to_string());
        if self.records(device) {
            if !retained && self.keep_value(device, leaf, text.as_deref(), now) {
                if let Some(st) = &mut self.store {
                    st.read(now, device, leaf, text.as_deref());
                    self.count("reads", 1);
                }
            }
            self.attend(now, device, leaf, text.as_deref());
        }
    }

    /// The state word a state-like leaf carries, lower-cased, or None.
    pub fn state_word(&self, leaf: &str, text: Option<&str>) -> Option<String> {
        let text = text?;
        let last = leaf.rsplit('/').next().unwrap_or(leaf).to_lowercase();
        if !self.s.state_leaves.contains(&last) {
            return None;
        }
        let value = text.trim();
        let word = match serde_json::from_str::<Value>(value) {
            Ok(Value::Object(o)) => o.get("status").or_else(|| o.get("state")).and_then(Value::as_str).map(String::from),
            Ok(Value::String(s)) => Some(s),
            Ok(_) => None,
            Err(_) => Some(value.to_string()),
        }?;
        let w = word.trim().to_lowercase();
        if w.is_empty() { None } else { Some(w) }
    }

    fn attend(&mut self, now: f64, device: &str, leaf: &str, text: Option<&str>) {
        let Some(word) = self.state_word(leaf, text) else { return };
        let key = (device.to_string(), leaf.to_string());
        let was = self.states.insert(key, word.clone());
        if slots::state_tone(&word) != "dead" || was.as_deref().map(|w| slots::state_tone(w) == "dead").unwrap_or(false) {
            return;
        }
        if let Some(st) = &mut self.store {
            st.attention(now, device, leaf, &word, was.as_deref());
        }
        self.count("attention", 1);
        self.fill("Attention", json!({"device": device, "leaf": leaf, "word": word, "was": was, "ts": now}));
    }

    /// One NAB ALL snapshot: every setting it read goes into the rig at once,
    /// one read row holds the whole snapshot, and the rig is written now.
    pub fn nabbed(&mut self, device: &str, leaves: &BTreeMap<String, LeafValue>, command: &str, now: f64) {
        if !self.kept(device) {
            return; // KILLed: an answer still in flight when K was pressed is not kept
        }
        self.prove(device, now); // an asker's answer IS the unit speaking
        let f = self.fresh.entry(device.to_string()).or_default();
        for k in leaves.keys().cloned().collect::<Vec<_>>() {
            f.insert(k, now);
        }
        let rig = self.rigs.entry(device.to_string()).or_default();
        rig.retain(|k, _| !k.starts_with("Nab/") || leaves.contains_key(k));
        rig.extend(leaves.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.has_readings.insert(device.to_string());
        if let Some(doc) = self.kept_doc(device, leaves, command, now) {
            if let Some(st) = &mut self.store {
                st.read(now, device, "Nab", Some(&doc));
                self.count("reads", 1);
            }
        }
        self.count("nabs", 1);
        self.write_rig(device, now);
        self.dirty.remove(device);
        self.commit();
    }

    /// One trace round: every shown channel's Trace/<channel> leaf at once, a
    /// channel no longer shown taken away, the rig written at that moment.
    pub fn traced(&mut self, device: &str, leaves: &BTreeMap<String, String>, now: f64) {
        if !self.kept(device) {
            return; // KILLed: an answer still in flight when K was pressed is not kept
        }
        self.prove(device, now); // an asker's answer IS the unit speaking
        let f = self.fresh.entry(device.to_string()).or_default();
        for k in leaves.keys().cloned().collect::<Vec<_>>() {
            f.insert(k, now);
        }
        let rig = self.rigs.entry(device.to_string()).or_default();
        // a capture without its zoom ladder keeps the last ladder's shots (they are timestamped)
        let laddered = leaves.keys().any(|l| l.starts_with("Trace/Zoom/"));
        rig.retain(|k, _| !k.starts_with("Trace/") || leaves.contains_key(k) || (!laddered && k.starts_with("Trace/Zoom/")));
        rig.extend(leaves.iter().map(|(k, v)| (k.clone(), LeafValue::Text(v.clone()))));
        let kept: Vec<(&String, &String)> = leaves.iter().filter(|(l, t)| self.keep_value(device, l, Some(t), now)).collect();
        if let Some(st) = &mut self.store {
            for (leaf, text) in &kept {
                st.read(now, device, leaf, Some(text));
            }
            self.count("reads", kept.len() as u64);
        }
        self.count("traces", leaves.len() as u64);
        self.write_rig(device, now);
        self.dirty.remove(device);
        self.commit();
    }

    /// One READ ALWAYS answer: its fields as Reading/<endpoint>/<field>, one read row.
    pub fn landed(&mut self, device: &str, leaves: &BTreeMap<String, LeafValue>, command: &str, now: f64) {
        if !self.kept(device) {
            return; // KILLed: an answer still in flight when K was pressed is not kept
        }
        self.prove(device, now); // an asker's answer IS the unit speaking
        let f = self.fresh.entry(device.to_string()).or_default();
        for k in leaves.keys().cloned().collect::<Vec<_>>() {
            f.insert(k, now);
        }
        let rig = self.rigs.entry(device.to_string()).or_default();
        rig.extend(leaves.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.has_readings.insert(device.to_string());
        if let Some(doc) = self.kept_doc(device, leaves, command, now) {
            if let Some(st) = &mut self.store {
                st.read(now, device, "Read", Some(&doc));
                self.count("reads", 1);
            }
        }
        self.write_rig(device, now);
        self.dirty.remove(device);
        self.commit();
    }

    /// One ROUND ROBIN answer: `Reading/RoundRobin/<FUNC>`, one read row; the
    /// first answer of a function on a unit is a winner in nab_known.
    pub fn rounded(&mut self, device: &str, leaf: &str, value: LeafValue, query: Option<&str>, now: f64) {
        if !self.kept(device) {
            return; // KILLed: an answer still in flight when K was pressed is not kept
        }
        self.prove(device, now); // an asker's answer IS the unit speaking
        let f = self.fresh.entry(device.to_string()).or_default();
        for k in vec![leaf.to_string()] {
            f.insert(k, now);
        }
        let body = value.text();
        self.rigs.entry(device.to_string()).or_default().insert(leaf.to_string(), value);
        self.has_readings.insert(device.to_string());
        let keep = self.keep_value(device, leaf, Some(&body), now);
        if let Some(st) = &mut self.store {
            if keep {
                st.read(now, device, leaf, Some(&body));
            }
            if let Some(q) = query {
                st.learn_if_new(device, q, now);
            }
        }
        self.count("round_robin", 1);
        self.write_rig(device, now);
        self.commit();
    }

    /// One asker's snapshot as the read row that holds it: only the leaves `keep_value`
    /// keeps (a muted one only when it changed, or for its hourly proof); None when none is.
    fn kept_doc(&mut self, device: &str, leaves: &BTreeMap<String, LeafValue>, command: &str, now: f64) -> Option<String> {
        let mut kept = serde_json::Map::new();
        for (k, v) in leaves {
            let text = v.text();
            if self.keep_value(device, k, Some(&text), now) {
                kept.insert(k.clone(), Value::String(text));
            }
        }
        (!kept.is_empty() || leaves.is_empty()).then(|| json!({"command": command, "leaves": kept}).to_string())
    }

    /// Write one device's rig row, unless it is the same as the last.
    pub fn write_rig(&mut self, device: &str, now: f64) {
        if !self.kept(device) {
            return; // KILLed: an answer still in flight when K was pressed is not kept
        }
        if !self.trusted(device, now) {
            return; // TRUST: no rig of a unit not proven alive
        }
        let mut rig = self.rigs.get(device).cloned().unwrap_or_default();
        if topic::is_unit(device) {
            // only values proven within trust_s — a retained value from before it died is not a reading
            let fresh = self.fresh.get(device);
            let trust = self.s.trust_s;
            rig.retain(|leaf, _| !is_data_leaf(leaf) || fresh.and_then(|f| f.get(leaf)).map(|t| now - t <= trust).unwrap_or(false));
        }
        let fp = rig::fingerprint(&rig);
        if self.written.get(device).map(|w| w.1 == fp).unwrap_or(false) {
            return;
        }
        let snap = rig::snapshot(device, now, &rig);
        if let Some(st) = &mut self.store {
            st.rig(now, device, snap.readings, &rig::pack(&snap));
        }
        self.count("rigs", 1);
        if self.has_readings.contains(device) && rig::json_len(&rig) <= self.s.max_rig_publish_bytes {
            self.fill("Rig", json!({"device": device, "ts": now, "rig": rig::as_json(&rig)}));
        }
        self.written.insert(device.to_string(), (now, fp, rig));
    }

    /// Write a rig row for every device that changed; restate the slots when asked.
    pub fn flush(&mut self, now: f64) {
        let mut due = BTreeSet::new();
        for device in &self.dirty {
            let every = if self.has_readings.contains(device) { self.s.rig_every_s } else { self.s.rig_other_every_s };
            if self.written.get(device).map(|w| now - w.0 >= every - 1e-6).unwrap_or(true) {
                due.insert(device.clone());
            }
        }
        for d in &due {
            self.dirty.remove(d);
        }
        for device in &due {
            if self.records(device) {
                self.write_rig(device, now);
            }
        }
        let restate = std::mem::replace(&mut self.restate, false);
        if restate && self.online {
            let again: Vec<(String, f64, Rig)> = self
                .written
                .iter()
                .filter(|(d, w)| self.has_readings.contains(*d) && !due.contains(*d) && rig::json_len(&w.2) <= self.s.max_rig_publish_bytes)
                .map(|(d, w)| (d.clone(), w.0, w.2.clone()))
                .collect();
            for (device, ts, rig) in again {
                self.fill("Rig", json!({"device": device, "ts": ts, "rig": rig::as_json(&rig)}));
            }
        }
        self.say_qualified(now, restate);
        if restate && self.online {
            if let Some(path) = self.setups.clone() {
                for doc in store::latest_setups(&path) {
                    if let Ok(v) = serde_json::from_str::<Value>(&doc) {
                        self.fill("Setup", v);
                    }
                }
            }
        }
        if now - self.last_prune > 3600.0 {
            let (r, k) = (self.s.keep_reads_days, self.s.keep_days);
            if let Some(st) = &mut self.store {
                st.prune(now, r, k);
            }
            self.last_prune = now;
        }
        self.commit();
    }

    /// `Captures/Qualified/<device>` for each device whose nab_known changed:
    /// every query it answered alone, and every one it refused.
    fn say_qualified(&mut self, now: f64, restate: bool) {
        if !self.online {
            return;
        }
        let Some(st) = &self.store else { return };
        let marks = st.known_marks();
        if restate {
            self.qualified.clear();
        }
        for (device, count, newest) in marks {
            if self.qualified.get(&device) == Some(&(count, newest)) {
                continue;
            }
            let rows = self.store.as_ref().map(|s| s.known_sorted(&device)).unwrap_or_default();
            let doc = json!({
                "device": device,
                "ts": if newest != 0.0 { newest } else { now },
                "winners": rows.iter().filter(|r| r.1).map(|r| r.0.clone()).collect::<Vec<_>>(),
                "losers": rows.iter().filter(|r| !r.1).map(|r| json!({"command": r.0, "why": r.2})).collect::<Vec<_>>(),
            });
            if self.fill("Qualified", doc).is_some() {
                self.qualified.insert(device, (count, newest));
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::topic::PROTOCOLS_ROOT;

    pub fn recorder() -> Recorder {
        let mut r = Recorder::new(Settings::defaults(), Some(Store::memory()));
        r.online = true;
        r
    }

    pub fn t(rest: &str) -> String {
        format!("{PROTOCOLS_ROOT}/{rest}")
    }

    fn rows(r: &Recorder, sql: &str) -> i64 {
        r.store.as_ref().unwrap().count(sql)
    }

    #[test]
    fn every_live_read_is_kept_with_its_time() {
        let mut r = recorder();
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.5", false);
        r.ingest(2.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.6", false);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM reads"), 2);
    }

    #[test]
    fn a_retained_replay_seeds_the_rig_but_is_not_a_read() {
        let mut r = recorder();
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.5", true);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM reads"), 0);
        assert_eq!(r.rigs["visa/DMM/34401A/Dev7"]["Reading/volts"], LeafValue::Text("1.5".into()));
    }

    #[test]
    fn a_data_recorder_keeps_nothing_of_a_device_without_data() {
        let mut r = recorder();
        r.ingest(1.0, "nic/eth0", "counters", b"{}", false);
        r.ingest(1.0, "nic/eth0", "status", b"offline", false);
        r.flush(20.0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM reads"), 0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM rigs"), 0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM attention"), 0);
    }

    #[test]
    fn the_rig_is_written_only_when_it_changed_and_broadcast_with_readings() {
        let mut r = recorder();
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.5", false);
        r.flush(20.0);
        r.ingest(21.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.5", false);
        r.flush(40.0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM rigs"), 1);
        let rig_slots: Vec<_> = r.out.iter().filter(|o| o.topic.contains("/Captures/Rig/")).collect();
        assert_eq!(rig_slots.len(), 1);
        assert!(rig_slots[0].retain);
        assert!(rig_slots[0].topic.ends_with("/Captures/Rig/visa-DMM-34401A-Dev7"));
        let doc: Value = serde_json::from_slice(&rig_slots[0].payload).unwrap();
        assert_eq!(doc["rig"]["Reading/volts"], "1.5");
    }

    #[test]
    fn a_rig_is_stored_as_the_contracts_snapshot() {
        let mut r = recorder();
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.5", false);
        r.flush(20.0);
        let state: Vec<u8> = r.store.as_ref().unwrap().db.query_row("SELECT state FROM rigs", [], |row| row.get(0)).unwrap();
        let rig = rig::unpack(&state).unwrap();
        assert_eq!(rig["Reading/volts"], LeafValue::Text("1.5".into()));
    }

    #[test]
    fn a_device_without_readings_is_rigged_on_the_slow_cadence() {
        let mut r = recorder();
        r.s.record_other = true;
        r.ingest(1.0, "nic/eth0", "rx", b"1", false);
        r.flush(10.0);
        r.ingest(11.0, "nic/eth0", "rx", b"2", false);
        r.flush(20.0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM rigs"), 1);
        r.flush(311.0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM rigs"), 2);
        assert!(!r.out.iter().any(|o| o.topic.contains("/Captures/Rig/")), "no readings: stored, not broadcast");
    }

    #[test]
    fn an_empty_payload_removes_the_leaf() {
        let mut r = recorder();
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1.5", false);
        r.ingest(2.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"", false);
        assert!(!r.rigs["visa/DMM/34401A/Dev7"].contains_key("Reading/volts"));
    }

    #[test]
    fn turning_dead_is_attention_once_per_transition() {
        let mut r = recorder();
        let d = "visa/DMM/34401A/Dev7";
        r.ingest(1.0, d, "Reading/volts", b"1", false);
        r.ingest(2.0, d, "status", b"offline", false);
        r.ingest(3.0, d, "status", b"offline", false);
        r.ingest(4.0, d, "status", b"{\"status\": \"online\"}", false);
        r.ingest(5.0, d, "status", b"\"offline\"", false);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM attention"), 2);
        assert_eq!(r.out.iter().filter(|o| o.topic.contains("/Captures/Attention/")).count(), 2);
    }

    #[test]
    fn a_restart_does_not_flag_an_already_dead_device_again() {
        let mut r = recorder();
        let d = "visa/DMM/34401A/Dev7";
        r.ingest(1.0, d, "Reading/volts", b"1", false);
        r.ingest(2.0, d, "status", b"offline", false);
        let store = r.store.take();
        let mut again = Recorder::new(Settings::defaults(), store);
        again.has_readings.insert(d.into());
        again.ingest(3.0, d, "status", b"offline", false);
        assert_eq!(again.store.as_ref().unwrap().count("SELECT COUNT(*) FROM attention"), 1);
    }

    #[test]
    fn the_hourly_self_test_and_calibration_are_kept_for_good_once_per_hour() {
        let mut r = recorder();
        let d = "visa/DMM/34401A/DevttyUSB1";
        let doc = |hour: &str, count: i64| format!(
            r#"{{"verdict":"pass","hour":"{hour}","calibration":{{"count":{count},"last":null}}}}"#);
        r.ingest(1.0, d, "SelfTest", doc("2026-11-07T04:00:00.000Z", 35).as_bytes(), false);
        r.ingest(2.0, d, "SelfTest", doc("2026-11-07T04:00:00.000Z", 35).as_bytes(), true); // retained again: same hour
        r.ingest(3600.0, d, "SelfTest", doc("2026-11-07T05:00:00.000Z", 36).as_bytes(), false);
        r.flush(3610.0);
        let years = 3610.0 + 3.0 * 365.0 * 86400.0;
        r.ingest(years, d, "Reading/volts", b"1", false);
        r.flush(years + 10.0); // everything else is pruned by now
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM selftests"), 2, "one per hour, never pruned");
        let kept = r.store.as_ref().unwrap().self_tests(d);
        assert_eq!(kept[0].0, "2026-11-07T05:00:00.000Z");
        assert_eq!(kept[0].4, Some(36));
    }

    #[test]
    fn old_rows_are_pruned_after_keep_days() {
        let mut r = recorder();
        let d = "visa/DMM/34401A/Dev7";
        r.ingest(1.0, d, "Reading/volts", b"1", false);
        r.flush(10.0);
        let later = 10.0 + 8.0 * 86400.0;
        r.ingest(later, d, "Reading/volts", b"2", false);
        r.flush(later + 10.0);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM rigs"), 1);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM reads"), 1);
    }

    #[test]
    fn a_huge_payload_is_cut() {
        let mut r = recorder();
        r.s.max_value_bytes = 10;
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/x", &[b'a'; 100], false);
        assert_eq!(r.rigs["visa/DMM/34401A/Dev7"]["Reading/x"], LeafValue::Text("a".repeat(10)));
    }

    #[test]
    fn a_picture_is_stored_once_and_referenced() {
        let mut r = recorder();
        let d = "visa/Oscilloscope/54641D/Dev7";
        let env = json!({"command": ":DISP:DATA?", "block": {"bytes": 3, "format": "bmp", "base64": "AAEC"}}).to_string();
        let (e, p) = r.picture(1.0, d, env.clone().into_bytes());
        let (_e2, _p2) = r.picture(2.0, d, env.into_bytes());
        assert!(e.unwrap()["block"]["sha"].is_string());
        assert!(String::from_utf8(p).unwrap().contains("\"sha\""));
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM blobs"), 1);
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM screens"), 2);
        assert!(r.has_readings.contains(d));
    }

    #[test]
    fn stacked_answers_split_outside_quotes() {
        assert_eq!(split_answers("\"VOLT\";+1.0E+01;1"), vec!["\"VOLT\"", "+1.0E+01", "1"]);
        assert_eq!(split_answers("\"HP;34401A\";2"), vec!["\"HP;34401A\"", "2"]);
    }

    #[test]
    fn qualified_fills_its_slot_when_nab_known_changes_and_only_then() {
        let mut r = recorder();
        r.store.as_mut().unwrap().learn("visa/DMM/34401A/Dev7", ":FUNC?", true, None, 5.0);
        r.store.as_mut().unwrap().learn("visa/DMM/34401A/Dev7", ":BAD?", false, Some("refused: -113"), 6.0);
        r.flush(10.0);
        r.flush(20.0);
        let q: Vec<_> = r.out.iter().filter(|o| o.topic.contains("/Captures/Qualified/")).collect();
        assert_eq!(q.len(), 1);
        let doc: Value = serde_json::from_slice(&q[0].payload).unwrap();
        assert_eq!(doc["winners"], json!([":FUNC?"]));
        assert_eq!(doc["losers"][0]["command"], ":BAD?");
    }

    #[test]
    fn a_reconnect_says_every_slot_again() {
        let mut r = recorder();
        let d = "visa/DMM/34401A/Dev7";
        r.ingest(1.0, d, "Reading/volts", b"1", false);
        r.store.as_mut().unwrap().learn(d, ":FUNC?", true, None, 5.0);
        r.flush(20.0);
        r.out.clear();
        r.flush(40.0);
        assert!(r.out.is_empty(), "nothing changed, nothing said");
        r.restate = true;
        r.flush(60.0);
        assert_eq!(r.out.iter().filter(|o| o.topic.contains("/Captures/Rig/")).count(), 1);
        assert_eq!(r.out.iter().filter(|o| o.topic.contains("/Captures/Qualified/")).count(), 1);
    }

    #[test]
    fn a_document_that_does_not_fill_its_slot_is_refused_not_published() {
        let mut r = recorder();
        assert_eq!(r.fill("Rig", json!({"device": "x"})), None);
        assert!(r.out.is_empty());
        assert!(r.note.contains("Rig slot not filled"));
    }

    #[test]
    fn without_a_bus_nothing_is_said() {
        let mut r = recorder();
        r.online = false;
        r.ingest(1.0, "visa/DMM/34401A/Dev7", "Reading/volts", b"1", false);
        r.flush(20.0);
        assert!(r.out.is_empty());
        assert_eq!(rows(&r, "SELECT COUNT(*) FROM rigs"), 1);
    }
}
