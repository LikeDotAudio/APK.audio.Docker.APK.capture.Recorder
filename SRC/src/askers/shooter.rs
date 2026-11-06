// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Screen dumps, unit by unit, on a ladder that climbs while whole pictures arrive.
//!
//! The owner's rule (2026-11-04): each unit shoots on 60, 30, 20, 10, 5, 3, 2,
//! 1 s (`screen_ladder`); a whole picture moves it one rung faster; a failure —
//! an error reply, no reply within `screen_timeout_s`, an answer that is not a
//! picture — halves its rung index, a congestion window. From the third failure
//! in a row on the slowest rung the wait doubles up to `screen_max_backoff_s`.
//!
//! WHICH UNITS: a VISA unit whose model's library file declares a screen read
//! (a `nab`/`get` named for display data / screen / hardcopy that asks), unless
//! `screen_models` names the model (measured on the bench) or `screen_devices`
//! overrides the unit. OFF by default since 2026-11-04 (`screens = false`):
//! the traces keep the data to redraw a scope's screen instead.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::nabber::screen_name;
use super::Busy;
use crate::config::Settings;
use crate::library::{text, truthy, verb, Library};
use crate::recorder::{cut, echoed, field, Recorder};

#[derive(Debug)]
struct Unit {
    command: String,
    rung: usize,
    next: f64,
    sent: Option<f64>,
    pictures: u64,
    failures: u64,
    in_row: u32,
    last: Option<f64>,
    why: Option<String>,
}

pub struct Shooter {
    ladder: Vec<f64>,
    timeout: f64,
    max_backoff: f64,
    overrides: BTreeMap<String, String>,
    models: BTreeMap<String, String>,
    units: BTreeMap<String, Unit>,
    unknown: BTreeSet<String>,
}

fn off(cmd: &str) -> bool {
    matches!(cmd.to_lowercase().as_str(), "off" | "none" | "")
}

impl Shooter {
    pub fn new(s: &Settings) -> Self {
        Shooter {
            ladder: if s.screen_ladder.is_empty() { vec![60.0] } else { s.screen_ladder.clone() },
            timeout: s.screen_timeout_s,
            max_backoff: s.screen_max_backoff_s,
            overrides: s.screen_devices.clone(),
            models: s.screen_models.clone(),
            units: BTreeMap::new(),
            unknown: BTreeSet::new(),
        }
    }

