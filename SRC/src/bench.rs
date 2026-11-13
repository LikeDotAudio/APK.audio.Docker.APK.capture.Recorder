// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The recorder and its askers, as one thing the main loop feeds and ticks.
//!
//! One thread owns all of it (main.rs), so the per-unit gate — one exchange
//! in flight per unit across every asker — is a plain set computed before each
//! asker runs, not a lock.
//!
//! F (FOCUS) and K (KILL) — the Capture Timeline's two buttons beside a track's
//! name (owner, 2026-11-12), retained per unit on topic::FOCUS_ROOT / KILL_ROOT:
//!   FOCUS  the unit's reads (READ ALWAYS, ROUND ROBIN) back to back: the moment
//!          one answers, the next goes — still through the same gate, so one
//!          exchange in flight; the relay still first; an asker whose own turn
//!          has come (NAB ALL every nab_every_s, a trace) goes before the focus,
//!          and the asker that just answered goes last, so the two readers take
//!          turns. A unit backing off keeps its wait. Pressing F IS asking: a
//!          focused unit is read even while STOPped (nothing else is).
//!          THE TRACK'S THICKNESS (owner 2026-11-12: "increases the frequency of
//!          the poll of that device by the scale of the track"): the FOCUS
//!          message carries `scale`, the track's height over its normal height
//!          (F = 4×, the sash any 1..10). A unit focused at scale × is read
//!          every read_active_every_s / × — never sooner, still one in flight;
//!          FOCUS_FULL_SCALE (10×) or no scale at all is back to back.
//!   Ⓡ ARM  (owner 2026-11-12: "record should really capture only the ones with the
//!          record enabled … everything else should be a best effort when idle")
//!          an armed unit (or a FOCUSed one) is asked on its cadence; an UNARMED
//!          one only while no armed unit has an exchange in flight — best effort,
//!          when the bench is idle. What it says is still kept. Nothing armed:
//!          the whole bench is idle-time, as before arming existed. KILL beats both.
//!   KILL   the unit is in every asker's busy set (nothing of the recorder's own
//!          is sent) and the recorder keeps nothing it says (Recorder::killed),
//!          until K is let go. The relay still serves a person's own write. The
//!          status says so (`killed`, `skipped`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Value};

use crate::askers::{nabber::Nabber, reader::Reader, relay::Relay, round_robin::RoundRobin, shooter::Shooter, tracer::Tracer, Busy};
use crate::library::Library;
use crate::recorder::Recorder;
use crate::topic::{control_device, control_of, is_unit, split_topic, MUTE_TOPIC, RECORD_TOPIC, RELAY_TOPIC, SOURCE_FILTER};

/// A FOCUS at this scale (or none given) reads back to back: as fast as the bench answers.
pub const FOCUS_FULL_SCALE: f64 = 10.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Who {
    Nab,
    Shoot,
    Read,
    Round,
    Trace,
    Relay,
}

pub struct Bench {
    pub rec: Recorder,
    pub lib: Library,
    pub nabber: Option<Nabber>,
    pub shooter: Option<Shooter>,
    pub reader: Option<Reader>,
    pub rounder: Option<RoundRobin>,
    pub tracer: Option<Tracer>,
    /// Other programs' writes, behind the same gate (always on).
    pub relay: Relay,
    pub started: f64,
    /// RECORD / STOP — the askers run only while this is on (topic::RECORD_TOPIC). Starts stopped.
    pub recording: bool,
    /// F: capture segment -> unit key, as the retained FOCUS topics say.
    pub focus: BTreeMap<String, String>,
    /// F: unit key -> the track's thickness (1..FOCUS_FULL_SCALE), as its FOCUS message says.
    pub focus_scale: BTreeMap<String, f64>,
    /// F: unit key -> when its readers were last hurried (the pace of a scaled focus).
    paced: HashMap<String, f64>,
    /// Ⓡ: capture segment -> unit key, as the retained ARM topics say.
    pub arm: BTreeMap<String, String>,
    /// Ⓡ: unit key -> its armed items (empty: the whole track).
    pub arm_leaves: BTreeMap<String, BTreeSet<String>>,
    /// K: capture segment -> unit key (mirrored into `rec.killed`).
    pub kill: BTreeMap<String, String>,
    /// A control changed: say the status at the next tick, not in status_every_s.
    pub say_soon: bool,
}

/// A FOCUS message's `scale` (the track's thickness), 1..FOCUS_FULL_SCALE; none or unreadable = full.
/// An ARM message's armed items (`leaves`); none listed = the whole track.
fn arm_leaves(payload: &[u8]) -> BTreeSet<String> {
    serde_json::from_slice::<Value>(payload).ok()
        .and_then(|v| v.get("leaves").and_then(Value::as_array).cloned())
        .unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_string).collect()
}

fn focus_scale(payload: &[u8]) -> f64 {
    serde_json::from_slice::<Value>(payload).ok()
        .and_then(|v| v.get("scale").and_then(Value::as_f64))
        .filter(|x| x.is_finite())
        .map_or(FOCUS_FULL_SCALE, |x| x.clamp(1.0, FOCUS_FULL_SCALE))
}

impl Bench {
    /// The recorder with every asker its settings turn on.
    pub fn new(rec: Recorder, lib: Library, now: f64) -> Self {
        let s = rec.s.clone();
        let mut rec = rec;
        // a session the previous run left open ends where it was last proven (ROAD-3744)
        if let Some(st) = rec.store.as_mut() {
            if st.close_dangling_session(now) {
                println!("   ⏹ [capture-recorder] the last run ended while recording: its session closed at its last status");
            }
        }
        Bench {
            nabber: s.nab_all.then(|| Nabber::new(&s)),
            shooter: s.screens.then(|| Shooter::new(&s)),
            reader: s.read_all.then(|| Reader::new(&s)),
            rounder: s.round_robin.then(|| RoundRobin::new(&s)),
            tracer: s.traces.then(|| Tracer::new(&s)),
            relay: Relay::new(&s),
            rec,
            lib,
            started: now,
            recording: false,
            focus: BTreeMap::new(),
            focus_scale: BTreeMap::new(),
            paced: HashMap::new(),
            arm: BTreeMap::new(),
            arm_leaves: BTreeMap::new(),
            kill: BTreeMap::new(),
            say_soon: false,
        }
    }

    /// The units every asker but `me` has an exchange in flight with.
    fn busy(&self, me: Who) -> Busy {
        let mut out = BTreeSet::new();
        if me != Who::Nab {
            out.extend(self.nabber.iter().flat_map(|a| a.inflight()).cloned());
        }
        if me != Who::Shoot {
            out.extend(self.shooter.iter().flat_map(|a| a.inflight()).cloned());
        }
        if me != Who::Read {
            out.extend(self.reader.iter().flat_map(|a| a.inflight()).cloned());
        }
        if me != Who::Round {
            out.extend(self.rounder.iter().flat_map(|a| a.inflight()).cloned());
        }
        if me != Who::Trace {
            out.extend(self.tracer.iter().flat_map(|a| a.inflight()).cloned());
        }
        if me != Who::Relay {
            out.extend(self.relay.inflight().cloned());
            out.extend(self.relay.waiting().cloned()); // first in line: the askers yield to it
            out.extend(self.rec.killed.iter().cloned()); // KILLed: none of the recorder's own asks
            // Ⓡ: while an armed unit has an exchange in flight, an unarmed one waits — best effort when idle
            if self.armed_busy() {
                out.extend(self.rec.rigs.keys().filter(|d| is_unit(d) && !self.armed(d)).cloned());
            }
        }
        out
    }

