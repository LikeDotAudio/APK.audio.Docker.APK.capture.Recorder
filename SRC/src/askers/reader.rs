// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! READ ALWAYS — every online unit is asked what it measures, all the time.
//!
//! The owner (2026-11-04): "all the PSU are online and still could have voltage
//! on the lines… GRAB while active… GRAB while idle… it could miss something."
//!
//! WHAT IS ASKED — the model's library file says: every `nab` endpoint with no
//! argument, not retired, queries only, that DECLARES ITS FIELDS
//! (`returns.fields`, one per answer) — a supply's `MEAS:VOLT?;:MEAS:CURR?`, a
//! meter's `FUNC?;:READ?`. A stack whose queries a larger one already asks is
//! dropped. Settings stay NAB ALL's.
//!
//! ONLY QUALIFIED: nothing is stacked blind. Each query of a stack is first
//! asked ALONE, once per MODEL (one unit of a model learns at a time, one
//! lesson a second), its outcome kept in `nab_known` — a WINNER or a LOSER
//! (an SCPI command error). Then the stack is asked; a stack with a loser in it
//! asks its winners one at a time. A silence rules nothing out.
//!
//! WHEN — every `read_active_every_s` while the answers change, every
//! `read_idle_every_s` while they hold; never stopped. +550 (LOCAL) sends the
//! model's own go-remote command, at most once a minute per unit.
//!
//! WHAT IT WRITES — each field as `Reading/<endpoint>/<field>` {value, unit,
//! command}, one `reads` row per answer, the rig written at that moment.
//!
//! MUTED (src/repeats.rs, owner 2026-11-12): a field a person muted leaves its stack — the
//! stack is asked without it (its other queries were each qualified alone, so the shorter
//! stack is still only qualified queries) — and is asked ALONE every `mute_ask_every_s`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde_json::{json, Value};

use super::{backoff, in_local, is_loser, norm, remote_command, rooted, Busy, REMOTE_EVERY_S};
use crate::config::Settings;
use crate::library::{fast, text, truthy, verb, Library};
use crate::recorder::{cut, echoed, field, raw, refused, split_answers, Recorder};
use crate::rig::LeafValue;
use crate::topic::{is_unit, model_of, READING};

#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub name: String,
    pub q: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
enum Ask {
    /// One query alone, to qualify it.
    Lesson,
    /// The model's own go-remote command: no answer is due.
    Remote,
    /// A qualified read: its fields.
    Read(Vec<(String, String)>),
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    name: String,
    q: String,
    ask: Ask,
}

fn parts_of(q: &str) -> BTreeSet<String> {
    q.split(';').map(|p| p.trim().trim_start_matches(':').to_uppercase()).collect()
}

/// The readback stacks a model declares.
pub fn reading_commands(endpoints: &Value) -> Vec<Stack> {
    let mut out: Vec<Stack> = Vec::new();
    let mut seen = BTreeSet::new();
    for (name, ep) in verb(endpoints, "nab") {
        let q = fast(ep).trim().to_string();
        let fields: Vec<&Value> = ep.get("returns").and_then(|r| r.get("fields")).and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
        if !q.ends_with('?') || q.contains('<') || truthy(ep.get("args")) || truthy(ep.get("retired")) {
            continue;
        }
        if fields.is_empty() || !fields.iter().all(|f| f.is_object() && truthy(f.get("name"))) {
            continue;
        }
        let parts: Vec<&str> = q.split(';').map(str::trim).collect();
        if !parts.iter().all(|p| p.ends_with('?')) {
            continue; // a stack that SETS something changes the unit
        }
        if fields.len() != parts.len() {
            continue; // one field per query, or the answer cannot be named
        }
        if !seen.insert(q.to_uppercase()) {
            continue;
        }
        out.push(Stack { name: name.clone(), q, fields: fields.iter().map(|f| (text(f, "name"), text(f, "unit"))).collect() });
    }
    // One exchange per thing measured: a stack inside a larger one is dropped.
    let sets: Vec<BTreeSet<String>> = out.iter().map(|c| parts_of(&c.q)).collect();
    out.iter()
        .enumerate()
        .filter(|(i, _)| !sets.iter().enumerate().any(|(j, o)| j != *i && sets[*i].is_subset(o) && sets[*i] != *o))
        .map(|(_, c)| c.clone())
        .collect()
}

