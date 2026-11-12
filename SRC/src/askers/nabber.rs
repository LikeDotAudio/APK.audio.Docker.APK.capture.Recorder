// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! NAB ALL — every setting a recording unit can read, in one stacked query, silently.
//!
//! The owner's rule (2026-11-04): a recording device should not have to be
//! explained. Its model's library file lists every `get`/`nab`; the Nabber asks
//! all of the safe ones at once — `:FUNC?;:VOLT:RANG?;:VOLT:NPLC?;…` — every
//! `nab_every_s`, and hands the answers to the recorder as one snapshot.
//!
//! WHICH COMMANDS: no-argument queries in their short form (the `unverified`
//! ones too unless `nab_unverified = false` — learning verifies them), minus
//! `nab_skip`: anything that measures, triggers, pops a queue, clears an event
//! register or returns a block. Reading is all it does.
//!
//! LEARNING, ONCE: each command is first asked ALONE, once per unit ever; one
//! the INSTRUMENT refuses is never asked again (`nab_known`, kept across
//! restarts). A failure the instrument did not explain rules nothing out: the
//! round stops and is tried later, backing off to `nab_max_backoff_s` —
//! unless that one command has failed so three times while the unit answers
//! others. Then only known-good commands are stacked, in chunks of at most
//! `nab_max_chars`, indefinite answers (`*IDN?`) last and ending their stack
//! (IEEE 488.2). A stack that fails sends its commands back to be learned alone.
//!
//! MUTED (src/repeats.rs, owner 2026-11-12: "maybe even shrinks the NAB command"): a setting
//! a person muted (`Nab/<name>`, or the plugin's own `Reading/<name>` of it) leaves the stack —
//! the stack gets shorter — and is asked ALONE every `mute_ask_every_s`, so a change is still
//! caught. It was qualified alone already; a settled one is not asked at all, as before.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

use super::{backoff, rooted, Busy};
use crate::config::Settings;
use crate::library::{fast, text, truthy, verb, Library};
use crate::recorder::{cut, echoed, field, raw, refused, split_answers, Recorder};
use crate::rig::LeafValue;

/// An endpoint named for a screen read — the Shooter's, never NAB ALL's.
pub fn screen_name() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)display_?data|screen|hardcopy_?data|sdump|image").unwrap())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cmd {
    pub name: String,
    pub q: String,
    pub unit: String,
}

/// The settings a model can be asked, by NAB ALL's rule.
pub fn nab_commands(endpoints: &Value, skip: &Regex, unverified: bool) -> Vec<Cmd> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for v in ["get", "nab"] {
        for (name, ep) in verb(endpoints, v) {
            let q = fast(ep).trim().to_string();
            let full = text(ep, "scpi");
            if !q.ends_with('?') || q.contains('<') || q.contains(';') || full.contains(';') || truthy(ep.get("args"))
                || (truthy(ep.get("unverified")) && !unverified)
            {
                continue;
            }
            if skip.is_match(&q) || skip.is_match(&full) || screen_name().is_match(name) {
                continue;
            }
            let q = rooted(&q);
            if !seen.insert(q.to_uppercase()) {
                continue;
            }
            let unit = ep.get("returns").map(|r| text(r, "unit")).unwrap_or_default();
            out.push(Cmd { name: name.clone(), q, unit });
        }
    }
    out
}

#[derive(Debug, Default)]
struct Unit {
    commands: Vec<Cmd>,
    known: HashMap<String, bool>,
    chunks: VecDeque<Vec<Cmd>>,
    round: BTreeMap<String, LeafValue>,
    inflight: Option<(String, Vec<Cmd>)>,
    sent: f64,
    next: f64,
    nabs: u64,
    failures: u64,
    in_row: u32,
    last: Option<f64>,
    why: Option<String>,
    late: HashMap<String, Vec<Cmd>>,
    strikes: HashMap<String, u32>,
    /// The last answer to each command and how many times in a row it came back the same.
    seen: HashMap<String, (String, u32)>,
    /// Commands whose answer has held: no longer asked (see `settle`).
    settled: BTreeSet<String>,
    /// Somebody set something on this unit: every settled command is asked again once.
    dirty: bool,
    settled_at: f64,
    /// When the muted settings are next asked, each alone.
    mute_next: f64,
    /// How many of its commands were muted at the last plan.
    muted_n: usize,
}