    /// Whether this unit is armed (Ⓡ) — a FOCUSed one is too.
    pub fn armed(&self, device: &str) -> bool {
        self.arm.values().any(|d| d == device) || self.focused(device)
    }

    /// Whether any armed unit has an exchange in flight with any asker (the bench is not idle).
    fn armed_busy(&self) -> bool {
        let inflight = self.nabber.iter().flat_map(|a| a.inflight())
            .chain(self.shooter.iter().flat_map(|a| a.inflight()))
            .chain(self.reader.iter().flat_map(|a| a.inflight()))
            .chain(self.rounder.iter().flat_map(|a| a.inflight()))
            .chain(self.tracer.iter().flat_map(|a| a.inflight()))
            .chain(self.relay.inflight());
        inflight.into_iter().any(|d| self.armed(d))
    }

    /// Whether this unit is FOCUSed (and not KILLed: kill wins).
    pub fn focused(&self, device: &str) -> bool {
        self.focus.values().any(|d| d == device) && !self.rec.killed.contains(device)
    }

    /// A retained FOCUS / KILL message.
    fn control(&mut self, which: &str, segment: String, payload: &[u8]) {
        let device = control_device(&segment, payload);
        if which == "arm" {
            let was = self.arm.get(&segment).cloned();
            if let Some(w) = &was {
                self.arm_leaves.remove(w);
            }
            match &device {
                Some(d) => {
                    self.arm.insert(segment, d.clone());
                    self.arm_leaves.insert(d.clone(), arm_leaves(payload));
                }
                None => { self.arm.remove(&segment); }
            }
            if was != device {
                println!("   Ⓡ [capture-recorder] {} {}", if device.is_some() { "ARMED" } else { "disarmed (best effort when idle):" },
                         device.clone().or(was).unwrap_or_default());
            }
            self.say_soon = true;
            return;
        }
        let map = if which == "focus" { &mut self.focus } else { &mut self.kill };
        let was = map.get(&segment).cloned();
        match &device {
            Some(d) => { map.insert(segment, d.clone()); }
            None => { map.remove(&segment); }
        }
        if which == "focus" {
            let scale = device.as_ref().map(|_| focus_scale(payload));
            let before = was.as_ref().and_then(|w| self.focus_scale.get(w).copied());
            if let Some(w) = &was {
                self.focus_scale.remove(w);
                self.paced.remove(w);
            }
            if let (Some(d), Some(x)) = (&device, scale) {
                self.focus_scale.insert(d.clone(), x);
            }
            if was == device && before != scale {
                println!("   🔦 [capture-recorder] FOCUS {} at {}×", device.clone().unwrap_or_default(), scale.unwrap_or(FOCUS_FULL_SCALE));
                self.say_soon = true;
                return;
            }
        }
        if was == device {
            return;
        }
        let who = device.clone().or(was).unwrap_or_default();
        println!("   {} [capture-recorder] {} {who}", if which == "focus" { "🔦" } else { "⛔" },
                 match (which, device.is_some()) { ("focus", true) => "FOCUS", ("focus", false) => "focus let go:",
                                                    (_, true) => "KILL (not asked, not kept):", _ => "kill let go:" });
        self.rec.killed = self.kill.values().cloned().collect();
        self.say_soon = true;
    }

    /// One message off the bus.
    pub fn feed(&mut self, topic: &str, payload: &[u8], retained: bool, now: f64) {
        if let Some((which, segment)) = control_of(topic) {
            self.control(which, segment, payload);
            return;
        }
        if topic == MUTE_TOPIC {
            // MUTE / UNMUTE one reading (src/repeats.rs): said back within a second
            if self.rec.mute_command(payload, retained, now) {
                self.say_soon = true;
            }
            return;
        }
        if topic == RECORD_TOPIC {
            let on = crate::topic::record_on(payload);
            if on != self.recording {
                println!("   {} [capture-recorder] {}", if on { "⏺" } else { "⏹" }, if on { "RECORD" } else { "STOP" });
                // the edge, with its time: the Gantivity chart's session lane (ROAD-3744)
                if let Some(st) = self.rec.store.as_mut() {
                    st.session_edge(now, on, if on { "RECORD" } else { "STOP" });
                }
                self.say_soon = true;
            }
            self.recording = on;
            return;
        }
        if topic == RELAY_TOPIC {
            if !retained {
                if let Some(device) = self.relay.request(payload, now) {
                    let busy = self.busy(Who::Relay);
                    self.relay.pump(&device, &mut self.rec, &busy, now); // at once, when the unit is free
                }
            }
            return;
        }
        let Some((device, leaf)) = split_topic(topic) else { return };
        self.trust(&device, &leaf, payload, retained, now);
        let is_reply = leaf == "Reply" && !payload.is_empty() && !retained;
        if is_reply {
            if let Ok(env) = serde_json::from_slice::<Value>(payload) {
                self.relay.reply(&device, &env); // watched, not taken: whoever asked hears it too
            }
        }
        let answered = self.feed_device(&device, &leaf, payload, retained, now);
        if is_reply {
            // an exchange ended on this unit: the relay's next request may go now
            let busy = self.busy(Who::Relay);
            self.relay.pump(&device, &mut self.rec, &busy, now);
            // FOCUS: and the unit's next read straight away, not at the next tick
            if self.focused(&device) {
                self.hurry(&device, now);
                self.ask(now, answered);
            }
        }
    }

