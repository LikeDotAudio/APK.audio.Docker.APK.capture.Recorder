// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! 🔁 REPEATING READINGS — the recorder knows when it keeps storing the same thing.
//!
//! The owner (2026-11-12): "the recorder should be aware that its values are repeating and
//! suggest muting the record of it … and maybe even shrinks the NAB command". A serial
//! 34401A's Get_Math_Stats came back +0.00000000E+00 every five seconds, all day, and a
//! unit in and out of its gap left NULL after NULL.
//!
//!   REPEATING  one (device, data leaf) whose stored value was THE SAME `repeat_count`
//!              times in a row (config.ini, 10). A NULL is a value too: ten NULLs repeat.
//!              "The same" is the reading's value, not its envelope: a plugin's
//!              `{"value": "+0.00000000E+00", "ts": …}` and the recorder's own
//!              `{"value": 0, "unit": …, "command": …}` are both 0 (`same_key`), and
//!              the same value seen twice within DEDUPE_S (the reader's answer and the
//!              plugin's publish of it) is one reading, not two.
//!   SUGGEST    the recorder SAYS so and does nothing about it: retained on
//!              topic::REPEATS_TOPIC (and `repeats` in its status), and one retained
//!              ProblemRecord per unit, `capture_reading_repeating`, refreshed while it
//!              lasts, cleared when it ends, fading on its own (ttl) if the recorder dies.
//!   MUTE       pressed by a person (topic::MUTE_TOPIC, from the Capture Timeline or the
//!              OS Recording page), kept in the `muted` table: the reading is still read
//!              and still shown live (the rig), but a row is stored only when its value
//!              CHANGES, plus one every `mute_proof_every_s` (an hour) as proof it is
//!              alive. And it leaves the stacks: NAB ALL and READ ALWAYS ask it ALONE,
//!              every `mute_ask_every_s`, ROUND ROBIN cycles to it that often — so a
//!              change is still caught. UNMUTE restores normal storage at once.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use apkaudio_contracts::report;
use serde_json::{json, Value};

use crate::config::Settings;
use crate::recorder::{cut, is_data_leaf, Recorder};
use crate::topic::{is_unit, MUTE_TOPIC, REPEATS_TOPIC};

/// The same value twice within this is one reading heard twice (an asker's answer and the
/// plugin's own publish of it arrive milliseconds apart), not a repeat.
pub const DEDUPE_S: f64 = 0.5;
/// While a unit keeps repeating, its problem record is said again this often (well inside its ttl).
pub const PROBLEM_EVERY_S: f64 = 300.0;
pub const PROBLEM_CODE: &str = "capture_reading_repeating";
pub const SOURCE: &str = "capture-recorder";