struct Cfg {
    every: f64,
    timeout: f64,
    max_chars: usize,
    max_backoff: f64,
    skip: Regex,
    indefinite: Regex,
    overrides: BTreeMap<String, String>,
    unverified: bool,
    settle_after: u32,
    settled_every: f64,
    mute_every: f64,
}

pub struct Nabber {
    cfg: Cfg,
    units: BTreeMap<String, Unit>,
    none: BTreeSet<String>,
}

impl Nabber {
    pub fn new(s: &Settings) -> Self {
        Nabber {
            cfg: Cfg {
                every: s.nab_every_s,
                timeout: s.nab_timeout_s,
                max_chars: s.nab_max_chars,
                max_backoff: s.nab_max_backoff_s,
                skip: s.nab_skip.clone(),
                indefinite: s.nab_indefinite.clone(),
                overrides: s.nab_devices.clone(),
                unverified: s.nab_unverified,
                settle_after: s.nab_settle_after.max(1),
                settled_every: s.nab_settled_every_s,
                mute_every: s.mute_ask_every_s,
            },
            units: BTreeMap::new(),
            none: BTreeSet::new(),
        }
    }

    pub fn inflight(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| u.inflight.is_some()).map(|(d, _)| d)
    }

    fn consider(&mut self, device: &str, rec: &Recorder, lib: &Library) {
        if self.units.contains_key(device) || self.none.contains(device) {
            return;
        }
        let off = self.cfg.overrides.get(device).map(|v| matches!(v.to_lowercase().as_str(), "off" | "none")).unwrap_or(false);
        let commands = if off { Vec::new() } else { nab_commands(&lib.endpoints(device), &self.cfg.skip, self.cfg.unverified) };
        if commands.is_empty() {
            self.none.insert(device.to_string());
            return;
        }
        // only a refusal rules a command out
        let known = rec
            .store
            .as_ref()
            .map(|st| st.known(device))
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, ok, why)| *ok || why.as_deref().unwrap_or("").starts_with("refused"))
            .map(|(q, ok, _)| (q, ok))
            .collect();
        self.units.insert(device.to_string(), Unit { commands, known, ..Default::default() });
        self.units.get_mut(device).unwrap().next = f64::MIN;
    }

    pub fn tick(&mut self, rec: &mut Recorder, lib: &Library, busy: &Busy, now: f64) {
        // Every VISA unit seen, not only those that already sent a reading: a meter
        // nobody has opened yet must be grabbed too, idle or not (owner, 2026-11-04).
        let mut recording: Vec<String> = rec.has_readings.iter().cloned().collect();
        recording.extend(rec.rigs.keys().filter(|d| d.starts_with("visa/") && d.matches('/').count() >= 3).cloned());
        for device in recording {
            self.consider(&device, rec, lib);
        }
        let cfg = &self.cfg;
        for (device, u) in self.units.iter_mut() {
            if let Some((command, chunk)) = &u.inflight {
                if now - u.sent > cfg.timeout {
                    u.late = HashMap::from([(command.clone(), chunk.clone())]);
                    answered(cfg, device, u, rec, busy, now, None, Some("no reply".into()), None);
                }
            }
            if u.inflight.is_none() && now >= u.next {
                if u.chunks.is_empty() {
                    let muted = muted_names(device, u, rec);
                    plan(cfg, u, now, &muted);
                }
                send(cfg, device, u, rec, busy, now);
            }
        }
    }

    /// True when this /Reply answers this unit's NAB ALL (it is then not a Reply leaf).
    pub fn reply(&mut self, device: &str, env: &Value, now: f64, rec: &mut Recorder, busy: &Busy) -> bool {
        let cfg = &self.cfg;
        let Some(u) = self.units.get_mut(device) else { return false };
        let command = echoed(env);
        // Anybody's SET on this unit (no '?' anywhere in it) may have moved a setting:
        // the settled ones are asked again, once, on the next round.
        if !command.trim().is_empty() && !command.contains('?') {
            u.dirty = true;
        }
        if u.inflight.as_ref().map(|i| i.0 != command).unwrap_or(true) {
            let Some(chunk) = u.late.remove(&command) else { return false };
            // the answer to one we stopped waiting for: still learn from it (a serial
            // meter's refusal arrives after the agent's own timeout and its error drain)
            if chunk.len() == 1 && !u.known.contains_key(&chunk[0].q) {
                if raw(env).is_some() && field(env, "error").is_none() {
                    learn(device, u, rec, &chunk[0].q, true, None, now);
                } else if let Some(errs) = refused(env) {
                    learn(device, u, rec, &chunk[0].q, false, Some(cut(&format!("refused: {}", errs.join(" | ")), 200)), now);
                }
            }
            return true;
        }
        answered(cfg, device, u, rec, busy, now, raw(env), field(env, "error"), refused(env));
        true
    }

    pub fn status(&self) -> Value {
        Value::Object(
            self.units
                .iter()
                .map(|(d, u)| {
                    let mut lost: Vec<&String> = u.known.iter().filter(|(_, ok)| !**ok).map(|(q, _)| q).collect();
                    lost.sort();
                    let every = if u.in_row == 0 { self.cfg.every } else { backoff(self.cfg.every, u.in_row, self.cfg.max_backoff) };
                    (d.clone(), json!({
                        "commands": u.commands.len(),
                        // the endpoint names it asks: what the OS calls this unit's settings
                        "settings": u.commands.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                        "good": u.known.values().filter(|ok| **ok).count(),
                        "not_on_this_unit": lost,
                        "learning": u.commands.iter().filter(|c| !u.known.contains_key(&c.q)).count(),
                        // asked once and holding: left out of the rounds until a set or a return
                        "settled": u.settled.len(),
                        "asking": u.commands.iter().filter(|c| u.known.get(&c.q) == Some(&true) && !u.settled.contains(&c.q)).count(),
                        // muted by a person: out of the stack, asked alone every mute_ask_every_s
                        "muted": u.muted_n,
                        "every_s": every, "nabs": u.nabs, "failures": u.failures, "last": u.last, "why": u.why,
                    }))
                })
                .collect(),
        )
    }
}