/// A stack as its single queries, each from the root, each landing on its own field.
fn split(c: &Stack) -> Vec<Stack> {
    c.q.split(';')
        .map(str::trim)
        .zip(&c.fields)
        .map(|(p, f)| Stack { name: c.name.clone(), q: rooted(p), fields: vec![f.clone()] })
        .collect()
}

#[derive(Debug, Default)]
struct Unit {
    commands: Vec<Stack>,
    queue: VecDeque<Item>,
    inflight: Option<Item>,
    sent: f64,
    next: f64,
    last: HashMap<String, Vec<String>>,
    changed: bool,
    rounds: u64,
    reads: u64,
    failures: u64,
    in_row: u32,
    when: Option<f64>,
    why: Option<String>,
    mode: String,
    split: u32,
    learned: u32,
    remote: Option<String>,
    remote_at: Option<f64>,
    /// When the muted fields are next asked, each alone.
    mute_next: f64,
    muted: usize,
}

struct Cfg {
    active: f64,
    idle: f64,
    timeout: f64,
    max_backoff: f64,
    mute_every: f64,
}

pub struct Reader {
    cfg: Cfg,
    units: BTreeMap<String, Unit>,
    none: BTreeSet<String>,
    /// model -> the one unit learning for it right now
    learning: HashMap<String, String>,
}

impl Reader {
    pub fn new(s: &Settings) -> Self {
        Reader {
            cfg: Cfg { active: s.read_active_every_s, idle: s.read_idle_every_s, timeout: s.read_timeout_s, max_backoff: s.nab_max_backoff_s,
                       mute_every: s.mute_ask_every_s },
            units: BTreeMap::new(),
            none: BTreeSet::new(),
            learning: HashMap::new(),
        }
    }