    pub fn inflight(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| u.sent.is_some()).map(|(d, _)| d)
    }

    pub fn command_for(&self, device: &str, lib: &Library) -> Option<String> {
        if let Some(cmd) = self.overrides.get(device) {
            return if off(cmd) { None } else { Some(cmd.clone()) };
        }
        let parts: Vec<&str> = device.split('/').collect();
        if parts.len() < 4 || parts[0] != "visa" {
            return None;
        }
        // A command measured on this model wins over its library file, whose
        // family donor table is shared by every unauthored model.
        if let Some(cmd) = self.models.get(parts[2]) {
            return if off(cmd) { None } else { Some(cmd.clone()) };
        }
        let endpoints = lib.endpoints(device);
        for v in ["nab", "get"] {
            for (name, ep) in verb(&endpoints, v) {
                let scpi = text(ep, "scpi");
                if screen_name().is_match(name) && scpi.contains('?') && !truthy(ep.get("args")) {
                    return Some(scpi);
                }
            }
        }
        None
    }

    fn consider(&mut self, device: &str, now: f64, lib: &Library) {
        if self.units.contains_key(device) || self.unknown.contains(device) {
            return;
        }
        match self.command_for(device, lib) {
            None => {
                self.unknown.insert(device.to_string());
            }
            Some(command) => {
                self.units.insert(device.to_string(), Unit { command, rung: 0, next: now, sent: None, pictures: 0, failures: 0, in_row: 0, last: None, why: None });
            }
        }
    }

    fn wait(ladder: &[f64], max_backoff: f64, u: &Unit) -> f64 {
        let base = ladder[u.rung];
        if u.rung == 0 && u.in_row >= 3 {
            return max_backoff.min(base * 2f64.powi((u.in_row - 2).min(60) as i32));
        }
        base
    }

    fn failed(ladder: &[f64], max_backoff: f64, u: &mut Unit, now: f64, why: &str) {
        u.failures += 1;
        u.in_row += 1;
        u.why = Some(cut(why, 200));
        u.rung /= 2;
        u.sent = None;
        u.next = now + Self::wait(ladder, max_backoff, u);
    }

    pub fn tick(&mut self, rec: &mut Recorder, lib: &Library, busy: &Busy, now: f64) {
        let known: Vec<String> = rec.rigs.keys().cloned().collect();
        for device in known {
            self.consider(&device, now, lib);
        }
        let (ladder, max_backoff, timeout) = (&self.ladder, self.max_backoff, self.timeout);
        for (device, u) in self.units.iter_mut() {
            if let Some(sent) = u.sent {
                if now - sent > timeout.max(ladder[u.rung]) {
                    Self::failed(ladder, max_backoff, u, now, "no reply");
                }
            }
            if u.sent.is_none() && now >= u.next {
                if busy.contains(device) {
                    continue; // one exchange per unit: after the one in flight
                }
                if rec.online {
                    rec.write(device, &u.command);
                    u.sent = Some(now);
                }
            }
        }
    }

    /// A `/Reply` (already recorded as a Reply leaf) that may be this unit's shot.
    pub fn reply(&mut self, device: &str, env: &Value, now: f64) {
        let (ladder, max_backoff) = (&self.ladder, self.max_backoff);
        let Some(u) = self.units.get_mut(device) else { return };
        if u.sent.is_none() || echoed(env) != u.command.trim() {
            return;
        }
        if env.get("block").and_then(|b| b.get("sha")).map(|s| truthy(Some(s))).unwrap_or(false) {
            u.pictures += 1;
            u.rung = (u.rung + 1).min(ladder.len() - 1);
            u.last = Some(now);
            u.why = None;
            u.sent = None;
            u.in_row = 0;
            u.next = now + ladder[u.rung];
        } else {
            let why = field(env, "error").unwrap_or_else(|| "answered, but not with a picture".into());
            Self::failed(ladder, max_backoff, u, now, &why);
        }
    }

    pub fn status(&self) -> Value {
        Value::Object(
            self.units
                .iter()
                .map(|(d, u)| {
                    (d.clone(), json!({"command": u.command, "every_s": Self::wait(&self.ladder, self.max_backoff, u),
                                       "pictures": u.pictures, "failures": u.failures, "last": u.last, "why": u.why}))
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::fixture;
    use crate::recorder::tests::recorder;

    const DEV: &str = "visa/Oscilloscope/54600B/Dev7";

    fn lib() -> Library {
        fixture(&[("Oscilloscope", "54600B", json!({"endpoints": {"nab": {"Get_Display_Data": {"scpi": ":DISP:DATA?"}}}}))])
    }

    fn setup() -> (Shooter, Recorder, Library) {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        let mut s = Settings::defaults();
        s.screen_models.clear();
        (Shooter::new(&s), rec, lib())
    }

    fn picture() -> Value {
        json!({"command": ":DISP:DATA?", "block": {"sha": "abc", "bytes": 3, "format": "bmp"}})
    }

    #[test]
    fn the_screen_command_comes_from_the_models_library_file() {
        let (s, _rec, lib) = setup();
        assert_eq!(s.command_for(DEV, &lib).as_deref(), Some(":DISP:DATA?"));
        assert_eq!(s.command_for("visa/Oscilloscope/NOPE/Dev1", &lib), None);
    }

    #[test]
    fn a_measured_model_command_wins_and_an_override_turns_a_unit_off() {
        let (mut s, _rec, lib) = setup();
        s.models.insert("54600B".into(), ":DISP:DATA? TIFF".into());
        assert_eq!(s.command_for(DEV, &lib).as_deref(), Some(":DISP:DATA? TIFF"));
        s.overrides.insert(DEV.into(), "off".into());
        assert_eq!(s.command_for(DEV, &lib), None);
    }

    #[test]
    fn whole_pictures_climb_the_ladder_one_rung_at_a_time() {
        let (mut s, mut rec, lib) = setup();
        let mut now = 1.0;
        for want in [1, 2, 3] {
            s.tick(&mut rec, &lib, &Busy::new(), now);
            s.reply(DEV, &picture(), now + 0.1);
            assert_eq!(s.units[DEV].rung, want);
            now = s.units[DEV].next;
        }
    }

    #[test]
    fn a_failure_halves_the_rung_a_congestion_window() {
        let (mut s, mut rec, lib) = setup();
        s.tick(&mut rec, &lib, &Busy::new(), 1.0);
        s.units.get_mut(DEV).unwrap().rung = 5;
        s.reply(DEV, &json!({"command": ":DISP:DATA?", "error": "timeout"}), 1.1);
        assert_eq!(s.units[DEV].rung, 2);
    }

    #[test]
    fn an_instrument_that_never_answers_backs_off_past_the_ladder() {
        let (mut s, mut rec, lib) = setup();
        let mut now = 1.0;
        for _ in 0..5 {
            s.tick(&mut rec, &lib, &Busy::new(), now);
            s.reply(DEV, &json!({"command": ":DISP:DATA?", "error": "-250"}), now);
            now = s.units[DEV].next;
        }
        assert_eq!(Shooter::wait(&s.ladder, s.max_backoff, &s.units[DEV]), 480.0);
    }

    #[test]
    fn a_text_answer_is_not_a_picture_and_another_command_is_not_this_shot() {
        let (mut s, mut rec, lib) = setup();
        s.tick(&mut rec, &lib, &Busy::new(), 1.0);
        s.reply(DEV, &json!({"command": "*IDN?", "raw": "x"}), 1.1);
        assert!(s.units[DEV].sent.is_some());
        s.reply(DEV, &json!({"command": ":DISP:DATA?", "raw": "x"}), 1.2);
        assert_eq!(s.units[DEV].failures, 1);
    }

    #[test]
    fn a_unit_another_asker_holds_is_not_shot() {
        let (mut s, mut rec, lib) = setup();
        s.tick(&mut rec, &lib, &[DEV.to_string()].into(), 1.0);
        assert!(s.units[DEV].sent.is_none());
    }
}
