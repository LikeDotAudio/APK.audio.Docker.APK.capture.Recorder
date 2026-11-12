// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! THE RELAY — other programs' writes to a unit, behind the same gate (ROAD-3553).
//!
//! The golden rule of GPIB is one exchange in flight per unit across EVERY
//! asker, and the recorder's askers were not the only ones: WEB.OsApi's tone
//! stepper (a generator's step, the catch-up reads after it) and ⏻ ALL OFF
//! wrote `…/Write` themselves, so a catch-up could land behind a NAB ALL stack
//! on a 34401A — the +521 beep. Now they publish a REQUEST here instead:
//!
//!   APK.audio/System/Protocols/capture-recorder/outgoing/write
//!   {"device": "visa/DMM/34401A/Dev7", "command": ":READ?", "by": "tone-stepper", "ttl_s": 1.0}
//!
//! and the relay queues it per unit and sends it when no other asker holds the
//! unit — first in line, ahead of the recorder's own next round. A request not
//! sent within `ttl_s` (default `relay_ttl_s`) is dropped and counted, never
//! sent late: a catch-up after its moment is a wrong reading. The answer is the
//! unit's own `/Reply`, which the asker that asked hears for itself; the relay
//! only watches it to free the unit (or `relay_timeout_s`, for a write the
//! plugin never answers).
//!
//! WHO ASKED (ROAD-3616): a request may carry `"correlation_id"`. It is then
//! written as `{"command", "correlation_id"}` (PLUGIN.VISA's envelope), the
//! plugin echoes the id on `/Reply`, and the asker — and this relay, freeing
//! the unit — match that answer by id, not by command text, so two askers
//! asking the same query never take each other's answer.
//!
//! DEBUG (2026-11-11, "🐞 Retry with debug"): a request with an id may also say
//! `"trace": true`; the envelope then carries it, and PLUGIN.VISA traces that
//! one exchange step by step under the id. Never added by the relay itself.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{json, Value};

use super::Busy;
use crate::config::Settings;
use crate::recorder::{echoed, Recorder};
use crate::topic::is_unit;

#[derive(Clone, Debug)]
struct Request {
    command: String,
    by: String,
    until: f64,
    /// The asker's id, carried to `/Write` and back on `/Reply` (ROAD-3616).
    id: Option<String>,
    /// The asker asked PLUGIN.VISA to trace this exchange (only with an id).
    trace: bool,
}

impl Request {
    /// What goes on the unit's `/Write`: the command, or its envelope with the asker's id.
    fn payload(&self) -> String {
        match &self.id {
            Some(id) if self.trace => json!({"command": self.command, "correlation_id": id, "trace": true}).to_string(),
            Some(id) => json!({"command": self.command, "correlation_id": id}).to_string(),
            None => self.command.clone(),
        }
    }

    /// Does this `/Reply` answer this request? By id when both carry one; by command
    /// when the reply carries none (a plugin from before the id).
    fn answered_by(&self, env: &Value) -> bool {
        match (&self.id, env.get("correlation_id").and_then(Value::as_str)) {
            (Some(mine), Some(theirs)) => mine == theirs,
            (None, Some(_)) => false,
            (_, None) => self.command == echoed(env),
        }
    }
}

#[derive(Debug, Default)]
struct Unit {
    queue: VecDeque<Request>,
    inflight: Option<(Request, f64)>,
    sent: u64,
    expired: u64,
}

pub struct Relay {
    ttl: f64,
    timeout: f64,
    units: BTreeMap<String, Unit>,
    refused: u64,
}

impl Relay {
    pub fn new(s: &Settings) -> Self {
        Relay { ttl: s.relay_ttl_s, timeout: s.relay_timeout_s, units: BTreeMap::new(), refused: 0 }
    }

    pub fn inflight(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| u.inflight.is_some()).map(|(d, _)| d)
    }

    /// Units another program is WAITING on: a request queued, not yet sent.
    ///
    /// First in line means the askers yield to it. Holding back only a unit with
    /// a relayed write IN FLIGHT was not enough: the relay's turn came after an
    /// answer, but the nabber and the reader handle that answer first and chain
    /// their next stack straight onto the unit, so under NAB ALL + READ ALWAYS
    /// the relay never found it free. Every request then aged past its `ttl_s`
    /// and was dropped unsent — a 33210A's GUI certificate read "no reply within
    /// 8 s" on every command, 2026-11-07. An expired request is popped by the
    /// next `pump`/`tick`, so a unit is held back at most one tick past it.
    pub fn waiting(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| !u.queue.is_empty()).map(|(d, _)| d)
    }

    /// One request off the bus. Returns the device it queued for (to try at once), or None.
    pub fn request(&mut self, payload: &[u8], now: f64) -> Option<String> {
        let doc: Value = serde_json::from_slice(payload).ok()?;
        let device = doc.get("device").and_then(Value::as_str).unwrap_or("").to_string();
        let command = doc.get("command").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if !is_unit(&device) || command.is_empty() {
            self.refused += 1;
            return None;
        }
        let ttl = doc.get("ttl_s").and_then(Value::as_f64).filter(|t| *t > 0.0).unwrap_or(self.ttl);
        let by = doc.get("by").and_then(Value::as_str).unwrap_or("someone").to_string();
        let id = doc.get("correlation_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let trace = id.is_some() && doc.get("trace").and_then(Value::as_bool) == Some(true);
        self.units.entry(device.clone()).or_default().queue.push_back(Request { command, by, until: now + ttl, id, trace });
        Some(device)
    }

    /// Send the next request for one unit, when no other asker holds it.
    pub fn pump(&mut self, device: &str, rec: &mut Recorder, busy: &Busy, now: f64) {
        let timeout = self.timeout;
        let Some(u) = self.units.get_mut(device) else { return };
        if let Some((r, sent)) = &u.inflight {
            let limit = (r.until - sent).max(timeout);
            if now - sent <= limit {
                return;
            }
            u.inflight = None; // a write the plugin never answered: the unit is free again
        }
        while let Some(r) = u.queue.front() {
            if r.until < now {
                u.queue.pop_front();
                u.expired += 1;
            } else {
                break;
            }
        }
        if u.queue.is_empty() || busy.contains(device) || !rec.online {
            return;
        }
        let r = u.queue.pop_front().unwrap();
        rec.write(device, &r.payload());
        u.sent += 1;
        u.inflight = Some((r, now));
    }

    pub fn tick(&mut self, rec: &mut Recorder, busy: &Busy, now: f64) {
        let keys: Vec<String> = self.units.keys().cloned().collect();
        for device in keys {
            self.pump(&device, rec, busy, now);
        }
    }

    /// A `/Reply` (already recorded): frees the unit when it answers the relayed write.
    pub fn reply(&mut self, device: &str, env: &Value) -> bool {
        let Some(u) = self.units.get_mut(device) else { return false };
        if u.inflight.as_ref().map(|(r, _)| r.answered_by(env)).unwrap_or(false) {
            u.inflight = None;
            return true;
        }
        false
    }

    pub fn status(&self) -> Value {
        json!({"ttl_s": self.ttl, "timeout_s": self.timeout, "refused": self.refused,
               "units": self.units.iter().map(|(d, u)| (d.clone(), json!({
                   "queued": u.queue.len(), "sent": u.sent, "expired": u.expired,
                   "inflight": u.inflight.as_ref().map(|(r, t)| json!({"command": r.command, "by": r.by, "sent": t, "id": r.id})),
               }))).collect::<serde_json::Map<_, _>>()})
    }
}