    /// TRUST — what a message says about whether its unit is alive (owner 2026-11-12:
    /// "the device should stop when the tombstone publishes"). Before it is recorded:
    ///   TOMBSTONE  the unit's own document reaped (an empty payload at
    ///              `…/Device/<Family>/<Model>/<Dev…>`), or saying `connected`/`reachable` 0
    ///              or a dead state; or a live Reply that is the plugin's bounce / hold.
    ///   PROOF      a live Reply carrying the unit's answer (`raw`, or the unit's own
    ///              error codes), or a live Reading / Read the plugin got from it.
    /// A retained replay never proves anything: it is how the unit WAS.
    fn trust(&mut self, device: &str, leaf: &str, payload: &[u8], retained: bool, now: f64) {
        let doc_unit = format!("{device}/{leaf}");
        if !is_unit(device) && leaf.starts_with("Dev") && is_unit(&doc_unit) {
            // the unit's own document (it splits to its parent level)
            let dead = if payload.is_empty() {
                Some("its document was reaped".to_string())
            } else {
                serde_json::from_slice::<Value>(payload).ok().and_then(|d| {
                    let zero = |k: &str| d.get(k).map(|v| v.as_i64() == Some(0) || v.as_bool() == Some(false)).unwrap_or(false);
                    let word = ["status", "state", "presence"].iter().find_map(|k| d.get(*k).and_then(Value::as_str)).unwrap_or("");
                    if zero("connected") { Some("connected 0".to_string()) }
                    else if zero("reachable") { Some("reachable 0".to_string()) }
                    else if !word.is_empty() && crate::slots::state_tone(word) == "dead" { Some(word.to_string()) }
                    else { None }
                })
            };
            if let Some(why) = dead {
                self.rec.tombstone(&doc_unit, now, &why);
            }
            return;
        }
        if retained || payload.is_empty() || !is_unit(device) {
            return;
        }
        if leaf == "Reply" {
            let text = String::from_utf8_lossy(payload);
            if crate::recorder::is_bounce(&text) {
                let why = crate::recorder::cut(text.trim(), 120);
                self.rec.tombstone(device, now, &why);
                return;
            }
            let answered = serde_json::from_slice::<Value>(payload).ok().map(|env| {
                env.get("raw").map(|r| !r.is_null()).unwrap_or(false)
                    || env.get("instrument_errors").and_then(Value::as_array).map(|a| !a.is_empty()).unwrap_or(false)
            });
            if answered.unwrap_or(false) {
                self.rec.prove(device, now);
            }
        } else if leaf == "Read" || leaf.starts_with("Reading/") {
            self.rec.prove(device, now);
        }
    }

    /// The pace of a focused unit: seconds between its reads (0 = back to back).
    fn pace_of(&self, device: &str) -> f64 {
        let x = self.focus_scale.get(device).copied().unwrap_or(FOCUS_FULL_SCALE);
        if x >= FOCUS_FULL_SCALE { 0.0 } else { self.rec.s.read_active_every_s / x.max(1.0) }
    }

    /// FOCUS: the unit's readers are due now (each keeps its own backoff) — at a
    /// scaled focus only once its pace has passed since they were last hurried.
    fn hurry(&mut self, device: &str, now: f64) {
        let pace = self.pace_of(device);
        if pace > 0.0 && self.paced.get(device).is_some_and(|t| now < t + pace) {
            return;
        }
        let mut went = false;
        if let Some(r) = &mut self.reader {
            went |= r.hurry(device, now);
        }
        if let Some(r) = &mut self.rounder {
            went |= r.hurry(device, now);
        }
        // the pace runs from the read it hurried — or from the focus's first look, when the
        // reader had not met the unit yet and its own first round is going out now anyway
        if went || pace > 0.0 && !self.paced.contains_key(device) {
            self.paced.insert(device.to_string(), now);
        }
    }

    /// When the main loop should wake for a scaled focus's next read (None: the 1 s tick is soon enough).
    pub fn next_due(&self, now: f64) -> Option<f64> {
        self.focus.values().filter(|d| self.focused(d)).filter_map(|d| {
            let pace = self.pace_of(d);
            (pace > 0.0).then(|| self.paced.get(d).map_or(now, |t| t + pace))
        }).map(|t| t.max(now + 0.05)).reduce(f64::min)
    }

    /// Between ticks: a scaled focus whose pace has come is read now, not at the next tick.
    pub fn pace(&mut self, now: f64) {
        let due: Vec<String> = self.focus.values().filter(|d| self.focused(d) && self.pace_of(d) > 0.0
            && self.paced.get(*d).is_none_or(|t| now >= t + self.pace_of(d))).cloned().collect();
        if due.is_empty() {
            return;
        }
        for d in &due {
            self.hurry(d, now);
        }
        self.ask(now, None);
    }

    /// Which asker claimed a /Reply (None: nobody's — a page's, a relayed write's).
    fn feed_device(&mut self, device: &str, leaf: &str, payload: &[u8], retained: bool, now: f64) -> Option<Who> {
        let (device, leaf) = (device.to_string(), leaf.to_string());
        let mut payload = payload.to_vec();
        let mut reply = None;
        if leaf == "Reply" && !payload.is_empty() && !retained {
            if let Some(t) = &mut self.tracer {
                if t.claims(&device, &payload, now, &mut self.rec) {
                    return Some(Who::Trace); // a trace transfer: it landed as a Trace/<channel> leaf, not as a picture
                }
            }
            let (env, p) = self.rec.picture(now, &device, payload);
            payload = p;
            if let Some(env) = &env {
                let busy = self.busy(Who::Nab);
                if let Some(n) = &mut self.nabber {
                    if n.reply(&device, env, now, &mut self.rec, &busy) {
                        return Some(Who::Nab); // a NAB ALL answer: it landed as Nab/<command> leaves
                    }
                }
                let busy = self.busy(Who::Read);
                if let Some(r) = &mut self.reader {
                    if r.reply(&device, env, now, &mut self.rec, &busy) {
                        return Some(Who::Read); // a READ ALWAYS answer: Reading/<endpoint>/<field> leaves
                    }
                }
                if let Some(r) = &mut self.rounder {
                    if r.reply(&device, env, now, &mut self.rec) {
                        return Some(Who::Round); // a ROUND ROBIN answer: Reading/RoundRobin/<function>
                    }
                }
            }
            reply = env;
        }
        self.rec.ingest(now, &device, &leaf, &payload, retained);
        if let (Some(env), Some(s)) = (&reply, &mut self.shooter) {
            s.reply(&device, env, now);
            return Some(Who::Shoot);
        }
        None
    }

    /// Every asker, once a second.
    pub fn tick(&mut self, now: f64) {
        // a person's or another program's write first, ahead of the recorder's next round
        self.rec.decay(now); // nothing proven for trust_s: tombstoned
        let busy = self.busy(Who::Relay);
        self.relay.tick(&mut self.rec, &busy, now);
        let focused: Vec<String> = self.focus.values().filter(|d| self.focused(d)).cloned().collect();
        for d in &focused {
            self.hurry(d, now);
        }
        if !self.recording && focused.is_empty() {
            return; // STOPPED: nothing of the recorder's own goes out
        }
        self.ask(now, None);
    }

    /// Every asker in turn, each behind the gate. `last`: the asker that just
    /// answered goes last, so a FOCUSed unit's readers take turns and an asker
    /// whose own time has come is never starved by the focus.
    fn ask(&mut self, now: f64, last: Option<Who>) {
        let mut order = vec![Who::Shoot, Who::Nab, Who::Read, Who::Round, Who::Trace];
        if let Some(l) = last {
            order.retain(|w| *w != l);
            order.push(l);
        }
        for who in order {
            // STOPPED: only a FOCUSed unit's readers run, and only for it
            if !self.recording && !matches!(who, Who::Read | Who::Round) {
                continue;
            }
            let mut busy = self.busy(who);
            if !self.recording {
                busy.extend(self.rec.rigs.keys().filter(|d| is_unit(d) && !self.focused(d)).cloned());
            }

            match who {
                Who::Shoot => if let Some(a) = &mut self.shooter { a.tick(&mut self.rec, &self.lib, &busy, now) },
                Who::Nab => if let Some(a) = &mut self.nabber { a.tick(&mut self.rec, &self.lib, &busy, now) },
                Who::Read => if let Some(a) = &mut self.reader { a.tick(&mut self.rec, &self.lib, &busy, now) },
                Who::Round => if let Some(a) = &mut self.rounder { a.tick(&mut self.rec, &self.lib, &busy, now) },
                Who::Trace => if let Some(a) = &mut self.tracer { a.tick(&mut self.rec, &self.lib, &busy, now) },
                Who::Relay => {}
            }
        }
    }