    pub fn inflight(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| u.inflight.is_some()).map(|(d, _)| d)
    }

    /// FOCUS: this unit's next round is due now, not after `read_active_every_s` /
    /// `read_idle_every_s`. Its own rules still hold: a unit backing off after a failure,
    /// or learning (one lesson a second), keeps its wait — focus never hammers a unit
    /// that is not answering. True when the unit is due now.
    pub fn hurry(&mut self, device: &str, now: f64) -> bool {
        let Some(u) = self.units.get_mut(device) else { return false };
        if u.inflight.is_some() || u.in_row > 0 || u.mode == "learning" || u.mode == "backing off" {
            return false;
        }
        u.next = u.next.min(now);
        true
    }

    fn consider(&mut self, device: &str, now: f64, lib: &Library) {
        if self.units.contains_key(device) || self.none.contains(device) || !is_unit(device) {
            return;
        }
        let endpoints = lib.endpoints(device);
        let commands = reading_commands(&endpoints);
        if commands.is_empty() {
            self.none.insert(device.to_string());
            return;
        }
        self.units.insert(device.to_string(), Unit { commands, next: now, mode: "active".into(), remote: remote_command(&endpoints), ..Default::default() });
    }

    pub fn tick(&mut self, rec: &mut Recorder, lib: &Library, busy: &Busy, now: f64) {
        let seen: Vec<String> = rec.rigs.keys().filter(|d| is_unit(d)).cloned().collect();
        for device in seen {
            self.consider(&device, now, lib);
        }
        let keys: Vec<String> = self.units.keys().cloned().collect();
        for device in keys {
            let model = model_of(&device);
            let holder = self.learning.get(&model).cloned();
            let holder_busy = holder
                .as_ref()
                .filter(|h| **h != device)
                .map(|h| self.units.get(h).map(|x| x.inflight.is_some()).unwrap_or(false))
                .unwrap_or(false);
            let cfg = &self.cfg;
            let u = self.units.get_mut(&device).unwrap();
            if matches!(&u.inflight, Some(Item { ask: Ask::Remote, .. })) && now - u.sent > 5.0 {
                u.inflight = None; // a command, not a query: no answer is due
                u.next = now;
            }
            if u.inflight.is_some() && now - u.sent > cfg.timeout {
                failed(cfg, u, now, "no reply".into());
            }
            if u.inflight.is_none() && now >= u.next {
                let mut all_muted = false;
                if u.queue.is_empty() {
                    let p = plan(&device, u, rec, &mut self.learning, holder.as_deref(), holder_busy, now >= u.mute_next);
                    if p.asked_muted {
                        u.mute_next = now + cfg.mute_every;
                    }
                    (u.queue, u.muted, all_muted) = (p.queue, p.muted, p.all_muted);
                    u.changed = false;
                }
                if u.queue.is_empty() {
                    // waiting on another unit's lesson — or everything it reads is muted and not yet due
                    u.next = now + if all_muted { cfg.active } else { 1.0 };
                    continue;
                }
                send(cfg, &device, u, rec, busy, now);
            }
        }
    }

    /// True when this /Reply answers this unit's reading (it is then a Reading, not a Reply leaf).
    pub fn reply(&mut self, device: &str, env: &Value, now: f64, rec: &mut Recorder, busy: &Busy) -> bool {
        let cfg = &self.cfg;
        let Some(u) = self.units.get_mut(device) else { return false };
        let Some(item) = u.inflight.clone() else { return false };
        if echoed(env) != item.q {
            return false;
        }
        let (raw, error) = (raw(env), field(env, "error"));
        let fields = match item.ask {
            Ask::Remote => {
                u.inflight = None; // remote now: ask again straight away
                u.next = now;
                return true;
            }
            _ if gone_local(device, u, env, now, rec) => return true,
            Ask::Lesson => return lesson(cfg, device, u, &item.q, env, now, rec),
            Ask::Read(f) => f,
        };
        let answers = match (&raw, &error) {
            (Some(r), None) => Some(split_answers(r)),
            _ => None,
        };
        if let Some(a) = &answers {
            if !a.is_empty() && a.len() < fields.len() && fields.len() > 1 {
                // Answered SHORT: this unit hands back the stack before its last answers
                // arrive. Ask its queries one at a time from now on.
                let whole = Stack { name: item.name.clone(), q: item.q.clone(), fields: fields.clone() };
                if u.commands.iter().any(|c| c.q == item.q) {
                    u.commands.retain(|c| c.q != item.q);
                    u.commands.extend(split(&whole));
                } else if let Some(at) = u.commands.iter().position(|c| c.name == item.name && c.fields.len() > 1) {
                    // a stack shortened by a mute answered short: its whole stack, asked alone from now on
                    let orig = u.commands.remove(at);
                    u.commands.extend(split(&orig));
                }
                u.split += 1;
                u.inflight = None;
                u.queue.clear();
                u.why = Some(format!("answered {} of {}: asked alone now", a.len(), fields.len()));
                u.next = now;
                return true;
            }
        }
        let Some(a) = answers.filter(|a| a.len() == fields.len()) else {
            let why = error.unwrap_or_else(|| match raw {
                Some(r) => format!("{} answers to {} fields", split_answers(&r).len(), fields.len()),
                None => "no answer".into(),
            });
            failed(cfg, u, now, cut(&why, 200));
            return true;
        };
        u.inflight = None;
        u.in_row = 0;
        u.why = None;
        u.when = Some(now);
        let values: Vec<String> = a.iter().map(|v| v.trim().trim_matches('"').to_string()).collect();
        if u.last.get(&item.q) != Some(&values) {
            u.changed = true;
        }
        u.last.insert(item.q.clone(), values.clone());
        let leaves: BTreeMap<String, LeafValue> = fields
            .iter()
            .zip(&values)
            .map(|((f, unit), v)| (format!("{READING}/{}/{f}", item.name), LeafValue::scalar(v, unit, &item.q)))
            .collect();
        rec.landed(device, &leaves, &item.q, now);
        u.reads += 1;
        if !u.queue.is_empty() {
            send(cfg, device, u, rec, busy, now); // the rest of this round, straight away
            return true;
        }
        u.rounds += 1;
        u.mode = if u.changed { "active" } else { "idle" }.into();
        u.next = now + if u.changed { cfg.active } else { cfg.idle };
        true
    }

    pub fn status(&self) -> Value {
        Value::Object(
            self.units
                .iter()
                .map(|(d, u)| {
                    let every = match u.mode.as_str() {
                        "active" => self.cfg.active,
                        "idle" => self.cfg.idle,
                        _ => backoff(self.cfg.active, u.in_row, self.cfg.max_backoff),
                    };
                    (d.clone(), json!({"commands": u.commands.iter().map(|c| c.q.clone()).collect::<Vec<_>>(), "mode": u.mode,
                                       "every_s": every, "rounds": u.rounds, "reads": u.reads, "failures": u.failures,
                                       "learned": u.learned, "last": u.when, "why": u.why, "muted": u.muted}))
                })
                .collect(),
        )
    }
}

