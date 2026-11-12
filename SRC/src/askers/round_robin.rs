// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! ROUND ROBIN — a meter cycled through every measurement on its front panel.
//!
//! The owner (2026-11-04): "the grab of the DMM should look at AC DC resistance
//! all the measurements on the front … then it should round robin them … the
//! DMM should always display over time." Ditto the LCR and the supplies.
//!
//! THIS SWITCHES THE METER'S FUNCTION, ON PURPOSE, for the families in
//! `round_robin_families`. WHAT IS CYCLED — the model's library file says: every
//! get/nab whose SCPI is a MEASure query, its optional parameters dropped (SCPI's
//! defaults, autorange), long and short spellings one measurement, in the front
//! panel's order. A function the unit refuses with a command error is a LOSER
//! (nab_known) and dropped for good; +550 sends the model's own go-remote; a
//! silence backs off, doubling, and moves on to the next function.
//!
//! WHAT IT WRITES — `Reading/RoundRobin/<FUNC>` {value, unit, command} and one
//! `reads` row each, so /api/os/captures/reads?leaf=… is that function's series.
//!
//! MUTED (src/repeats.rs): a function whose leaf a person muted is skipped in the cycle and
//! cycled to only every `mute_ask_every_s`, so a change is still caught.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

use super::{in_local, is_loser, norm, remote_command, Busy, REMOTE_EVERY_S};
use crate::config::Settings;
use crate::library::{text, verb, Library};
use crate::recorder::{cut, echoed, field, raw, refused, Recorder};
use crate::rig::LeafValue;
use crate::topic::READING;

/// A measurement's unit when its endpoint declares none — the SCPI function's
/// own (wire vocabulary, not a device list), in the front panel's order.
const FUNCTION_UNITS: [(&str, &str); 11] = [
    ("VOLT", "V"), ("CURR", "A"), ("RES", "Ω"), ("FRES", "Ω"), ("FREQ", "Hz"), ("PER", "s"),
    ("CONT", "Ω"), ("DIOD", "V"), ("CAP", "F"), ("TEMP", "°C"), ("POW", "W"),
];

/// `MEASure:VOLTage:DC?` -> `:MEAS:VOLT:DC?` (SCPI's short form: the capitals).
pub fn short_form(q: &str) -> String {
    let body: String = q.trim().trim_start_matches(':').chars().filter(|c| !c.is_lowercase()).collect::<String>().to_uppercase();
    format!(":{body}")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    pub func: String,
    pub q: String,
    pub unit: String,
}

/// Every MEASure query the model declares, once each, in the front panel's order.
pub fn measurements(endpoints: &Value) -> Vec<Measure> {
    static MEAS: OnceLock<Regex> = OnceLock::new();
    static ARGS: OnceLock<Regex> = OnceLock::new();
    let meas = MEAS.get_or_init(|| Regex::new(r"(?i)^:?MEAS").unwrap());
    let args = ARGS.get_or_init(|| Regex::new(r"\s*<[^>]*>.*$").unwrap());
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for v in ["get", "nab"] {
        let mut eps = verb(endpoints, v);
        eps.sort_by(|a, b| a.0.cmp(b.0));
        for (_name, ep) in eps {
            let scpi = text(ep, "scpi");
            let parts: Vec<&str> = scpi.split(';').collect();
            for part in &parts {
                let q = part.trim();
                if !meas.is_match(q) {
                    continue;
                }
                let q = args.replace(q, "").trim().to_string();
                if !q.ends_with('?') {
                    continue;
                }
                let short = short_form(&q);
                if !seen.insert(short.clone()) {
                    continue;
                }
                let func = match short.strip_prefix(":MEAS:") {
                    Some(rest) => rest.trim_end_matches('?').to_string(),
                    None => "ALL".to_string(),
                };
                let head = func.split(':').next().unwrap_or("");
                let declared = if parts.len() == 1 { ep.get("returns").map(|r| text(r, "unit")).unwrap_or_default() } else { String::new() };
                let unit = if declared.is_empty() {
                    FUNCTION_UNITS.iter().find(|(f, _)| *f == head).map(|(_, u)| u.to_string()).unwrap_or_default()
                } else {
                    declared
                };
                out.push(Measure { func, q: short, unit });
            }
        }
    }
    let rank = |f: &str| {
        let head = f.split(':').next().unwrap_or("");
        FUNCTION_UNITS.iter().position(|(n, _)| *n == head).unwrap_or(FUNCTION_UNITS.len())
    };
    out.sort_by(|a, b| (rank(&a.func), a.func.contains("AC"), &a.func).cmp(&(rank(&b.func), b.func.contains("AC"), &b.func)));
    out
}