/// The names of this unit's commands a person muted: `Nab/<name>` (this asker's leaf) or
/// `Reading/<name>` (the plugin's own publish of the same answer).
fn muted_names(device: &str, u: &Unit, rec: &Recorder) -> BTreeSet<String> {
    let muted = rec.repeats.muted_of(device);
    if muted.is_empty() {
        return BTreeSet::new();
    }
    u.commands.iter()
        .filter(|c| muted.contains(&format!("Nab/{}", c.name)) || muted.contains(&format!("Reading/{}", c.name)))
        .map(|c| c.name.clone())
        .collect()
}

/// The next round: the commands not yet learned, alone; else the known-good ones, stacked —
/// minus the muted ones, which are asked alone every `mute_every` (after the stack).
fn plan(cfg: &Cfg, u: &mut Unit, now: f64, muted: &BTreeSet<String>) {
    u.round.clear();
    let unknown: Vec<Cmd> = u.commands.iter().filter(|c| !u.known.contains_key(&c.q)).cloned().collect();
    if !unknown.is_empty() {
        u.chunks = unknown.into_iter().map(|c| vec![c]).collect();
        return;
    }
    if u.dirty || (cfg.settled_every > 0.0 && !u.settled.is_empty() && now - u.settled_at >= cfg.settled_every) {
        u.settled.clear();
        u.dirty = false;
    }
    let good: Vec<&Cmd> = u.commands.iter()
        .filter(|c| u.known.get(&c.q) == Some(&true) && !u.settled.contains(&c.q)).collect();
    u.muted_n = muted.len();
    let (alone, good): (Vec<&Cmd>, Vec<&Cmd>) = good.into_iter().partition(|c| muted.contains(&c.name));
    let alone: Vec<Cmd> = if !alone.is_empty() && now >= u.mute_next {
        u.mute_next = now + cfg.mute_every;
        alone.into_iter().cloned().collect()
    } else {
        Vec::new()
    };
    // Indefinite answers LAST: one may only end a compound query.
    let (ind, def): (Vec<&Cmd>, Vec<&Cmd>) = good.into_iter().partition(|c| cfg.indefinite.is_match(&c.q));
    let (mut chunk, mut chunks, mut size) = (Vec::new(), VecDeque::new(), 0usize);
    for c in def.into_iter().chain(ind) {
        if !chunk.is_empty() && size + c.q.len() + 1 > cfg.max_chars {
            chunks.push_back(std::mem::take(&mut chunk));
            size = 0;
        }
        chunk.push(c.clone());
        size += c.q.len() + 1;
        if cfg.indefinite.is_match(&c.q) {
            chunks.push_back(std::mem::take(&mut chunk)); // an indefinite answer ends its stack
            size = 0;
        }
    }
    if !chunk.is_empty() {
        chunks.push_back(chunk);
    }
    chunks.extend(alone.into_iter().map(|c| vec![c])); // muted: each alone, on the slow cadence
    u.chunks = chunks;
}