/// {query: true (won on any unit of this model) | false (refused, won on none)}.
fn verdicts(device: &str, rec: &Recorder) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    for (q, ok, why) in rec.store.as_ref().map(|s| s.known_for_model(&model_of(device))).unwrap_or_default() {
        let q = norm(&q);
        if ok {
            out.insert(q, true);
        } else if is_loser(why.as_deref().unwrap_or("")) && out.get(&q) != Some(&true) {
            out.insert(q, false);
        }
    }
    out
}

/// One round, planned.
struct Plan {
    queue: VecDeque<Item>,
    /// The muted fields are in it, each alone (their slow cadence came round).
    asked_muted: bool,
    /// How many fields are muted; and whether every one it would read is.
    muted: usize,
    all_muted: bool,
}

/// The next round: one unqualified query ALONE (learning, once per model), else
/// the qualified stacks — a stack with a loser in it asks its winners one at a time;
/// a muted field leaves its stack and is asked alone when `mute_due`.
#[allow(clippy::too_many_arguments)]
fn plan(device: &str, u: &Unit, rec: &Recorder, learning: &mut HashMap<String, String>, holder: Option<&str>, holder_busy: bool,
        mute_due: bool) -> Plan {
    let empty = |all_muted| Plan { queue: VecDeque::new(), asked_muted: false, muted: 0, all_muted };
    let v = verdicts(device, rec);
    let model = model_of(device);
    let unknown: Vec<Stack> = u.commands.iter().flat_map(split).filter(|p| !v.contains_key(&norm(&p.q))).collect();
    if let Some(first) = unknown.first() {
        if holder.is_some() && holder != Some(device) && holder_busy {
            return empty(false); // another unit of this model is learning it right now
        }
        learning.insert(model, device.to_string());
        return Plan { queue: VecDeque::from([Item { name: first.name.clone(), q: first.q.clone(), ask: Ask::Lesson }]), ..empty(false) };
    }
    learning.remove(&model);
    let muted_leaves = rec.repeats.muted_of(device);
    let is_muted = |x: &Stack| x.fields.first().map(|f| muted_leaves.contains(&format!("{READING}/{}/{}", x.name, f.0))).unwrap_or(false);
    let single = |x: &Stack| Item { name: x.name.clone(), q: x.q.clone(), ask: Ask::Read(x.fields.clone()) };
    let (mut queue, mut alone, mut good_n) = (VecDeque::new(), Vec::new(), 0usize);
    for c in &u.commands {
        let singles = split(c);
        let good: Vec<&Stack> = singles.iter().filter(|x| v.get(&norm(&x.q)) == Some(&true)).collect();
        good_n += good.len();
        let (muted, live): (Vec<&Stack>, Vec<&Stack>) = good.iter().copied().partition(|x| is_muted(x));
        alone.extend(muted.into_iter().map(single));
        if good.len() == singles.len() && live.len() == singles.len() {
            queue.push_back(Item { name: c.name.clone(), q: c.q.clone(), ask: Ask::Read(c.fields.clone()) });
        } else if good.len() == singles.len() && live.len() > 1 {
            // muted fields out: the same stack, shorter — every query in it qualified alone
            let q = live.iter().map(|x| x.q.as_str()).collect::<Vec<_>>().join(";");
            queue.push_back(Item { name: c.name.clone(), q, ask: Ask::Read(live.iter().flat_map(|x| x.fields.clone()).collect()) });
        } else {
            // the losers are never asked again; one query left is asked alone
            queue.extend(live.into_iter().map(single));
        }
    }
    let muted = alone.len();
    let all_muted = muted > 0 && muted == good_n;
    let asked_muted = mute_due && muted > 0;
    if asked_muted {
        queue.extend(alone); // each alone, after the round's stacks
    }
    Plan { queue, asked_muted, muted, all_muted }
}