pub fn leaf_of(func: &str) -> String {
    format!("{READING}/RoundRobin/{}", func.replace(':', "_"))
}

#[derive(Debug)]
struct Unit {
    cycle: Vec<Measure>,
    i: usize,
    inflight: Option<Measure>,
    sent: f64,
    next: f64,
    backoff: f64,
    remote: Option<String>,
    remote_at: f64,
    rounds: u64,
    last: BTreeMap<String, Value>,
    why: Option<String>,
    /// function -> when a MUTED one was last cycled to
    mute_asked: BTreeMap<String, f64>,
}

pub struct RoundRobin {
    families: BTreeSet<String>,
    every: f64,
    timeout: f64,
    max_backoff: f64,
    /// Functions never cycled to (`round_robin_skip`): continuity and diode BEEP.
    skip: Regex,
    mute_every: f64,
    units: BTreeMap<String, Unit>,
}

impl RoundRobin {
    pub fn new(s: &Settings) -> Self {
        RoundRobin {
            families: s.round_robin_families.iter().cloned().collect(),
            every: s.round_robin_every_s,
            timeout: s.round_robin_timeout_s,
            max_backoff: s.round_robin_max_backoff_s,
            skip: s.round_robin_skip.clone(),
            mute_every: s.mute_ask_every_s,
            units: BTreeMap::new(),
        }
    }

    pub fn inflight(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| u.inflight.is_some()).map(|(d, _)| d)
    }

    fn wants(&self, device: &str) -> bool {
        let parts: Vec<&str> = device.split('/').collect();
        parts.len() >= 4 && parts[0] == "visa" && self.families.contains(parts[1])
    }

    fn consider(&mut self, device: &str, now: f64, rec: &Recorder, lib: &Library) {
        if self.units.contains_key(device) || !self.wants(device) {
            return;
        }
        let endpoints = lib.endpoints(device);
        // NO BEEP CHECKS (owner, 2026-11-07): a 34401A in CONT or DIOD beeps on an open
        // input, so a meter cycled through them beeped all day. Not in the loop.
        let skip = &self.skip;
        let cycle: Vec<Measure> = measurements(&endpoints).into_iter().filter(|m| !skip.is_match(&m.q)).collect();
        let lost: BTreeSet<String> = rec.store.as_ref().map(|s| s.known(device)).unwrap_or_default().into_iter().filter(|r| !r.1).map(|r| r.0).collect();
        let why = if cycle.is_empty() { Some("its library file declares no MEASure query".to_string()) } else { None };
        self.units.insert(device.to_string(), Unit {
            cycle: cycle.into_iter().filter(|c| !lost.contains(&norm(&c.q))).collect(),
            i: 0, inflight: None, sent: 0.0, next: now, backoff: 0.0, remote: remote_command(&endpoints), remote_at: 0.0,
            rounds: 0, last: BTreeMap::new(), why, mute_asked: BTreeMap::new(),
        });
    }

    fn quiet(every: f64, max_backoff: f64, u: &mut Unit, now: f64, why: &str) {
        let doubled = if u.backoff * 2.0 == 0.0 { every * 2.0 } else { u.backoff * 2.0 };
        u.backoff = max_backoff.min(every.max(doubled));
        u.inflight = None;
        u.next = now + u.backoff;
        u.why = Some(cut(why, 200));
        u.i += 1;
    }

    /// FOCUS: this unit's next function is due now, not after `round_robin_every_s`.
    /// A unit backing off after a silence keeps its wait. True when it is due now.
    pub fn hurry(&mut self, device: &str, now: f64) -> bool {
        let Some(u) = self.units.get_mut(device) else { return false };
        if u.inflight.is_some() || u.backoff > 0.0 || u.cycle.is_empty() {
            return false;
        }
        u.next = u.next.min(now);
        true
    }

    pub fn tick(&mut self, rec: &mut Recorder, lib: &Library, busy: &Busy, now: f64) {
        let seen: Vec<String> = rec.rigs.keys().filter(|d| self.wants(d)).cloned().collect();
        for device in seen {
            self.consider(&device, now, rec, lib);
        }
        let (every, timeout, max_backoff, mute_every) = (self.every, self.timeout, self.max_backoff, self.mute_every);
        for (device, u) in self.units.iter_mut() {
            if u.inflight.is_some() && now - u.sent > timeout {
                Self::quiet(every, max_backoff, u, now, "no answer");
            }
            if u.inflight.is_none() && !u.cycle.is_empty() && now >= u.next && !busy.contains(device) && rec.online {
                u.i %= u.cycle.len();
                // a MUTED function is passed over until its slow cadence comes round
                let muted = rec.repeats.muted_of(device);
                let due = |f: &str, u: &Unit| !muted.contains(&leaf_of(f))
                    || now - u.mute_asked.get(f).copied().unwrap_or(f64::MIN) >= mute_every;
                let n = u.cycle.len();
                let Some(j) = (0..n).map(|step| (u.i + step) % n).find(|j| due(&u.cycle[*j].func, u)) else {
                    u.next = now + every; // every function muted, none due yet
                    continue;
                };
                if j < u.i {
                    u.rounds += 1; // passed the end of the cycle
                }
                u.i = j;
                let m = u.cycle[u.i].clone();
                if muted.contains(&leaf_of(&m.func)) {
                    u.mute_asked.insert(m.func.clone(), now);
                }
                rec.write(device, &m.q);
                u.inflight = Some(m);
                u.sent = now;
            }
        }
    }

    /// True when this answer was the round robin's (it landed as a RoundRobin leaf).
    pub fn reply(&mut self, device: &str, env: &Value, now: f64, rec: &mut Recorder) -> bool {
        let (every, max_backoff) = (self.every, self.max_backoff);
        let Some(u) = self.units.get_mut(device) else { return false };
        let Some(m) = u.inflight.clone() else { return false };
        if echoed(env) != m.q {
            return false;
        }
        let said = refused(env).map(|e| e.join(" | ")).unwrap_or_default();
        let error = field(env, "error");
        if let (Some(r), None) = (raw(env), &error) {
            land(every, device, u, &m, r.trim(), now, rec);
        } else if in_local(if said.is_empty() { error.as_deref().unwrap_or("") } else { &said })
            && u.remote.is_some() && now - u.remote_at > REMOTE_EVERY_S && rec.online
        {
            u.remote_at = now;
            let remote = u.remote.clone().unwrap();
            rec.write(device, &remote);
            u.inflight = None;
            u.next = now + 1.0; // the same function again, once it is remote
        } else if !said.is_empty() && is_loser(&said) {
            if let Some(st) = &mut rec.store {
                st.learn(device, &norm(&m.q), false, Some(&cut(&format!("refused: {said}"), 200)), now);
            }
            rec.commit();
            u.cycle.retain(|c| c.q != m.q);
            u.inflight = None;
            u.next = now + every;
            u.why = Some(format!("{} lost: {}", m.q, cut(&said, 120)));
        } else {
            let why = if !said.is_empty() { said } else { error.unwrap_or_else(|| "no answer".into()) };
            Self::quiet(every, max_backoff, u, now, &why);
        }
        true
    }

    pub fn status(&self) -> Value {
        json!({"families": self.families, "every_s": self.every, "units": self.units.iter().map(|(d, u)| {
            (d.clone(), json!({"cycle": u.cycle.iter().map(|c| c.func.clone()).collect::<Vec<_>>(), "rounds": u.rounds, "last": u.last, "why": u.why}))
        }).collect::<serde_json::Map<_, _>>()})
    }
}