fn send(cfg: &Cfg, device: &str, u: &mut Unit, rec: &mut Recorder, busy: &Busy, now: f64) {
    if u.chunks.is_empty() || !rec.online {
        u.next = now + cfg.every;
        return;
    }
    if busy.contains(device) {
        u.next = now + 1.0; // one exchange per unit: after the one in flight
        return;
    }
    let chunk = u.chunks.pop_front().unwrap();
    let command = chunk.iter().map(|c| c.q.as_str()).collect::<Vec<_>>().join(";");
    rec.write(device, &command);
    u.inflight = Some((command, chunk));
    u.sent = now;
}

/// The same answer `settle_after` times in a row settles a command (asked again only on a
/// set, a return from quiet, or the slow refresh); a different answer unsettles it.
fn settle(cfg: &Cfg, u: &mut Unit, q: &str, value: &str, now: f64) {
    let v = value.trim().to_string();
    let e = u.seen.entry(q.to_string()).or_insert_with(|| (String::new(), 0));
    if e.1 > 0 && e.0 == v {
        e.1 += 1;
    } else {
        *e = (v, 1);
        u.settled.remove(q);
    }
    if e.1 >= cfg.settle_after && u.settled.insert(q.to_string()) {
        u.settled_at = now;
    }
}

fn learn(device: &str, u: &mut Unit, rec: &mut Recorder, q: &str, ok: bool, why: Option<String>, now: f64) {
    u.known.insert(q.to_string(), ok);
    if let Some(st) = &mut rec.store {
        st.learn(device, q, ok, why.as_deref(), now);
    }
}

