// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The recorder and its askers, as one thing the main loop feeds and ticks.
//!
//! One thread owns all of it (main.rs), so the per-unit gate — one exchange
//! in flight per unit across every asker — is a plain set computed before each
//! asker runs, not a lock.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::askers::{nabber::Nabber, reader::Reader, round_robin::RoundRobin, shooter::Shooter, tracer::Tracer, Busy};
use crate::library::Library;
use crate::recorder::Recorder;
use crate::topic::{split_topic, SOURCE_FILTER};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    Nab,
    Shoot,
    Read,
    Round,
    Trace,
}

pub struct Bench {
    pub rec: Recorder,
    pub lib: Library,
    pub nabber: Option<Nabber>,
    pub shooter: Option<Shooter>,
    pub reader: Option<Reader>,
    pub rounder: Option<RoundRobin>,
    pub tracer: Option<Tracer>,
    pub started: f64,
}

impl Bench {
    /// The recorder with every asker its settings turn on.
    pub fn new(rec: Recorder, lib: Library, now: f64) -> Self {
        let s = rec.s.clone();
        Bench {
            nabber: s.nab_all.then(|| Nabber::new(&s)),
            shooter: s.screens.then(|| Shooter::new(&s)),
            reader: s.read_all.then(|| Reader::new(&s)),
            rounder: s.round_robin.then(|| RoundRobin::new(&s)),
            tracer: s.traces.then(|| Tracer::new(&s)),
            rec,
            lib,
            started: now,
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
        out
    }

    /// One message off the bus.
    pub fn feed(&mut self, topic: &str, payload: &[u8], retained: bool, now: f64) {
        let Some((device, leaf)) = split_topic(topic) else { return };
        let mut payload = payload.to_vec();
        let mut reply = None;
        if leaf == "Reply" && !payload.is_empty() && !retained {
            if let Some(t) = &mut self.tracer {
                if t.claims(&device, &payload, now, &mut self.rec) {
                    return; // a trace transfer: it landed as a Trace/<channel> leaf, not as a picture
                }
            }
            let (env, p) = self.rec.picture(now, &device, payload);
            payload = p;
            if let Some(env) = &env {
                let busy = self.busy(Who::Nab);
                if let Some(n) = &mut self.nabber {
                    if n.reply(&device, env, now, &mut self.rec, &busy) {
                        return; // a NAB ALL answer: it landed as Nab/<command> leaves
                    }
                }
                let busy = self.busy(Who::Read);
                if let Some(r) = &mut self.reader {
                    if r.reply(&device, env, now, &mut self.rec, &busy) {
                        return; // a READ ALWAYS answer: Reading/<endpoint>/<field> leaves
                    }
                }
                if let Some(r) = &mut self.rounder {
                    if r.reply(&device, env, now, &mut self.rec) {
                        return; // a ROUND ROBIN answer: Reading/RoundRobin/<function>
                    }
                }
            }
            reply = env;
        }
        self.rec.ingest(now, &device, &leaf, &payload, retained);
        if let (Some(env), Some(s)) = (&reply, &mut self.shooter) {
            s.reply(&device, env, now);
        }
    }

    /// Every asker, once a second.
    pub fn tick(&mut self, now: f64) {
        let busy = self.busy(Who::Shoot);
        if let Some(a) = &mut self.shooter {
            a.tick(&mut self.rec, &self.lib, &busy, now);
        }
        let busy = self.busy(Who::Nab);
        if let Some(a) = &mut self.nabber {
            a.tick(&mut self.rec, &self.lib, &busy, now);
        }
        let busy = self.busy(Who::Read);
        if let Some(a) = &mut self.reader {
            a.tick(&mut self.rec, &self.lib, &busy, now);
        }
        let busy = self.busy(Who::Round);
        if let Some(a) = &mut self.rounder {
            a.tick(&mut self.rec, &self.lib, &busy, now);
        }
        let busy = self.busy(Who::Trace);
        if let Some(a) = &mut self.tracer {
            a.tick(&mut self.rec, &self.lib, &busy, now);
        }
    }

    /// What WEB.OsApi's /api/os/captures shows as `recorder`, and the Recording page's per-unit NAB ALL state.
    pub fn status(&self) -> Value {
        let s = &self.rec.s;
        json!({
            "agent": {"name": "CAPTURE.Recorder", "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id(), "started": self.started},
            "screens": self.shooter.as_ref().map(Shooter::status),
            "nabs": self.nabber.as_ref().map(Nabber::status),
            "reading": self.reader.as_ref().map(Reader::status),
            "round_robin": self.rounder.as_ref().map(RoundRobin::status),
            "traces": self.tracer.as_ref().map(Tracer::status),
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
        Bench::new(rec, lib, 0.0)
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
}