fn send(cfg: &Cfg, device: &str, u: &mut Unit, rec: &mut Recorder, busy: &Busy, now: f64) {
    if !rec.online {
        u.next = now + cfg.idle;
        return;
    }
    if busy.contains(device) {
        u.next = now + 1.0; // one exchange per unit: after the one in flight
        return;
    }
    let item = u.queue.pop_front().unwrap();
    rec.write(device, &item.q);
    u.inflight = Some(item);
    u.sent = now;
}

/// The unit said it is in LOCAL: send its own go-remote command (once a minute at most).
fn gone_local(device: &str, u: &mut Unit, env: &Value, now: f64, rec: &mut Recorder) -> bool {
    let said = format!("{} {}", refused(env).unwrap_or_default().join(" | "), field(env, "error").unwrap_or_default());
    let Some(remote) = u.remote.clone() else { return false };
    if !in_local(&said) || !rec.online {
        return false;
    }
    if u.remote_at.map(|t| now - t < REMOTE_EVERY_S).unwrap_or(false) {
        return false; // it was put in remote a moment ago and went back: back off
    }
    if let Some(item) = u.inflight.take() {
        u.queue.push_front(item); // the one it refused, asked again after
    }
    rec.write(device, &remote);
    u.inflight = Some(Item { name: "remote".into(), q: remote.clone(), ask: Ask::Remote });
    u.sent = now;
    u.remote_at = Some(now);
    u.why = Some(format!("was in LOCAL: sent {remote}"));
    true
}

/// One query asked alone: a WINNER (it answered) or a LOSER (the instrument
/// said why), kept in nab_known. A silence rules nothing out: backed off.
fn lesson(cfg: &Cfg, device: &str, u: &mut Unit, q: &str, env: &Value, now: f64, rec: &mut Recorder) -> bool {
    let errs = refused(env);
    let (ok, why) = if raw(env).is_some() && field(env, "error").is_none() {
        (true, None)
    } else if let Some(e) = errs.as_ref().filter(|e| is_loser(&e.join(" | "))) {
        (false, Some(cut(&format!("refused: {}", e.join(" | ")), 200)))
    } else if let Some(e) = errs {
        failed(cfg, u, now, cut(&format!("not now: {}", e.join(" | ")), 200));
        return true;
    } else {
        failed(cfg, u, now, cut(&field(env, "error").unwrap_or_else(|| "no answer".into()), 200));
        return true;
    };
    if let Some(st) = &mut rec.store {
        st.learn(device, &norm(q), ok, why.as_deref(), now);
    }
    rec.commit();
    u.inflight = None;
    u.in_row = 0;
    u.learned += 1;
    u.why = if ok { None } else { Some(format!("{q} lost: {}", why.unwrap_or_default())) };
    u.mode = "learning".into();
    u.next = now + 1.0; // one lesson a second: a loser beeps once, not in a burst
    true
}