/// What "the same stored value" compares: None for a NULL; a JSON envelope's `value`
/// (a number canonical, so `+0.00000000E+00` == `0`); any other object without its time
/// stamps; else the text itself, trimmed.
pub fn same_key(text: Option<&str>) -> Option<String> {
    // 15 significant digits (a JSON parser's last-bit noise is not a change — an instrument
    // says at most ~10), shortest form: 0, 1.5, 9.9e37 (SCPI's overload), 1e-5
    fn number(n: f64) -> String {
        let n = format!("{n:.14e}").parse::<f64>().unwrap_or(n) + 0.0;
        if n != 0.0 && (n.abs() >= 1e6 || n.abs() < 1e-4) { format!("{n:e}") } else { format!("{n}") }
    }
    fn canon(v: &Value) -> String {
        match v {
            Value::String(s) => {
                let s = s.trim().trim_matches('"').trim();
                match s.parse::<f64>() {
                    Ok(n) if n.is_finite() => number(n),
                    _ => s.to_string(),
                }
            }
            Value::Number(n) => n.as_f64().map(number).unwrap_or_else(|| n.to_string()),
            other => other.to_string(),
        }
    }
    let t = text?.trim();
    Some(match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(mut o)) => match o.get("value") {
            Some(v) => canon(v),
            None => {
                for k in ["ts", "time", "timestamp"] {
                    o.remove(k);
                }
                Value::Object(o).to_string()
            }
        },
        Ok(v) => canon(&v),
        Err(_) => canon(&Value::String(t.to_string())),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub key: Option<String>,
    pub n: u32,
    pub since: f64,
    pub last: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mute {
    pub since: f64,
    pub why: String,
    pub by: String,
    /// (value key, ts) of the last row kept while muted; None = not known yet (stored next).
    pub stored: Option<(Option<String>, f64)>,
}

/// A unit's raised problem: (first raised ms, count, when last said, the leaves it named).
type Raised = (i64, u64, f64, Vec<String>);

pub struct Repeats {
    pub repeat_count: u32,
    pub proof_every_s: f64,
    pub ask_every_s: f64,
    pub problem_ttl_s: u64,
    runs: HashMap<(String, String), Run>,
    pub muted: BTreeMap<(String, String), Mute>,
    /// The summary last published (without its ts): said again only when it changed.
    said: Option<Value>,
    raised: BTreeMap<String, Raised>,
    /// Rows a mute kept out of the file since the start.
    pub skipped: u64,
}

fn k(device: &str, leaf: &str) -> (String, String) {
    (device.to_string(), leaf.to_string())
}

impl Repeats {
    pub fn new(s: &Settings) -> Self {
        Repeats {
            repeat_count: s.repeat_count.max(2),
            proof_every_s: s.mute_proof_every_s,
            ask_every_s: s.mute_ask_every_s,
            problem_ttl_s: s.repeat_problem_ttl_s,
            runs: HashMap::new(),
            muted: BTreeMap::new(),
            said: None,
            raised: BTreeMap::new(),
            skipped: 0,
        }
    }

    pub fn is_muted(&self, device: &str, leaf: &str) -> bool {
        self.muted.contains_key(&k(device, leaf))
    }

    /// The muted leaves of one unit.
    pub fn muted_of(&self, device: &str) -> BTreeSet<String> {
        self.muted.keys().filter(|(d, _)| d == device).map(|(_, l)| l.clone()).collect()
    }

    pub fn run(&self, device: &str, leaf: &str) -> Option<&Run> {
        self.runs.get(&k(device, leaf))
    }

    /// One value about to be stored: counted into its run. True when it is to be STORED —
    /// always, unless the reading is muted and neither changed nor due its hourly proof.
    pub fn observe(&mut self, device: &str, leaf: &str, text: Option<&str>, now: f64) -> bool {
        let key = same_key(text);
        let run = self.runs.entry(k(device, leaf)).or_insert_with(|| Run { key: key.clone(), n: 0, since: now, last: f64::MIN });
        if run.n > 0 && run.key == key {
            if now - run.last >= DEDUPE_S {
                run.n = run.n.saturating_add(1);
            }
        } else {
            *run = Run { key: key.clone(), n: 1, since: now, last: now };
        }
        run.last = now;
        let Some(m) = self.muted.get_mut(&k(device, leaf)) else { return true };
        let keep = match &m.stored {
            None => true,
            Some((was, at)) => *was != key || now - at >= self.proof_every_s,
        };
        if keep {
            m.stored = Some((key, now));
        } else {
            self.skipped += 1;
        }
        keep
    }

    /// True when it was not muted before.
    pub fn mute(&mut self, device: &str, leaf: &str, now: f64, why: &str, by: &str, stored: Option<(Option<String>, f64)>) -> bool {
        let fresh = !self.is_muted(device, leaf);
        if fresh {
            self.muted.insert(k(device, leaf), Mute { since: now, why: why.to_string(), by: by.to_string(), stored });
        }
        fresh
    }

    /// True when it was muted. The run starts again: it has to repeat anew to be suggested.
    pub fn unmute(&mut self, device: &str, leaf: &str) -> bool {
        self.runs.remove(&k(device, leaf));
        self.muted.remove(&k(device, leaf)).is_some()
    }

    /// (device, leaf, run) of every reading repeating now and not muted, by device and leaf.
    pub fn repeating(&self) -> Vec<(&str, &str, &Run)> {
        let mut out: Vec<(&str, &str, &Run)> = self.runs.iter()
            .filter(|(key, r)| r.n >= self.repeat_count && !self.muted.contains_key(*key))
            .map(|((d, l), r)| (d.as_str(), l.as_str(), r))
            .collect();
        out.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        out
    }

    /// The recorder's word on it: what the pages read (they ask nothing themselves).
    pub fn summary(&self) -> Value {
        let shown = |key: &Option<String>| key.as_deref().map(|v| Value::String(cut(v, 80))).unwrap_or(Value::Null);
        json!({
            "repeat_count": self.repeat_count,
            "proof_every_s": self.proof_every_s,
            "ask_every_s": self.ask_every_s,
            "repeating": self.repeating().into_iter().map(|(d, l, r)| json!({
                "device": d, "leaf": l, "value": shown(&r.key), "count": r.n, "since": r.since, "last": r.last,
            })).collect::<Vec<_>>(),
            "muted": self.muted.iter().map(|((d, l), m)| {
                let run = self.runs.get(&k(d, l));
                json!({"device": d, "leaf": l, "since": m.since, "why": m.why, "by": m.by,
                       "value": run.map(|r| shown(&r.key)).unwrap_or(Value::Null),
                       "stored_at": m.stored.as_ref().map(|s| s.1)})
            }).collect::<Vec<_>>(),
            "skipped": self.skipped,
        })
    }

    /// Say the summary again at the next chance (a reconnect: the broker may have lost it).
    pub fn forget_said(&mut self) {
        self.said = None;
    }
}

/// `{device, leaf, on, by, why}` from a MUTE_TOPIC payload; None when unreadable or not a unit's data leaf.
pub fn mute_request(payload: &[u8]) -> Option<(String, String, bool, String, String)> {
    let v: Value = serde_json::from_slice(payload).ok()?;
    let s = |key: &str| v.get(key).and_then(Value::as_str).map(|x| x.trim().to_string()).unwrap_or_default();
    let (device, leaf) = (s("device"), s("leaf"));
    if !is_unit(&device) || !is_data_leaf(&leaf) {
        return None;
    }
    let on = v.get("on").and_then(Value::as_bool).unwrap_or(false);
    let by = cut(&s("by"), 64);
    let why = cut(&s("why"), 200);
    Some((device, leaf, on, if by.is_empty() { "someone".into() } else { by }, why))
}

impl Recorder {
    /// The mutes the file holds, back in memory (the start).
    pub fn load_mutes(&mut self) {
        let rows = self.store.as_ref().map(|st| st.mutes()).unwrap_or_default();
        for (device, leaf, since, why, by) in rows {
            let stored = self.store.as_ref().and_then(|st| st.last_value(&device, &leaf)).map(|(v, ts)| (same_key(v.as_deref()), ts));
            self.repeats.mute(&device, &leaf, since, &why, &by, stored);
        }
    }

    /// THE GATE ON STORING: whether this value of this leaf is written to `reads` now.
    /// Every data leaf is counted into its run; only a muted one is ever held back.
    pub fn keep_value(&mut self, device: &str, leaf: &str, text: Option<&str>, now: f64) -> bool {
        if !is_data_leaf(leaf) {
            return true;
        }
        let keep = self.repeats.observe(device, leaf, text, now);
        if !keep {
            self.count("muted", 1);
        }
        keep
    }

    /// A MUTE / UNMUTE off the bus. True when something changed.
    pub fn mute_command(&mut self, payload: &[u8], retained: bool, now: f64) -> bool {
        if retained {
            return false; // never retained: the `muted` table is the record (topic::MUTE_TOPIC)
        }
        let Some((device, leaf, on, by, why)) = mute_request(payload) else {
            self.note = format!("a mute on {MUTE_TOPIC} that names no unit's data leaf was ignored");
            return false;
        };
        let changed = if on {
            let why = if why.is_empty() {
                match self.repeats.run(&device, &leaf) {
                    Some(r) if r.n >= self.repeats.repeat_count => format!("repeating ×{}", r.n),
                    _ => "muted by hand".to_string(),
                }
            } else { why };
            let stored = self.store.as_ref().and_then(|st| st.last_value(&device, &leaf)).map(|(v, ts)| (same_key(v.as_deref()), ts));
            let fresh = self.repeats.mute(&device, &leaf, now, &why, &by, stored);
            if fresh {
                if let Some(st) = &mut self.store {
                    st.mute(&device, &leaf, now, &why, &by);
                }
            }
            fresh
        } else {
            let was = self.repeats.unmute(&device, &leaf);
            if was {
                if let Some(st) = &mut self.store {
                    st.unmute(&device, &leaf);
                }
            }
            was
        };
        if changed {
            println!("   {} [capture-recorder] {} {device} {leaf} (by {by})", if on { "🔇" } else { "🔊" },
                     if on { "MUTE: changes only, asked alone on the slow cadence:" } else { "UNMUTE: stored as normal again:" });
        }
        changed
    }

    /// The summary (retained on REPEATS_TOPIC, when it changed) and one problem record per
    /// unit that repeats: raised, refreshed every PROBLEM_EVERY_S while it lasts, cleared when it ends.
    pub fn say_repeats(&mut self, now: f64) {
        if !self.online {
            return;
        }
        let summary = self.repeats.summary();
        if self.repeats.said.as_ref() != Some(&summary) {
            let mut doc = summary.clone();
            doc["ts"] = json!(now);
            self.publish(REPEATS_TOPIC.to_string(), doc.to_string().into_bytes(), true);
            self.repeats.said = Some(summary);
        }
        let mut units: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (d, l, r) in self.repeats.repeating() {
            let v = r.key.as_deref().map(|v| cut(v, 40)).unwrap_or_else(|| "NULL".into());
            units.entry(d.to_string()).or_default().push(format!("{l} ×{} = {v}", r.n));
        }
        let now_ms = (now * 1000.0) as i64;
        let ttl = self.repeats.problem_ttl_s.max(1);
        for (device, said) in &units {
            let leaves: Vec<String> = said.iter().map(|x| x.split(" ×").next().unwrap_or("").to_string()).collect();
            let was = self.repeats.raised.get(device).cloned();
            if let Some((_, _, at, named)) = &was {
                if *named == leaves && now - at < PROBLEM_EVERY_S {
                    continue;
                }
            }
            let detail = format!("{} reading(s) stored with the same value {}+ times in a row — mute to keep changes only: {}",
                                 said.len(), self.repeats.repeat_count, said.join("; "));
            let mut p = report::problem_record(SOURCE, PROBLEM_CODE, now_ms).subject(device).detail(&detail).ttl_s(ttl);
            if let Some((raised_ms, count, _, _)) = &was {
                p = p.again(*raised_ms, *count);
            }
            let m = p.message();
            self.publish(m.topic, m.payload.into_bytes(), true);
            let count = was.as_ref().map(|w| w.1 + 1).unwrap_or(1);
            let raised_ms = was.as_ref().map(|w| w.0).unwrap_or(now_ms);
            if was.is_none() {
                let line = report::log_line(SOURCE, "warn", &format!("{device}: {} — mute it?", said.join("; ")), now_ms)
                    .code(PROBLEM_CODE).subject(device).message();
                self.publish(line.topic, line.payload.into_bytes(), false);
                println!("   🔁 [capture-recorder] {device} repeats: {}", said.join("; "));
            }
            self.repeats.raised.insert(device.clone(), (raised_ms, count, now, leaves));
        }
        let ended: Vec<String> = self.repeats.raised.keys().filter(|d| !units.contains_key(*d)).cloned().collect();
        for device in ended {
            self.repeats.raised.remove(&device);
            let m = report::clear_problem(SOURCE, PROBLEM_CODE, Some(&device));
            self.publish(m.topic, Vec::new(), true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::tests::recorder;

    const D: &str = "visa/DMM/34401A/DevttyUSB3";
    const L: &str = "Reading/Get_Math_Stats/minimum";

    fn rows(r: &Recorder, leaf: &str) -> i64 {
        r.store.as_ref().unwrap().count(&format!("SELECT COUNT(*) FROM reads WHERE leaf='{leaf}'"))
    }

    fn plugin(v: &str, ts: &str) -> String {
        format!(r#"{{"origin":"visa:34401A","schemaVersion":1.0,"ts":"{ts}","value":"{v}"}}"#)
    }

    #[test]
    fn the_same_value_is_the_readings_value_not_its_envelope() {
        assert_eq!(same_key(Some(&plugin("+0.00000000E+00", "a"))), same_key(Some(&plugin("+0.00000000E+00", "b"))));
        assert_eq!(same_key(Some(&plugin("+0.00000000E+00", "a"))), same_key(Some(r#"{"value":0,"unit":"","command":":CALC:AVER:MIN?"}"#)));
        assert_eq!(same_key(Some("-0.0")), same_key(Some("0")));
        assert_eq!(same_key(Some("+9.90000000E+37")).as_deref(), Some("9.9e37"), "an overload reads as one");
        assert_eq!(same_key(Some(r#"{"value":9.9e37}"#)), same_key(Some("+9.90000000E+37")));
        assert_ne!(same_key(Some("1.5")), same_key(Some("1.6")));
        assert_eq!(same_key(None), None);
        assert_ne!(same_key(Some("")), None, "an empty text is a value, a NULL is not");
        assert_eq!(same_key(Some(r#"{"ts":1,"x":2}"#)), same_key(Some(r#"{"ts":9,"x":2}"#)));
    }

    #[test]
    fn ten_of_the_same_in_a_row_is_repeating_and_a_change_starts_again() {
        let mut r = recorder();
        for i in 0..9 {
            r.ingest(i as f64 * 5.0, D, L, plugin("+0.00000000E+00", &i.to_string()).as_bytes(), false);
        }
        assert!(r.repeats.repeating().is_empty(), "nine is not ten");
        r.ingest(45.0, D, L, plugin("+0.00000000E+00", "9").as_bytes(), false);
        let rep = r.repeats.repeating();
        assert_eq!(rep.len(), 1);
        assert_eq!((rep[0].0, rep[0].1, rep[0].2.n), (D, L, 10));
        r.ingest(50.0, D, L, plugin("+1.0E-03", "x").as_bytes(), false);
        assert!(r.repeats.repeating().is_empty());
        assert_eq!(rows(&r, L), 11, "suggesting stores everything still");
    }

    #[test]
    fn a_run_of_nulls_repeats_too() {
        let mut r = recorder();
        r.ingest(0.0, D, "Reading/other", b"1", false); // proven alive: a NULL of it is recorded
        for i in 0..10 {
            r.ingest(1.0 + i as f64, D, "Reading/meter_reading/value", b"", false);
        }
        let rep = r.repeats.repeating();
        assert_eq!(rep.len(), 1);
        assert_eq!(rep[0].2.key, None);
        assert_eq!(r.repeats.summary()["repeating"][0]["value"], Value::Null);
    }

    #[test]
    fn the_same_answer_heard_twice_at_once_counts_once() {
        let mut r = recorder();
        for i in 0..6 {
            let t = i as f64 * 5.0;
            r.ingest(t, D, L, br#"{"value":0,"unit":"","command":":CALC:AVER:MIN?"}"#, false);
            r.ingest(t + 0.003, D, L, plugin("+0.00000000E+00", "x").as_bytes(), false);
        }
        assert_eq!(r.repeats.run(D, L).unwrap().n, 6);
        assert!(r.repeats.repeating().is_empty());
    }

    #[test]
    fn muted_keeps_only_changes_plus_an_hourly_proof_and_unmute_restores() {
        let mut r = recorder();
        r.mute_command(format!(r#"{{"device":"{D}","leaf":"{L}","on":true,"by":"test"}}"#).as_bytes(), false, 0.0);
        assert!(r.repeats.is_muted(D, L));
        let mut t = 1.0;
        let say = |r: &mut Recorder, v: &str, t: f64| r.ingest(t, D, L, plugin(v, &t.to_string()).as_bytes(), false);
        say(&mut r, "+0.0E+00", t); // first while muted: nothing known, kept
        for _ in 0..100 { t += 5.0; say(&mut r, "+0.0E+00", t); }
        assert_eq!(rows(&r, L), 1, "the same, over and over: not stored");
        t += 5.0; say(&mut r, "+2.0E-03", t);
        t += 5.0; say(&mut r, "+2.0E-03", t);
        assert_eq!(rows(&r, L), 2, "the change is stored, once");
        say(&mut r, "+2.0E-03", t + 3600.0);
        assert_eq!(rows(&r, L), 3, "an hour on: one proof row");
        say(&mut r, "+2.0E-03", t + 3605.0);
        assert_eq!(rows(&r, L), 3);
        assert!(r.rigs[D].contains_key(L), "still shown live");
        r.mute_command(format!(r#"{{"device":"{D}","leaf":"{L}","on":false}}"#).as_bytes(), false, t + 3606.0);
        say(&mut r, "+2.0E-03", t + 3610.0);
        say(&mut r, "+2.0E-03", t + 3615.0);
        assert_eq!(rows(&r, L), 5, "unmuted: every value stored again");
        assert!(r.counts["muted"] > 0);
    }

    #[test]
    fn a_mute_survives_a_restart_and_knows_what_it_last_kept() {
        let mut r = recorder();
        r.ingest(1.0, D, L, b"7", false);
        r.mute_command(format!(r#"{{"device":"{D}","leaf":"{L}","on":true,"by":"test","why":"steady"}}"#).as_bytes(), false, 2.0);
        let store = r.store.take();
        let mut again = Recorder::new(Settings::defaults(), store);
        again.has_readings.insert(D.into());
        assert!(again.repeats.is_muted(D, L));
        assert_eq!(again.repeats.muted[&(D.to_string(), L.to_string())].why, "steady");
        again.ingest(3.0, D, L, b"7", false);
        assert_eq!(rows(&again, L), 1, "the same as the last row kept: not stored");
    }

    #[test]
    fn a_retained_or_unreadable_mute_is_ignored() {
        let mut r = recorder();
        let body = format!(r#"{{"device":"{D}","leaf":"{L}","on":true}}"#);
        assert!(!r.mute_command(body.as_bytes(), true, 0.0));
        assert!(!r.mute_command(br#"{"device":"nic/eth0","leaf":"Reading/x","on":true}"#, false, 0.0));
        assert!(!r.mute_command(format!(r#"{{"device":"{D}","leaf":"status","on":true}}"#).as_bytes(), false, 0.0));
        assert!(r.repeats.muted.is_empty());
    }

    #[test]
    fn a_tombstone_writes_its_null_for_a_muted_reading_that_had_a_value() {
        let mut r = recorder();
        r.mute_command(format!(r#"{{"device":"{D}","leaf":"{L}","on":true}}"#).as_bytes(), false, 0.0);
        r.ingest(1.0, D, L, b"5", false);
        r.tombstone(D, 2.0, "test");
        assert_eq!(r.store.as_ref().unwrap().count(&format!("SELECT COUNT(*) FROM reads WHERE leaf='{L}' AND value IS NULL")), 1,
                   "value -> NULL is a change: the gap still starts");
    }

    #[test]
    fn the_suggestion_is_said_retained_with_one_problem_per_unit_cleared_when_it_ends() {
        let mut r = recorder();
        for i in 0..10 {
            r.ingest(i as f64, D, L, b"0", false);
            r.ingest(i as f64, D, "Reading/Get_Math_Stats/maximum", b"0", false);
        }
        r.say_repeats(20.0);
        let summary = r.out.iter().find(|o| o.topic == REPEATS_TOPIC).expect("the summary");
        assert!(summary.retain);
        let doc: Value = serde_json::from_slice(&summary.payload).unwrap();
        assert_eq!(doc["repeating"].as_array().unwrap().len(), 2);
        let problems: Vec<_> = r.out.iter().filter(|o| o.topic.starts_with("APK.audio/System/Problems/capture-recorder/")).collect();
        assert_eq!(problems.len(), 1, "one record per unit, however many readings");
        let p: report::ProblemRecord = serde_json::from_slice(&problems[0].payload).expect("a ProblemRecord");
        assert_eq!(p.subject.as_deref(), Some(D));
        assert!(problems[0].retain);
        assert!(r.out.iter().any(|o| o.topic == "APK.audio/System/Log/capture-recorder/warn"));
        r.out.clear();
        r.say_repeats(25.0);
        assert!(r.out.is_empty(), "nothing changed: nothing said");
        r.mute_command(format!(r#"{{"device":"{D}","leaf":"{L}","on":true}}"#).as_bytes(), false, 26.0);
        r.mute_command(format!(r#"{{"device":"{D}","leaf":"Reading/Get_Math_Stats/maximum","on":true}}"#).as_bytes(), false, 26.0);
        r.say_repeats(30.0);
        let cleared = r.out.iter().find(|o| o.topic == problems_topic(&r)).expect("cleared");
        assert!(cleared.payload.is_empty() && cleared.retain);
        let doc: Value = serde_json::from_slice(&r.out.iter().find(|o| o.topic == REPEATS_TOPIC).unwrap().payload).unwrap();
        assert_eq!(doc["repeating"].as_array().unwrap().len(), 0);
        assert_eq!(doc["muted"].as_array().unwrap().len(), 2);
        assert_eq!(doc["muted"][1]["why"], "repeating ×10");
    }

    fn problems_topic(_r: &Recorder) -> String {
        report::clear_problem(SOURCE, PROBLEM_CODE, Some(D)).topic
    }
}