fn land(every: f64, device: &str, u: &mut Unit, m: &Measure, raw: &str, now: f64, rec: &mut Recorder) {
    let first = raw.split(',').next().unwrap_or("").trim().trim_matches('"').trim();
    let number = first.parse::<f64>().ok();
    let value = LeafValue::Scalar { value: if number.is_some() { first.to_string() } else { raw.to_string() }, number, unit: m.unit.clone(), command: m.q.clone() };
    let is_first = u.rounds == 0 && !u.last.contains_key(&m.func);
    let learned = norm(&m.q);
    rec.rounded(device, &leaf_of(&m.func), value, if is_first { Some(learned.as_str()) } else { None }, now);
    u.last.insert(m.func.clone(), number.filter(|n| n.is_finite()).map(|n| json!(n)).unwrap_or_else(|| json!(raw)));
    u.i += 1;
    if u.i >= u.cycle.len() {
        u.i = 0;
        u.rounds += 1;
    }
    u.inflight = None;
    u.next = now + every;
    u.backoff = 0.0;
    u.why = None;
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
                "Measure_Voltage_Ac": {"scpi": "MEASure:VOLTage:AC? <range>,<resolution>"},
                "Measure_Voltage_Dc": {"scpi": "MEASure:VOLTage:DC?"},
                "Meas_Volt_Dc_Short": {"scpi": "MEAS:VOLT:DC?"},
                "Measure_Resistance": {"scpi": "MEASure:RESistance?"},
                "Function": {"scpi": "FUNC?"},
            },
            "do": {"Remote": {"scpi": "SYST:REM"}}
        }}))])
    }

    fn setup() -> (RoundRobin, Recorder, Library) {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "status", b"online", false);
        (RoundRobin::new(&Settings::defaults()), rec, lib())
    }

    fn last_write(rec: &Recorder) -> String {
        String::from_utf8(rec.out.iter().rev().find(|o| o.topic.ends_with("/Write")).unwrap().payload.clone()).unwrap()
    }

    #[test]
    fn continuity_and_diode_are_never_cycled_to() {
        let s = Settings::defaults();
        for q in [":MEAS:CONT?", ":MEAS:DIOD?"] {
            assert!(s.round_robin_skip.is_match(q), "{q}");
        }
        for q in [":MEAS:VOLT:DC?", ":MEAS:RES?", ":MEAS:FRES?", ":MEAS:FREQ?"] {
            assert!(!s.round_robin_skip.is_match(q), "{q}");
        }
    }

    #[test]
    fn every_measure_query_once_in_the_front_panels_order() {
        let m = measurements(&lib().endpoints(DEV));
        assert_eq!(m.iter().map(|m| m.q.as_str()).collect::<Vec<_>>(), vec![":MEAS:VOLT:DC?", ":MEAS:VOLT:AC?", ":MEAS:RES?"]);
        assert_eq!(m[0].unit, "V");
        assert_eq!(m[2].unit, "Ω");
        assert_eq!(leaf_of("VOLT:DC"), "Reading/RoundRobin/VOLT_DC");
    }

    #[test]
    fn it_cycles_and_lands_each_function_as_a_number() {
        let (mut rr, mut rec, lib) = setup();
        rr.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":MEAS:VOLT:DC?");
        assert!(rr.reply(DEV, &json!({"command": ":MEAS:VOLT:DC?", "raw": "+1.00000000E+01"}), 1.1, &mut rec));
        let v = &rec.rigs[DEV]["Reading/RoundRobin/VOLT_DC"];
        assert_eq!(serde_json::from_str::<Value>(&v.text()).unwrap()["value"], json!(10.0));
        rr.tick(&mut rec, &lib, &Busy::new(), 2.2);
        assert_eq!(last_write(&rec), ":MEAS:VOLT:AC?");
        assert_eq!(rec.store.as_ref().unwrap().known(DEV).len(), 1, "the first answer is a winner");
    }

    #[test]
    fn a_refused_function_is_dropped_for_good() {
        let (mut rr, mut rec, lib) = setup();
        rr.tick(&mut rec, &lib, &Busy::new(), 1.0);
        rr.reply(DEV, &json!({"command": ":MEAS:VOLT:DC?", "error": "x", "instrument_errors": ["-113,\"Undefined header\""]}), 1.1, &mut rec);
        assert_eq!(rr.units[DEV].cycle.len(), 2);
        let mut again = RoundRobin::new(&Settings::defaults());
        again.tick(&mut rec, &lib, &Busy::new(), 5.0);
        assert_eq!(again.units[DEV].cycle.len(), 2);
    }

    #[test]
    fn a_muted_function_is_passed_over_until_its_slow_cadence() {
        let (mut rr, mut rec, lib) = setup();
        rec.mute_command(format!(r#"{{"device":"{DEV}","leaf":"Reading/RoundRobin/VOLT_AC","on":true}}"#).as_bytes(), false, 0.5);
        let mut asked = Vec::new();
        let mut t = 1.0;
        for _ in 0..6 {
            rr.tick(&mut rec, &lib, &Busy::new(), t);
            let q = last_write(&rec);
            rr.reply(DEV, &json!({"command": q, "raw": "+1.0E+00"}), t + 0.1, &mut rec);
            asked.push(q);
            t += 2.0;
        }
        assert_eq!(asked, vec![":MEAS:VOLT:DC?", ":MEAS:VOLT:AC?", ":MEAS:RES?", ":MEAS:VOLT:DC?", ":MEAS:RES?", ":MEAS:VOLT:DC?"],
                   "asked once (its first time), then passed over");
        rr.tick(&mut rec, &lib, &Busy::new(), 610.0);
        assert_eq!(last_write(&rec), ":MEAS:VOLT:AC?", "ten minutes on: cycled to again");
    }

    #[test]
    fn local_sends_remote_and_silence_backs_off() {
        let (mut rr, mut rec, lib) = setup();
        rr.tick(&mut rec, &lib, &Busy::new(), 100.0);
        rr.reply(DEV, &json!({"command": ":MEAS:VOLT:DC?", "error": "x", "instrument_errors": ["+550,\"not allowed in local\""]}), 100.1, &mut rec);
        assert_eq!(last_write(&rec), ":SYST:REM");
        rr.tick(&mut rec, &lib, &Busy::new(), 101.2);
        rr.tick(&mut rec, &lib, &Busy::new(), 140.0);
        assert_eq!(rr.units[DEV].backoff, 2.0);
        assert_eq!(rr.units[DEV].i, 1);
    }
}