fn failed(cfg: &Cfg, u: &mut Unit, now: f64, why: String) {
    u.inflight = None;
    u.queue.clear();
    u.failures += 1;
    u.in_row += 1;
    u.mode = "backing off".into();
    u.next = now + backoff(cfg.active, u.in_row, cfg.max_backoff);
    if why.starts_with("bounced") {
        // The plugin says nothing is connected: unreachable is dead — the longest wait at once.
        u.next = now + cfg.max_backoff;
    }
    u.why = Some(why);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::fixture;
    use crate::recorder::tests::recorder;

    const A: &str = "visa/Power/E3631A/Dev1";
    const B: &str = "visa/Power/E3631A/Dev2";

    fn lib() -> Library {
        fixture(&[("Power", "E3631A", json!({"endpoints": {
            "nab": {
                "module_settings": {"scpi": "MEAS:VOLT?;:MEAS:CURR?", "returns": {"fields": [{"name": "volts", "unit": "V"}, {"name": "amps", "unit": "A"}]}},
                "volts_only": {"scpi": "MEAS:VOLT?", "returns": {"fields": [{"name": "volts", "unit": "V"}]}},
                "no_fields": {"scpi": "MEAS:DIOD?"},
                "sets": {"scpi": "INST:SEL P6V;:MEAS:VOLT?", "returns": {"fields": [{"name": "a"}, {"name": "b"}]}},
            },
            "do": {"Remote": {"scpi": "SYST:REM"}}
        }}))])
    }

    fn setup() -> (Reader, Recorder, Library) {
        let mut rec = recorder();
        rec.ingest(0.0, A, "status", b"online", false);
        (Reader::new(&Settings::defaults()), rec, lib())
    }

    fn last_write(rec: &Recorder) -> String {
        String::from_utf8(rec.out.iter().rev().find(|o| o.topic.ends_with("/Write")).unwrap().payload.clone()).unwrap()
    }

    fn answer(r: &mut Reader, rec: &mut Recorder, d: &str, env: Value, now: f64) -> bool {
        r.reply(d, &env, now, rec, &Busy::new())
    }

    #[test]
    fn only_declared_readback_stacks_and_the_larger_one_wins() {
        let stacks = reading_commands(&lib().endpoints(A));
        assert_eq!(stacks.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["module_settings"]);
    }

    #[test]
    fn each_query_is_qualified_alone_then_the_stack_is_read() {
        let (mut r, mut rec, lib) = setup();
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":MEAS:VOLT?");
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "raw": "+5.0"}), 1.1);
        r.tick(&mut rec, &lib, &Busy::new(), 2.2);
        assert_eq!(last_write(&rec), ":MEAS:CURR?");
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:CURR?", "raw": "+0.1"}), 2.3);
        r.tick(&mut rec, &lib, &Busy::new(), 3.4);
        assert_eq!(last_write(&rec), "MEAS:VOLT?;:MEAS:CURR?");
        answer(&mut r, &mut rec, A, json!({"command": "MEAS:VOLT?;:MEAS:CURR?", "raw": "+5.0;+0.1"}), 3.5);
        assert_eq!(rec.rigs[A]["Reading/module_settings/volts"], LeafValue::scalar("+5.0", "V", "MEAS:VOLT?;:MEAS:CURR?"));
        assert_eq!(r.units[A].mode, "active");
    }

    #[test]
    fn a_stack_with_a_loser_asks_its_winners_alone() {
        let (mut r, mut rec, lib) = setup();
        rec.store.as_mut().unwrap().learn(A, ":MEAS:VOLT?", true, None, 0.5);
        rec.store.as_mut().unwrap().learn(A, ":MEAS:CURR?", false, Some("refused: -113"), 0.5);
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":MEAS:VOLT?");
    }

    #[test]
    fn one_unit_of_a_model_learns_at_a_time() {
        let (mut r, mut rec, lib) = setup();
        rec.ingest(0.0, B, "status", b"online", false);
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        let writes = rec.out.iter().filter(|o| o.topic.ends_with("/Write")).count();
        assert_eq!(writes, 1);
    }

    #[test]
    fn a_state_error_rules_nothing_out_and_local_sends_the_models_own_remote() {
        let (mut r, mut rec, lib) = setup();
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "error": "x", "instrument_errors": ["+550,\"Command not allowed in local\""]}), 1.1);
        assert_eq!(last_write(&rec), ":SYST:REM");
        assert!(answer(&mut r, &mut rec, A, json!({"command": ":SYST:REM", "raw": ""}), 1.2));
        assert!(rec.store.as_ref().unwrap().known(A).is_empty());
        r.tick(&mut rec, &lib, &Busy::new(), 1.3);
        assert_eq!(last_write(&rec), ":MEAS:VOLT?", "the refused one again, after remote");
    }

    #[test]
    fn a_command_error_is_a_loser() {
        let (mut r, mut rec, lib) = setup();
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "error": "x", "instrument_errors": ["-113,\"Undefined header\""]}), 1.1);
        let known = rec.store.as_ref().unwrap().known(A);
        assert_eq!(known, vec![(":MEAS:VOLT?".to_string(), false, Some("refused: -113,\"Undefined header\"".to_string()))]);
    }

    #[test]
    fn a_stack_answered_short_is_asked_alone_from_then_on() {
        let (mut r, mut rec, lib) = setup();
        for q in [":MEAS:VOLT?", ":MEAS:CURR?"] {
            rec.store.as_mut().unwrap().learn(A, q, true, None, 0.5);
        }
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        answer(&mut r, &mut rec, A, json!({"command": "MEAS:VOLT?;:MEAS:CURR?", "raw": "+5.0"}), 1.1);
        assert_eq!(r.units[A].commands.len(), 2);
        r.tick(&mut rec, &lib, &Busy::new(), 1.2);
        assert_eq!(last_write(&rec), ":MEAS:VOLT?");
    }

    #[test]
    fn a_muted_field_leaves_its_stack_and_is_asked_alone_every_ten_minutes() {
        let (mut r, mut rec, lib) = setup();
        for q in [":MEAS:VOLT?", ":MEAS:CURR?"] {
            rec.store.as_mut().unwrap().learn(A, q, true, None, 0.5);
        }
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), "MEAS:VOLT?;:MEAS:CURR?");
        answer(&mut r, &mut rec, A, json!({"command": "MEAS:VOLT?;:MEAS:CURR?", "raw": "+5.0;+0.0"}), 1.1);
        rec.mute_command(format!(r#"{{"device":"{A}","leaf":"Reading/module_settings/amps","on":true}}"#).as_bytes(), false, 2.0);
        r.tick(&mut rec, &lib, &Busy::new(), 10.0);
        assert_eq!(last_write(&rec), ":MEAS:VOLT?", "the stack without the muted field");
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "raw": "+5.1"}), 10.1);
        assert_eq!(last_write(&rec), ":MEAS:CURR?", "then the muted one alone, its first time");
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:CURR?", "raw": "+0.0"}), 10.2);
        assert_eq!(rec.rigs[A]["Reading/module_settings/amps"], LeafValue::scalar("+0.0", "A", ":MEAS:CURR?"));
        r.tick(&mut rec, &lib, &Busy::new(), 20.0);
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "raw": "+5.2"}), 20.1);
        assert_eq!(last_write(&rec), ":MEAS:VOLT?", "the muted one waits its ten minutes");
        r.tick(&mut rec, &lib, &Busy::new(), 611.0);
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "raw": "+5.3"}), 611.1);
        assert_eq!(last_write(&rec), ":MEAS:CURR?");
        assert_eq!(r.status()[A]["muted"], 1);
        rec.mute_command(format!(r#"{{"device":"{A}","leaf":"Reading/module_settings/amps","on":false}}"#).as_bytes(), false, 612.0);
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:CURR?", "raw": "+0.0"}), 612.1);
        r.tick(&mut rec, &lib, &Busy::new(), 700.0);
        assert_eq!(last_write(&rec), "MEAS:VOLT?;:MEAS:CURR?", "unmuted: the whole stack again");
    }

    #[test]
    fn a_bounced_unit_waits_the_longest_backoff_at_once() {
        let (mut r, mut rec, lib) = setup();
        r.tick(&mut rec, &lib, &Busy::new(), 1.0);
        answer(&mut r, &mut rec, A, json!({"command": ":MEAS:VOLT?", "error": "bounced: nothing connected"}), 1.1);
        assert!((r.units[A].next - (1.1 + 300.0)).abs() < 1e-6);
    }
}