    /// What WEB.OsApi's /api/os/captures shows as `recorder`, and the Recording page's per-unit NAB ALL state.
    pub fn status(&self) -> Value {
        let s = &self.rec.s;
        json!({
            "agent": {"name": "CAPTURE.Recorder", "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id(), "started": self.started},
            "recording": self.recording,
            // F / K as the recorder honours them (the retained topics are the request)
            "focus": self.focus.values().collect::<BTreeSet<_>>(),
            // the track's thickness each focus is honoured at (FOCUS_FULL_SCALE = back to back)
            "focus_scale": self.focus.values().map(|d| (d.clone(), json!(self.focus_scale.get(d).copied().unwrap_or(FOCUS_FULL_SCALE)))).collect::<serde_json::Map<_, _>>(),
            "killed": self.rec.killed,
            // Ⓡ: the armed units and their armed items ([] = the whole track); every other unit best effort when idle
            "armed": self.arm.values().map(|d| (d.clone(), json!(self.arm_leaves.get(d).cloned().unwrap_or_default()))).collect::<serde_json::Map<_, _>>(),
            // TRUST: units in a gap (dead or unproven) — nothing of theirs is kept until they answer
            "offline": self.rec.gap.iter().map(|(d, (since, why))| (d.clone(), json!({"since": since, "why": why}))).collect::<serde_json::Map<_, _>>(),
            "skipped": self.rec.killed.iter().map(|d| (d.clone(), json!("KILL: not asked by RECORD, NAB ALL, READ ALWAYS, ROUND ROBIN or traces, and nothing it says is kept, until K is let go"))).collect::<serde_json::Map<_, _>>(),
            // REPEATING READINGS: the suggestion and the person's mutes (src/repeats.rs)
            "repeats": self.rec.repeats.summary(),
            "screens": self.shooter.as_ref().map(Shooter::status),
            "nabs": self.nabber.as_ref().map(Nabber::status),
            "reading": self.reader.as_ref().map(Reader::status),
            "round_robin": self.rounder.as_ref().map(RoundRobin::status),
            "traces": self.tracer.as_ref().map(Tracer::status),
            "relay": self.relay.status(),
            "database": self.rec.store.as_ref().map(|st| st.path.clone()),
            "library": self.lib.root.as_ref().map(|p| p.display().to_string()),
            "note": self.rec.note,
            "counts": self.rec.counts,
            "devices": self.rec.rigs.len(),
            "with_readings": self.rec.has_readings.len(),
            "rig_every_s": s.rig_every_s, "rig_other_every_s": s.rig_other_every_s,
            "keep_days": s.keep_days, "keep_reads_days": s.keep_reads_days,
            "source": SOURCE_FILTER,
        })
    }

    /// The status into the file, for WEB.OsApi to read.
    pub fn say_status(&mut self, now: f64) {
        self.rec.say_repeats(now); // the retained summary and the problem records, when they changed
        let doc = self.status().to_string();
        if let Some(st) = &mut self.rec.store {
            st.say_status("recorder", now, &doc);
            st.commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::library::fixture;
    use crate::store::Store;
    use crate::topic::PROTOCOLS_ROOT;

    const DEV: &str = "visa/DMM/34401A/Dev7";

    fn bench() -> Bench {
        let lib = fixture(&[("DMM", "34401A", json!({"endpoints": {
            "get": {"Get_Function": {"scpi": "FUNC?"}},
            "nab": {"meter_reading": {"scpi": "READ?", "returns": {"fields": [{"name": "value", "unit": "V"}]}}},
        }}))]);
        let mut rec = Recorder::new(Settings::defaults(), Some(Store::memory()));
        rec.online = true;
        let mut b = Bench::new(rec, lib, 0.0);
        b.recording = true;
        b
    }

    #[test]
    fn stopped_nothing_of_its_own_goes_out_but_the_relay_still_serves() {
        let mut b = bench();
        b.feed(RECORD_TOPIC, b"0", true, 0.5);
        assert!(!b.recording);
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7"), br#"{"model":"34401A"}"#, true, 0.6);
        b.tick(1.0);
        b.tick(2.0);
        assert!(writes(&b).is_empty(), "{:?}", writes(&b));
        b.feed(RELAY_TOPIC, format!(r#"{{"device":"{DEV}","command":"*IDN?","by":"page"}}"#).as_bytes(), false, 2.5);
        b.tick(3.0);
        assert_eq!(writes(&b), vec!["*IDN?".to_string()], "a page's write still goes");
        b.feed(RECORD_TOPIC, br#"{"on": true}"#, true, 3.5);
        assert!(b.recording);
    }

    fn edges(b: &Bench) -> Vec<(f64, bool, String)> {
        let st = b.rec.store.as_ref().unwrap();
        let mut q = st.db.prepare("SELECT ts, recording, why FROM sessions ORDER BY ts").unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))).unwrap().flatten().collect()
    }

    #[test]
    fn every_record_and_stop_edge_is_kept_with_its_time_and_only_the_edges() {
        let mut b = bench();
        b.recording = false;
        b.feed(RECORD_TOPIC, b"1", true, 10.0);
        b.feed(RECORD_TOPIC, b"1", false, 11.0); // said again: no edge
        b.feed(RECORD_TOPIC, b"0", false, 20.0);
        b.feed(RECORD_TOPIC, b"0", false, 21.0);
        b.feed(RECORD_TOPIC, br#"{"on": true}"#, false, 30.0);
        assert_eq!(edges(&b), vec![(10.0, true, "RECORD".into()), (20.0, false, "STOP".into()), (30.0, true, "RECORD".into())]);
    }

    #[test]
    fn a_session_the_last_run_left_open_ends_at_its_last_status() {
        let mut st = Store::memory();
        st.session_edge(100.0, true, "RECORD");
        st.say_status("recorder", 160.0, "{}");
        st.commit();
        let mut rec = Recorder::new(Settings::defaults(), Some(st));
        rec.online = true;
        let lib = fixture(&[]);
        let mut b = Bench::new(rec, lib, 500.0);
        assert_eq!(edges(&b)[1].0, 160.0, "closed where it was last proven, never at the restart");
        assert!(!edges(&b)[1].1);
        // the retained RECORD replayed to the new run: a new session from now
        b.feed(RECORD_TOPIC, b"1", true, 501.0);
        assert_eq!(edges(&b).last().unwrap(), &(501.0, true, "RECORD".to_string()));
        // a clean run leaves nothing to close
        let again = Bench::new(Recorder::new(Settings::defaults(), Some(Store::memory())), fixture(&[]), 0.0);
        assert!(edges(&again).is_empty());
    }

    #[test]
    fn a_record_payload_reads_on_only_when_it_says_so() {
        for on in [&b"1"[..], b"true", b"ON", b"record", br#"{"on":true}"#] {
            assert!(crate::topic::record_on(on), "{:?}", String::from_utf8_lossy(on));
        }
        for off in [&b"0"[..], b"", b"false", b"stop", br#"{"on":false}"#, b"garbage"] {
            assert!(!crate::topic::record_on(off), "{:?}", String::from_utf8_lossy(off));
        }
    }

    fn writes(b: &Bench) -> Vec<String> {
        b.rec.out.iter().filter(|o| o.topic.ends_with("/Write")).map(|o| String::from_utf8(o.payload.clone()).unwrap()).collect()
    }

    /// THE GOLDEN RULE: NAB ALL, READ ALWAYS and the round robin all want this
    /// meter; one exchange goes out, and the next only after its answer.
    #[test]
    fn one_exchange_in_flight_per_unit_across_every_asker() {
        let mut b = bench();
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.tick(1.0);
        assert_eq!(writes(&b).len(), 1, "{:?}", writes(&b));
        b.tick(2.0);
        assert_eq!(writes(&b).len(), 1, "still one, nothing answered");
        let first = writes(&b)[0].clone();
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), json!({"command": first, "raw": "1"}).to_string().as_bytes(), false, 2.1);
        b.tick(3.0);
        assert_eq!(writes(&b).len(), 2);
    }

    #[test]
    fn a_nab_answer_is_a_setting_not_a_reply_leaf_and_the_status_says_so() {
        let mut b = bench();
        b.rec.s.read_all = false;
        b.reader = None;
        b.rounder = None;
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reading/x"), b"1", false, 0.5);
        b.tick(1.0);
        assert_eq!(writes(&b), vec![":FUNC?"]);
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), br#"{"command": ":FUNC?", "raw": "\"VOLT\""}"#, false, 1.1);
        assert!(!b.rec.rigs[DEV].contains_key("Reply"));
        assert!(b.rec.rigs[DEV].contains_key("Nab/Get_Function"));
        b.say_status(2.0);
        let doc: String = b.rec.store.as_ref().unwrap().db.query_row("SELECT doc FROM agent WHERE name='recorder'", [], |r| r.get(0)).unwrap();
        let doc: Value = serde_json::from_str(&doc).unwrap();
        assert_eq!(doc["nabs"][DEV]["good"], 1);
    }

    fn reply(b: &mut Bench, command: &str, now: f64) {
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), json!({"command": command, "raw": "1"}).to_string().as_bytes(), false, now);
    }

    fn relay(b: &mut Bench, command: &str, ttl: f64, now: f64) {
        b.feed(crate::topic::RELAY_TOPIC, json!({"device": DEV, "command": command, "by": "tone-stepper", "ttl_s": ttl}).to_string().as_bytes(), false, now);
    }

    /// ROAD-3553: another program's write (the tone stepper's catch-up) and the
    /// recorder's own askers never have two exchanges in flight on one unit.
    #[test]
    fn a_relayed_write_and_the_askers_never_overlap_on_one_unit() {
        let mut b = bench();
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.tick(1.0);
        assert_eq!(writes(&b).len(), 1, "NAB ALL holds the unit");
        let first = writes(&b)[0].clone();
        relay(&mut b, ":READ?", 5.0, 1.1);
        assert_eq!(writes(&b).len(), 1, "the relayed write waits behind it");
        reply(&mut b, &first, 1.2);
        assert_eq!(writes(&b).last().unwrap(), ":READ?", "sent the moment the unit is free, ahead of the next round");
        b.tick(2.0);
        b.tick(3.0);
        assert_eq!(writes(&b).len(), 2, "nobody else asks while the relayed write is in flight");
        reply(&mut b, ":READ?", 3.1);
        b.tick(4.0);
        assert_eq!(writes(&b).len(), 3, "and the askers go on after its answer");
    }

    #[test]
    fn a_slow_relayed_write_is_not_prematurely_timed_out_before_its_ttl() {
        let mut b = bench();
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.tick(1.0);
        let first = writes(&b)[0].clone();
        // A slow self-test or trace reading with a 35 s TTL:
        relay(&mut b, "*TST?", 35.0, 1.1);
        reply(&mut b, &first, 1.2);
        assert_eq!(writes(&b).last().unwrap(), "*TST?");
        // Past the default 10 s timeout, at 20 s:
        b.tick(20.0);
        assert_eq!(writes(&b).len(), 2, "nobody else may ask while the slow command is still within its TTL");
        reply(&mut b, "*TST?", 25.0);
        b.tick(26.0);
        assert_eq!(writes(&b).len(), 3, "after it answers, the next round may proceed");
    }

    /// 2026-11-07: a unit with many NAB commands chained the next one onto every
    /// answer, so the relay never found it free and every certify ask expired.
    #[test]
    fn a_waiting_relayed_write_goes_before_a_chaining_nab() {
        let lib = fixture(&[("DMM", "34401A", json!({"endpoints": {
            "get": {"Get_Function": {"scpi": "FUNC?"}, "Get_Range": {"scpi": "VOLT:RANG?"},
                    "Get_Nplc": {"scpi": "VOLT:NPLC?"}, "Get_Zero": {"scpi": "ZERO:AUTO?"}},
        }}))]);
        let mut rec = Recorder::new(Settings::defaults(), Some(Store::memory()));
        rec.online = true;
        let mut b = Bench::new(rec, lib, 0.0);
        b.recording = true;
        b.reader = None;
        b.rounder = None;
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.tick(1.0);
        let first = writes(&b).last().unwrap().clone();
        relay(&mut b, "SYSTem:ERRor?", 8.0, 1.1);
        reply(&mut b, &first, 1.2);
        assert_eq!(writes(&b).last().unwrap(), "SYSTem:ERRor?", "{:?}", writes(&b));
    }

    #[test]
    fn a_relayed_write_past_its_ttl_is_dropped_not_sent_late() {
        let mut b = bench();
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.tick(1.0);
        relay(&mut b, ":READ?", 0.5, 1.1);
        b.tick(5.0); // nothing answered NAB ALL; the request's moment passed
        assert!(!writes(&b).contains(&":READ?".to_string()));
        assert_eq!(b.relay.status()["units"][DEV]["expired"], 1);
    }

    /// ROAD-3616: a request with an asker's id goes out enveloped, and only the
    /// reply with that id frees the unit — another asker's same query does not.
    #[test]
    fn a_relayed_write_with_an_id_is_enveloped_and_freed_only_by_its_own_answer() {
        let mut b = bench();
        b.recording = false;
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.feed(crate::topic::RELAY_TOPIC, json!({"device": DEV, "command": "*IDN?", "by": "gui-certificate",
                                                 "correlation_id": "cert-1"}).to_string().as_bytes(), false, 1.0);
        let sent: Value = serde_json::from_str(writes(&b).last().unwrap()).unwrap();
        assert_eq!(sent, json!({"command": "*IDN?", "correlation_id": "cert-1"}));
        let r = |id: &str| json!({"command": "*IDN?", "raw": "x", "correlation_id": id}).to_string();
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), r("page-9").as_bytes(), false, 1.1);
        assert!(b.relay.status()["units"][DEV]["inflight"].is_object(), "someone else's *IDN? answer");
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), r("cert-1").as_bytes(), false, 1.2);
        assert!(b.relay.status()["units"][DEV]["inflight"].is_null());
        // a plugin from before the id answers without one: the command still frees it
        b.feed(crate::topic::RELAY_TOPIC, json!({"device": DEV, "command": "*IDN?", "correlation_id": "cert-2"})
            .to_string().as_bytes(), false, 1.3);
        reply(&mut b, "*IDN?", 1.4);
        assert!(b.relay.status()["units"][DEV]["inflight"].is_null());
    }

    /// 🐞 Retry with debug: a request's `"trace": true` rides its envelope to the unit, never alone.
    #[test]
    fn a_traced_request_carries_trace_on_its_envelope() {
        let mut b = bench();
        b.recording = false;
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
        b.feed(crate::topic::RELAY_TOPIC, json!({"device": DEV, "command": "OPEN 000-999", "by": "retry-debug",
                                                 "correlation_id": "retry-1", "trace": true}).to_string().as_bytes(), false, 1.0);
        let sent: Value = serde_json::from_str(writes(&b).last().unwrap()).unwrap();
        assert_eq!(sent, json!({"command": "OPEN 000-999", "correlation_id": "retry-1", "trace": true}));
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"),
               json!({"command": "OPEN 000-999", "error": "x", "correlation_id": "retry-1"}).to_string().as_bytes(), false, 1.1);
        // no id: no trace, the command goes bare
        b.feed(crate::topic::RELAY_TOPIC, json!({"device": DEV, "command": "*IDN?", "trace": true}).to_string().as_bytes(), false, 1.2);
        assert_eq!(writes(&b).last().unwrap(), "*IDN?");
    }

    // ------------------------------------------------------------- F (FOCUS) and K (KILL)

    fn control(b: &mut Bench, root: &str, on: bool, now: f64) {
        let topic = format!("{root}/{}", crate::topic::capture_segment(DEV));
        let body = if on { json!({"device": DEV, "on": true, "by": "capture-timeline"}).to_string().into_bytes() } else { Vec::new() };
        b.feed(&topic, &body, true, now);
    }

    fn online(b: &mut Bench) {
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/status"), b"online", false, 0.5);
    }

    fn read_reply(b: &mut Bench, value: &str, now: f64) {
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), json!({"command": "READ?", "raw": value}).to_string().as_bytes(), false, now);
    }

    fn reads_rows(b: &Bench) -> i64 {
        b.rec.store.as_ref().unwrap().db.query_row("SELECT COUNT(*) FROM reads WHERE device=?", [DEV], |r| r.get(0)).unwrap()
    }

    /// A qualified meter, READ ALWAYS alone (NAB ALL off unless a test turns it on).
    fn reading_bench() -> Bench {
        let mut b = bench();
        b.nabber = None;
        b.rec.store.as_mut().unwrap().learn(DEV, ":READ?", true, None, 0.0);
        online(&mut b);
        b
    }

    /// FOCUS: the moment a read answers the next goes — not after read_active_every_s —
    /// and never two at once; let go, the unit is back on its own cadence.
    #[test]
    fn focus_reads_back_to_back_one_in_flight_and_letting_go_restores_the_cadence() {
        let mut b = reading_bench();
        control(&mut b, crate::topic::FOCUS_ROOT, true, 0.6);
        assert!(b.focused(DEV));
        b.tick(1.0);
        assert_eq!(writes(&b), vec!["READ?"]);
        b.tick(1.5);
        assert_eq!(writes(&b).len(), 1, "one in flight: nothing more until it answers");
        read_reply(&mut b, "+1.0", 1.1);
        assert_eq!(writes(&b).len(), 2, "answered: the next read at once, before the next tick");
        read_reply(&mut b, "+1.1", 1.2);
        read_reply(&mut b, "+1.2", 1.3);
        assert_eq!(writes(&b).len(), 4);
        assert!(b.rec.rigs[DEV].contains_key("Reading/meter_reading/value"));
        control(&mut b, crate::topic::FOCUS_ROOT, false, 1.35);
        assert!(!b.focused(DEV));
        read_reply(&mut b, "+1.3", 1.4);
        b.tick(2.0);
        b.tick(3.0);
        assert_eq!(writes(&b).len(), 4, "let go: read_active_every_s again");
        b.tick(6.5);
        assert_eq!(writes(&b).len(), 5);
    }

    fn control_scaled(b: &mut Bench, scale: f64, now: f64) {
        let topic = format!("{}/{}", crate::topic::FOCUS_ROOT, crate::topic::capture_segment(DEV));
        b.feed(&topic, json!({"device": DEV, "on": true, "scale": scale}).to_string().as_bytes(), true, now);
    }

    /// THE TRACK'S THICKNESS: F at 4× reads every read_active_every_s / 4 — not back
    /// to back, not on the plain cadence; the sash to 10× is back to back again.
    #[test]
    fn a_focus_scale_reads_that_many_times_as_often_and_ten_is_back_to_back() {
        let mut b = reading_bench();
        let pace = b.rec.s.read_active_every_s / 4.0;
        control_scaled(&mut b, 4.0, 0.6);
        assert!(b.focused(DEV));
        assert_eq!(b.status()["focus_scale"][DEV], json!(4.0));
        b.tick(1.0);
        assert_eq!(writes(&b).len(), 1);
        read_reply(&mut b, "+1.0", 1.1);
        assert_eq!(writes(&b).len(), 1, "answered: at 4× the next waits for its pace {:?}", writes(&b));
        let due = b.next_due(1.1).unwrap();
        assert!((due - (1.0 + pace)).abs() < 1e-9, "the loop wakes for it: {due}");
        b.pace(due - 0.1);
        assert_eq!(writes(&b).len(), 1);
        b.pace(due);
        assert_eq!(writes(&b).len(), 2, "its pace came: read between ticks");
        read_reply(&mut b, "+1.1", due + 0.1);
        control_scaled(&mut b, 10.0, due + 0.2);
        assert_eq!(b.status()["focus_scale"][DEV], json!(10.0));
        b.tick(due + 0.3);
        assert_eq!(writes(&b).len(), 3);
        read_reply(&mut b, "+1.2", due + 0.4);
        assert_eq!(writes(&b).len(), 4, "10×: back to back");
        assert!(b.next_due(due + 0.4).is_none());
    }

    #[test]
    fn a_focus_scale_is_clamped_and_none_is_full() {
        assert_eq!(super::focus_scale(br#"{"scale": 0.2}"#), 1.0);
        assert_eq!(super::focus_scale(br#"{"scale": 40}"#), super::FOCUS_FULL_SCALE);
        assert_eq!(super::focus_scale(br#"{"on": true}"#), super::FOCUS_FULL_SCALE);
        assert_eq!(super::focus_scale(br#"{"scale": 2.5}"#), 2.5);
    }

    /// Ⓡ ARM: while an armed unit has an exchange in flight, an unarmed one is not asked;
    /// the moment the bench is idle it is. Nothing armed: everything asked as before.
    #[test]
    fn an_unarmed_unit_waits_while_an_armed_one_is_in_flight() {
        let mut b = reading_bench();
        const OTHER: &str = "visa/DMM/34401A/Dev8";
        b.rec.store.as_mut().unwrap().learn(OTHER, ":READ?", true, None, 0.0);
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev8/status"), b"online", false, 0.5);
        let topic = format!("{}/{}", crate::topic::ARM_ROOT, crate::topic::capture_segment(DEV));
        b.feed(&topic, json!({"device": DEV, "on": true, "leaves": ["Reading/meter_reading/value"]}).to_string().as_bytes(), true, 0.6);
        assert!(b.armed(DEV) && !b.armed(OTHER));
        assert_eq!(b.status()["armed"][DEV], json!(["Reading/meter_reading/value"]));
        let to = |b: &Bench, d: &str| b.rec.out.iter().filter(|o| o.topic.ends_with("/Write") && o.topic.contains(&d.replace("visa/", "visa/Device/"))).count();
        // the armed unit's exchange already in flight (a person's write through the relay)
        b.feed(RELAY_TOPIC, format!(r#"{{"device":"{DEV}","command":"*IDN?","by":"page"}}"#).as_bytes(), false, 0.9);
        assert_eq!(to(&b, DEV), 1);
        assert!(b.armed_busy());
        b.tick(1.0);
        assert_eq!(to(&b, OTHER), 0, "the unarmed one waits: an armed one is in flight");
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), json!({"command": "*IDN?", "raw": "HP,34401A"}).to_string().as_bytes(), false, 1.1);
        b.tick(2.0);
        b.tick(3.0);
        assert!(to(&b, OTHER) >= 1, "idle: best effort, asked now");
        b.feed(&topic, b"", true, 2.1);
        assert!(!b.armed(DEV));
    }

    /// FOCUS never starves another asker past its own rule: NAB ALL's turn
    /// (nab_every_s) comes and it goes before the next focused read.
    #[test]
    fn focus_yields_to_an_asker_whose_turn_has_come() {
        let mut b = bench();
        b.reader = Some(crate::askers::reader::Reader::new(&b.rec.s));
        b.rec.store.as_mut().unwrap().learn(DEV, ":READ?", true, None, 0.0);
        b.rec.store.as_mut().unwrap().learn(DEV, ":FUNC?", true, None, 0.0);
        online(&mut b);
        control(&mut b, crate::topic::FOCUS_ROOT, true, 0.6);
        b.tick(1.0);
        let first = writes(&b)[0].clone();
        assert_eq!(first, ":FUNC?", "NAB ALL was due first: {:?}", writes(&b));
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), br#"{"command": ":FUNC?", "raw": "\"VOLT\""}"#, false, 1.1);
        assert_eq!(writes(&b).last().unwrap(), "READ?", "then the focused read at once");
        let mut t = 1.2;
        let mut n = 0;
        while t < 13.0 {
            if writes(&b).last().unwrap() == "READ?" { read_reply(&mut b, &format!("+{n}"), t); } else {
                b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), json!({"command": ":FUNC?", "raw": format!("\"V{n}\"")}).to_string().as_bytes(), false, t);
            }
            n += 1;
            t += 0.25;
        }
        let w = writes(&b);
        assert!(w.iter().filter(|q| *q == "READ?").count() > 30, "back to back: {}", w.len());
        assert!(w.iter().skip(1).any(|q| q == ":FUNC?"), "NAB ALL had its turn within nab_every_s");
        let pairs = w.windows(2).filter(|p| p[0] == ":FUNC?" && p[1] == ":FUNC?").count();
        assert_eq!(pairs, 0, "and the focus came straight back after it");
    }

    /// Pressing F is asking: STOPped, a focused unit is still read, nothing else is.
    #[test]
    fn stopped_a_focused_unit_is_read_and_nothing_else() {
        let mut b = reading_bench();
        b.recording = false;
        b.tick(1.0);
        assert!(writes(&b).is_empty());
        control(&mut b, crate::topic::FOCUS_ROOT, true, 1.5);
        b.tick(2.0);
        assert_eq!(writes(&b), vec!["READ?"]);
    }

    /// KILL: nothing asked, nothing kept, the status says so — and the relay still
    /// serves a person's own write. Let go, it is read and recorded again.
    #[test]
    fn kill_stops_asking_and_keeping_and_says_so_until_let_go() {
        let mut b = reading_bench();
        control(&mut b, crate::topic::KILL_ROOT, true, 0.6);
        let before = reads_rows(&b);
        b.tick(1.0);
        b.tick(10.0);
        assert!(writes(&b).is_empty(), "{:?}", writes(&b));
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reading/volts"), b"1.0", false, 10.1);
        assert_eq!(reads_rows(&b), before, "nothing it says is kept");
        assert!(!b.rec.rigs.get(DEV).map(|r| r.contains_key("Reading/volts")).unwrap_or(false));
        let st = b.status();
        assert_eq!(st["killed"], json!([DEV]));
        assert!(st["skipped"][DEV].as_str().unwrap().contains("KILL"));
        assert!(b.say_soon, "the change is said at the next tick");
        b.feed(RELAY_TOPIC, format!(r#"{{"device":"{DEV}","command":"*IDN?","by":"page"}}"#).as_bytes(), false, 10.2);
        assert_eq!(writes(&b), vec!["*IDN?"], "a person's own write still goes");
        b.feed(&format!("{PROTOCOLS_ROOT}/visa/Device/DMM/34401A/Dev7/Reply"), br#"{"command": "*IDN?", "raw": "HP"}"#, false, 10.3);
        control(&mut b, crate::topic::KILL_ROOT, false, 10.4);
        assert!(b.status()["killed"].as_array().unwrap().is_empty());
        b.tick(11.0);
        assert_eq!(writes(&b).last().unwrap(), "READ?", "let go: asked again");
        read_reply(&mut b, "+2.0", 11.1);
        assert!(b.rec.rigs[DEV].contains_key("Reading/meter_reading/value"), "and kept again");
    }

    /// K pressed with a read in flight: its answer is not kept, nothing follows it,
    /// and K wins over F.
    #[test]
    fn kill_drops_the_answer_in_flight_and_wins_over_focus() {
        let mut b = reading_bench();
        control(&mut b, crate::topic::FOCUS_ROOT, true, 0.6);
        b.tick(1.0);
        assert_eq!(writes(&b), vec!["READ?"]);
        control(&mut b, crate::topic::KILL_ROOT, true, 1.05);
        assert!(!b.focused(DEV));
        read_reply(&mut b, "+9.9", 1.1);
        assert_eq!(writes(&b).len(), 1, "no next read");
        assert!(!b.rec.rigs.get(DEV).map(|r| r.contains_key("Reading/meter_reading/value")).unwrap_or(false));
        b.tick(2.0);
        b.tick(40.0);
        assert_eq!(writes(&b).len(), 1);
    }

    // ------------------------------------------------------------- TRUST: tombstones and gaps

    const DOC: &str = "APK.audio/System/Protocols/visa/Device/DMM/34401A/Dev7";

    fn rigs_rows(b: &Bench) -> i64 {
        b.rec.store.as_ref().unwrap().db.query_row("SELECT COUNT(*) FROM rigs WHERE device=?", [DEV], |r| r.get(0)).unwrap()
    }

    fn nulls(b: &Bench) -> i64 {
        b.rec.store.as_ref().unwrap().db.query_row("SELECT COUNT(*) FROM reads WHERE device=? AND value IS NULL", [DEV], |r| r.get(0)).unwrap()
    }

    fn rows_of(b: &Bench, leaf: &str) -> i64 {
        b.rec.store.as_ref().unwrap().db.query_row("SELECT COUNT(*) FROM reads WHERE device=? AND leaf=?", [DEV, leaf], |r| r.get(0)).unwrap()
    }

    /// A unit that answered, then its document reaped (the tombstone): ONE NULL per value,
    /// no rigs after, nothing kept — and the gap ends only when it answers again.
    #[test]
    fn a_reaped_document_starts_a_gap_one_null_no_rigs_until_it_answers() {
        let mut b = reading_bench();
        b.tick(1.0);
        read_reply(&mut b, "+1.0", 1.1);
        assert!(b.rec.trusted(DEV, 1.2));
        let rigs = rigs_rows(&b);
        assert!(rigs > 0);
        b.feed(DOC, b"", false, 2.0);
        assert!(b.rec.gap.contains_key(DEV) && !b.rec.trusted(DEV, 2.1));
        assert_eq!(nulls(&b), 1, "one NULL for its one value: the gap starts");
        let newest: Option<String> = b.rec.store.as_ref().unwrap().db
            .query_row("SELECT value FROM reads WHERE device=? AND leaf='Reading/meter_reading/value' ORDER BY ts DESC LIMIT 1", [DEV], |r| r.get(0)).unwrap();
        assert_eq!(newest, None);
        // stale retained values still sitting on the bus: no rigs, nothing kept, not a NULL every flush
        b.feed(&format!("{DOC}/Reading/volts"), b"5.0", true, 3.0);
        for t in [11.0, 21.0, 31.0] { b.rec.flush(t); }
        b.feed(DOC, b"", false, 32.0);
        assert_eq!(rigs_rows(&b), rigs, "no rig of a dead unit");
        assert_eq!(nulls(&b), 1, "one NULL, not one per flush or per tombstone");
        assert_eq!(b.status()["offline"][DEV]["why"], "its document was reaped");
        // proven alive: a real answer
        b.tick(40.0);
        read_reply(&mut b, "+2.0", 40.1);
        assert!(!b.rec.gap.contains_key(DEV), "the gap ends at its answer");
        assert!(rigs_rows(&b) > rigs, "and its rigs resume");
    }

    /// connected 0 / reachable 0 on its document is a tombstone too; a bounced Reply
    /// is one, and neither it nor a Write is ever kept as a read.
    #[test]
    fn a_bounce_and_a_write_are_not_data_and_a_bounce_is_a_tombstone() {
        let mut b = reading_bench();
        b.tick(1.0);
        read_reply(&mut b, "+1.0", 1.1);
        b.feed(&format!("{DOC}/Write"), b"SYST:VERS?", false, 2.0);
        b.feed(&format!("{DOC}/Reply"), br#"{"command":"SYST:VERS?","error":"bounced: no connected resource for this device right now"}"#, false, 2.1);
        assert_eq!(rows_of(&b, "Write"), 0, "a Write is an attempt, not a read");
        assert_eq!(rows_of(&b, "Reply"), 0, "a bounce is not the unit speaking");
        assert!(b.rec.gap.contains_key(DEV), "unreachable is dead");
        let mut c = reading_bench();
        c.feed(DOC, br#"{"model":"34401A","connected":1,"reachable":0}"#, false, 1.0);
        c.tick(1.5);
        read_reply(&mut c, "+1", 1.6);
        c.feed(DOC, br#"{"model":"34401A","connected":0,"reachable":0}"#, false, 2.0);
        assert_eq!(c.status()["offline"][DEV]["why"], "connected 0");
    }

    /// A rig is legitimate only from values proven within trust_s: a retained value from
    /// before is left out, and a unit unproven past trust_s is tombstoned.
    #[test]
    fn a_rig_holds_only_values_proven_within_the_trust_window() {
        let mut b = reading_bench();
        b.feed(&format!("{DOC}/Reading/Get_Volt"), b"6.0E+1", true, 0.7); // retained, from days ago
        b.rec.flush(0.8);
        assert_eq!(rigs_rows(&b), 0, "nothing proven yet: no rig at all");
        b.tick(1.0);
        read_reply(&mut b, "+1.0", 1.1);
        let rig = &b.rec.written[DEV].2;
        assert!(rig.contains_key("Reading/meter_reading/value"));
        assert!(!rig.contains_key("Reading/Get_Volt"), "a retained value is not a reading");
        let trust = b.rec.s.trust_s;
        b.recording = false; // nobody asks it any more
        b.tick(1.1 + trust + 1.0);
        assert!(b.rec.gap.contains_key(DEV), "nothing proven for trust_s: not trusted");
        assert_eq!(nulls(&b), 1);
    }

    /// A unit whose retained topics replay at the start but which never answers (its
    /// document was reaped while the recorder was down) is tombstoned after trust_s too.
    #[test]
    fn a_unit_never_proven_since_the_start_is_offline_after_the_trust_window() {
        let mut b = reading_bench();
        b.recording = false;
        b.feed(&format!("{DOC}/Reading/Get_Volt"), b"6.0E+1", true, 0.7);
        b.tick(1.0);
        assert!(!b.rec.gap.contains_key(DEV));
        b.tick(1.0 + b.rec.s.trust_s + 1.0);
        assert_eq!(b.status()["offline"][DEV]["why"], "never proven since the recorder started");
        assert_eq!(nulls(&b), 0, "nothing was recorded: no gap to close");
    }

    #[test]
    fn a_request_for_no_unit_is_refused() {
        let mut b = bench();
        b.feed(crate::topic::RELAY_TOPIC, br#"{"device": "nic/eth0", "command": "x"}"#, false, 1.0);
        b.feed(crate::topic::RELAY_TOPIC, b"not json", false, 1.0);
        assert!(writes(&b).is_empty());
        assert_eq!(b.relay.status()["refused"], 1);
    }
}