#[allow(clippy::too_many_arguments)]
fn answered(cfg: &Cfg, device: &str, u: &mut Unit, rec: &mut Recorder, busy: &Busy, now: f64,
            raw: Option<String>, error: Option<String>, refused: Option<Vec<String>>) {
    let Some((command, chunk)) = u.inflight.take() else { return };
    let answers = match (&raw, &error) {
        (Some(r), None) => Some(split_answers(r)),
        _ => None,
    };
    if let Some(a) = answers.as_ref().filter(|a| a.len() == chunk.len()) {
        if u.in_row > 0 {
            u.settled.clear(); // back after going quiet: what it holds may have changed
        }
        u.in_row = 0;
        for (c, value) in chunk.iter().zip(a) {
            if chunk.len() == 1 && !u.known.contains_key(&c.q) {
                learn(device, u, rec, &c.q, true, None, now);
            }
            settle(cfg, u, &c.q, value, now);
            u.round.insert(format!("Nab/{}", c.name), LeafValue::scalar(value.trim_matches('"'), &c.unit, &c.q));
        }
    } else {
        u.failures += 1;
        let why = cut(&error.clone().unwrap_or_else(|| match &answers {
            Some(a) => format!("{} answers to {} queries", a.len(), chunk.len()),
            None => "no answer".into(),
        }), 200);
        u.why = Some(why.clone());
        if refused.is_some() || answers.is_some() {
            u.in_row = 0;
            if chunk.len() == 1 {
                let said = refused.clone().unwrap_or_else(|| vec![why.clone()]).join(" | ");
                learn(device, u, rec, &chunk[0].q, false, Some(cut(&format!("refused: {said}"), 200)), now);
            } else {
                for c in &chunk {
                    // learn them alone next round
                    u.known.remove(&c.q);
                    if let Some(st) = &mut rec.store {
                        st.forget(device, &c.q);
                    }
                }
            }
        } else {
            // not answering, and not saying why: the link, not the command — unless
            // this one command has now failed so three times while the unit answers others
            let q = chunk[0].q.clone();
            let strikes = {
                let s = u.strikes.entry(q.clone()).or_insert(0);
                *s += 1;
                *s
            };
            if chunk.len() == 1 && strikes >= 3 && u.known.values().any(|ok| *ok) {
                learn(device, u, rec, &q, false, Some("refused: no answer, three times, while it answers others".into()), now);
            } else if chunk.len() == 1 && !u.round.is_empty() {
                // it answered others this round: a strike for this one, carry on
            } else {
                u.in_row += 1;
                u.chunks.clear();
                if !u.round.is_empty() {
                    // what it did answer still lands
                    let round = std::mem::take(&mut u.round);
                    rec.nabbed(device, &round, &command, now);
                    u.nabs += 1;
                    u.last = Some(now);
                }
                u.round.clear();
                u.next = now + backoff(cfg.every, u.in_row, cfg.max_backoff);
                return;
            }
        }
    }
    if !u.chunks.is_empty() {
        send(cfg, device, u, rec, busy, now); // the rest of this round, straight away
        return;
    }
    if !u.round.is_empty() {
        let round = std::mem::take(&mut u.round);
        rec.nabbed(device, &round, &command, now);
        u.nabs += 1;
        u.last = Some(now);
        if answers.is_some() {
            u.why = None;
        }
    }
    u.round.clear();
    u.next = now + cfg.every;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::fixture;
    use crate::recorder::tests::recorder;

    const DEV: &str = "visa/DMM/34401A/Dev7";

    fn lib() -> Library {
        fixture(&[("DMM", "34401A", json!({"endpoints": {
            "get": {
                "Get_Function": {"scpi": "FUNCtion?", "scpi_fast": "FUNC?", "args": []},
                "Get_Range": {"scpi": "VOLT:RANG?", "returns": {"unit": "V"}},
                "Get_Reading": {"scpi": "READ?"},
                "Get_With_Arg": {"scpi": "VOLT:RANG? <x>"},
                "Get_Screen": {"scpi": "DISP:DATA?"},
                "Get_Idn": {"scpi": "*IDN?"},
            },
            "nab": {"Get_Range": {"scpi": "VOLT:RANG?"}}
        }}))])
    }

    fn reply(n: &mut Nabber, rec: &mut Recorder, env: Value, now: f64) -> bool {
        n.reply(DEV, &env, now, rec, &Busy::new())
    }

    fn last_write(rec: &Recorder) -> String {
        String::from_utf8(rec.out.iter().rev().find(|o| o.topic.ends_with("/Write")).unwrap().payload.clone()).unwrap()
    }

    fn setup() -> (Nabber, Recorder, Library) {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        (Nabber::new(&Settings::defaults()), rec, lib())
    }

    #[test]
    fn only_safe_reads_from_the_models_library_file_short_and_from_the_root() {
        let s = Settings::defaults();
        let cmds = nab_commands(&lib().endpoints(DEV), &s.nab_skip, true);
        let qs: Vec<&str> = cmds.iter().map(|c| c.q.as_str()).collect();
        assert_eq!(qs, vec![":FUNC?", ":VOLT:RANG?", "*IDN?"]);
        assert_eq!(cmds[1].unit, "V");
    }

    #[test]
    fn a_device_that_is_not_recording_is_never_asked() {
        let mut rec = recorder();
        let mut n = Nabber::new(&Settings::defaults());
        rec.ingest(0.0, "nic/eth0", "rx", b"1", false);
        n.tick(&mut rec, &lib(), &Busy::new(), 1.0);
        assert!(rec.out.is_empty());
    }

    #[test]
    fn each_command_is_learned_alone_once_then_all_are_one_stacked_query() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":FUNC?");
        assert!(reply(&mut n, &mut rec, json!({"command": ":FUNC?", "raw": "\"VOLT\""}), 1.1));
        assert_eq!(last_write(&rec), ":VOLT:RANG?");
        reply(&mut n, &mut rec, json!({"command": ":VOLT:RANG?", "raw": "+1.0E+01"}), 1.2);
        assert_eq!(last_write(&rec), "*IDN?");
        reply(&mut n, &mut rec, json!({"command": "*IDN?", "raw": "\"HP,34401A,0,1\""}), 1.3);
        let rig = &rec.rigs[DEV];
        assert_eq!(rig["Nab/Get_Function"], LeafValue::scalar("VOLT", "", ":FUNC?"));
        assert_eq!(rig["Nab/Get_Range"], LeafValue::scalar("+1.0E+01", "V", ":VOLT:RANG?"));
        n.tick(&mut rec, &lib, &Busy::new(), 20.0);
        assert_eq!(last_write(&rec), ":FUNC?;:VOLT:RANG?;*IDN?", "indefinite last");
    }

    #[test]
    fn a_setting_that_holds_is_asked_once_and_again_only_after_a_set() {
        // owner 2026-11-11: settings once at the beginning; the rounds are for measurements
        let (mut n, mut rec, lib) = setup();
        let writes = |rec: &Recorder| rec.out.iter().filter(|o| o.topic.ends_with("/Write")).count();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        reply(&mut n, &mut rec, json!({"command": ":FUNC?", "raw": "\"VOLT\""}), 1.1);
        reply(&mut n, &mut rec, json!({"command": ":VOLT:RANG?", "raw": "+1.0E+01"}), 1.2);
        reply(&mut n, &mut rec, json!({"command": "*IDN?", "raw": "\"HP,34401A,0,1\""}), 1.3);
        n.tick(&mut rec, &lib, &Busy::new(), 20.0); // the same answers again: settled
        reply(&mut n, &mut rec, json!({"command": ":FUNC?;:VOLT:RANG?;*IDN?", "raw": "\"VOLT\";+1.0E+01;\"HP,34401A,0,1\""}), 20.1);
        let before = writes(&rec);
        n.tick(&mut rec, &lib, &Busy::new(), 40.0);
        n.tick(&mut rec, &lib, &Busy::new(), 60.0);
        assert_eq!(writes(&rec), before, "a settled unit is not asked its settings again");
        assert_eq!(n.status()[DEV]["settled"], 3);
        // somebody sets the range: asked again, once
        reply(&mut n, &mut rec, json!({"command": "VOLT:RANG 100", "done": true}), 61.0);
        n.tick(&mut rec, &lib, &Busy::new(), 80.0);
        assert_eq!(last_write(&rec), ":FUNC?;:VOLT:RANG?;*IDN?");
        // the range changed: it stays asked until it holds again, the others settle at once
        reply(&mut n, &mut rec, json!({"command": ":FUNC?;:VOLT:RANG?;*IDN?", "raw": "\"VOLT\";+1.0E+02;\"HP,34401A,0,1\""}), 80.1);
        n.tick(&mut rec, &lib, &Busy::new(), 100.0);
        assert_eq!(last_write(&rec), ":VOLT:RANG?");
    }

    #[test]
    fn a_muted_setting_leaves_the_stack_and_is_asked_alone_on_the_slow_cadence() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        reply(&mut n, &mut rec, json!({"command": ":FUNC?", "raw": "\"VOLT\""}), 1.1);
        reply(&mut n, &mut rec, json!({"command": ":VOLT:RANG?", "raw": "+1.0E+01"}), 1.2);
        reply(&mut n, &mut rec, json!({"command": "*IDN?", "raw": "\"HP,34401A,0,1\""}), 1.3);
        rec.mute_command(format!(r#"{{"device":"{DEV}","leaf":"Nab/Get_Range","on":true}}"#).as_bytes(), false, 5.0);
        n.tick(&mut rec, &lib, &Busy::new(), 20.0);
        assert_eq!(last_write(&rec), ":FUNC?;*IDN?", "the stack is shorter");
        reply(&mut n, &mut rec, json!({"command": ":FUNC?;*IDN?", "raw": "\"VOLT\";\"HP,34401A,0,1\""}), 20.1);
        assert_eq!(last_write(&rec), ":VOLT:RANG?", "then the muted one, alone");
        reply(&mut n, &mut rec, json!({"command": ":VOLT:RANG?", "raw": "+1.0E+01"}), 20.2);
        // unsettle FUNC so a round goes out, and look: the muted one waits its ten minutes
        n.units.get_mut(DEV).unwrap().settled.clear();
        n.tick(&mut rec, &lib, &Busy::new(), 40.0);
        assert_eq!(last_write(&rec), ":FUNC?;*IDN?");
        reply(&mut n, &mut rec, json!({"command": ":FUNC?;*IDN?", "raw": "\"VOLT\";\"HP,34401A,0,1\""}), 40.1);
        assert_eq!(last_write(&rec), ":FUNC?;*IDN?", "not asked again within mute_ask_every_s");
        n.units.get_mut(DEV).unwrap().settled.clear();
        n.tick(&mut rec, &lib, &Busy::new(), 20.0 + 600.0);
        reply(&mut n, &mut rec, json!({"command": ":FUNC?;*IDN?", "raw": "\"VOLT\";\"HP,34401A,0,1\""}), 620.1);
        assert_eq!(last_write(&rec), ":VOLT:RANG?", "ten minutes on: asked alone again");
        assert_eq!(n.status()[DEV]["muted"], 1);
    }

    #[test]
    fn a_command_this_unit_does_not_know_is_never_asked_again_even_after_a_restart() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        reply(&mut n, &mut rec, json!({"command": ":FUNC?", "error": "refused", "instrument_errors": ["-113,\"Undefined header\""]}), 1.1);
        let mut again = Nabber::new(&Settings::defaults());
        again.tick(&mut rec, &lib, &Busy::new(), 2.0);
        assert_ne!(last_write(&rec), ":FUNC?");
        assert_eq!(again.units[DEV].known.get(":FUNC?"), Some(&false));
    }

    #[test]
    fn a_stack_that_fails_is_learned_alone_again() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        for (q, a) in [(":FUNC?", "\"VOLT\""), (":VOLT:RANG?", "1"), ("*IDN?", "x")] {
            reply(&mut n, &mut rec, json!({"command": q, "raw": a}), 1.1);
        }
        n.tick(&mut rec, &lib, &Busy::new(), 20.0);
        reply(&mut n, &mut rec, json!({"command": ":FUNC?;:VOLT:RANG?;*IDN?", "raw": "\"VOLT\";1"}), 20.1);
        assert!(n.units[DEV].known.is_empty());
    }

    #[test]
    fn a_meter_that_does_not_answer_rules_nothing_out_and_is_asked_later() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        n.tick(&mut rec, &lib, &Busy::new(), 40.0);
        let u = &n.units[DEV];
        assert!(u.known.is_empty());
        assert_eq!(u.in_row, 1);
        assert!(u.next >= 40.0 + 20.0 - 1e-9);
    }

    #[test]
    fn a_refusal_that_arrives_after_we_stopped_waiting_still_teaches() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        n.tick(&mut rec, &lib, &Busy::new(), 40.0);
        assert!(reply(&mut n, &mut rec, json!({"command": ":FUNC?", "error": "x", "instrument_errors": ["-113"]}), 41.0));
        assert_eq!(n.units[DEV].known.get(":FUNC?"), Some(&false));
    }

    #[test]
    fn one_command_that_never_answers_while_others_do_is_ruled_out_on_the_third_strike() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        reply(&mut n, &mut rec, json!({"command": ":FUNC?", "raw": "\"VOLT\""}), 1.1);
        for k in 0..3 {
            n.units.get_mut(DEV).unwrap().chunks.push_front(vec![Cmd { name: "Get_Range".into(), q: ":VOLT:RANG?".into(), unit: "V".into() }]);
            n.units.get_mut(DEV).unwrap().inflight = None;
            send(&n.cfg, DEV, n.units.get_mut(DEV).unwrap(), &mut rec, &Busy::new(), 2.0 + k as f64);
            reply(&mut n, &mut rec, json!({"command": ":VOLT:RANG?", "raw": null}), 2.5 + k as f64);
        }
        assert_eq!(n.units[DEV].known.get(":VOLT:RANG?"), Some(&false));
    }

    #[test]
    fn a_reply_to_someone_elses_command_is_left_alone() {
        let (mut n, mut rec, lib) = setup();
        n.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert!(!reply(&mut n, &mut rec, json!({"command": ":MEAS:VOLT?", "raw": "1"}), 1.1));
    }

    #[test]
    fn a_unit_another_asker_holds_is_not_asked() {
        let (mut n, mut rec, lib) = setup();
        let busy: Busy = [DEV.to_string()].into();
        n.tick(&mut rec, &lib, &busy, 1.0);
        assert!(!rec.out.iter().any(|o| o.topic.ends_with("/Write")));
        assert!(n.inflight().next().is_none());
    }
}
