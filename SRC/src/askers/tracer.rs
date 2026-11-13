// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! A scope's traces kept as the data to redraw them, not as a picture.
//!
//! The owner (2026-11-04): "the BMP extract from the scopes is a little much. I
//! would rather the data to recreate it to be kept". So for every scope that
//! records, every `trace_every_s`, for each channel it DISPLAYS
//! (`:CHAN<n>:DISP?`, n up to the model's `channels`):
//!
//!   1. `:WAV:SOUR CHAN<n>;:WAV:FORM BYTE;:WAV:POIN <trace_points>;<preamble query>`
//!   2. `<data query>` — the points, one byte each (a definite-length block),
//!
//! and the rig gets ONE leaf per channel, `Trace/CHAN<n>`: the points and the
//! preamble (start, stop, x/y increment, origin, reference) — volts =
//! (p - y_reference) * y_increment + y_origin. About 3 KB for 1000 points
//! against ~300 KB for a BMP.
//!
//! WHICH SCOPES: the model's library file declares a waveform data query and a
//! preamble query, and a channel count. `trace_devices`: `<device>=off`.
//!
//! AND EVERY SWEPT BOX (ROAD-3543): a spectrum analyser or VNA whose library
//! declares a trace-data query and its frequency span gets the same
//! `Trace/<source>` leaf from `sweep.rs`, asked the same way — one exchange in
//! flight, behind the same busy gate, filled into the same Rig slot.
//! The transfer settings are the only thing it sets; they choose what the next
//! transfer sends, not what the scope acquires or shows — EXCEPT THE ZOOM LADDER.
//!
//! THE ZOOM LADDER (owner, 2026-11-12): "a forest brush tree branch leaf pore sort
//! of zoom in on the signal … several zoom shots". Every `trace_zoom_every_s` the
//! capture asks the scope's timebase range with its shown channels; the person's
//! view is the forest; then for each further level the range goes `trace_zoom_factor`
//! × tighter (`:TIM:RANG r;:DIG CHAN1,…;:TIM:RANG?` — the scope says the range it
//! really took), each shown channel is read, and lands as `Trace/Zoom/<level>/CHAN<n>`
//! with `zoom`, `level` and `range` in it. A range the scope will not go below ends
//! the ladder there. Last, ALWAYS — after a failure too — the scope gets its own
//! range back and `:RUN`. The spellings are the model's library's.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::OnceLock;

use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::{backoff, rooted, Busy};
use crate::config::Settings;
use crate::library::{text, truthy, verb, Library};
use crate::recorder::{cut, echoed, field, split_answers, Recorder};

#[path = "sweep.rs"]
mod sweep;
use sweep::{span_of, sweep_commands, sweep_doc, Sweep};

const PREAMBLE_FIELDS: [&str; 10] = ["format", "type", "points", "count", "x_increment", "x_origin", "x_reference", "y_increment", "y_origin", "y_reference"];

/// (data query, preamble query) a model's library file declares, or None.
pub fn trace_commands(endpoints: &Value) -> Option<(String, String)> {
    static DATA: OnceLock<Regex> = OnceLock::new();
    static PRE: OnceLock<Regex> = OnceLock::new();
    let data_re = DATA.get_or_init(|| Regex::new(r"(?i)^:?WAV(eform)?:DATA\?$").unwrap());
    let pre_re = PRE.get_or_init(|| Regex::new(r"(?i)^:?WAV(eform)?:PRE(amble)?\?$").unwrap());
    let (mut data, mut pre) = (None, None);
    for v in ["get", "nab"] {
        for (_n, ep) in verb(endpoints, v) {
            let q = text(ep, "scpi").trim().to_string();
            if truthy(ep.get("args")) {
                continue;
            }
            if data.is_none() && data_re.is_match(&q) {
                data = Some(rooted(&q));
            }
            if pre.is_none() && pre_re.is_match(&q) {
                pre = Some(rooted(&q));
            }
        }
    }
    Some((data?, pre?))
}

/// The ten preamble fields by name, numbers as numbers.
pub fn preamble(raw: &str) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, t) in PREAMBLE_FIELDS.iter().zip(raw.trim().split(',')) {
        let v = match t.trim().parse::<f64>() {
            Ok(f) if f.fract() == 0.0 && ["format", "type", "points", "count"].contains(name) && f.is_finite() => json!(f as i64),
            Ok(f) => json!(f),
            Err(_) => json!(t.trim()),
        };
        out.insert(name.to_string(), v);
    }
    out
}

/// The Trace/<source> leaf: the points and everything needed to redraw them.
pub fn trace_doc(source: &str, pre: &Map<String, Value>, data: &[u8]) -> Value {
    let num = |k: &str| pre.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let (xinc, xorg, xref) = (num("x_increment"), num("x_origin"), num("x_reference"));
    let start = xorg + (0.0 - xref) * xinc;
    let stop = start + (data.len().max(1) - 1) as f64 * xinc;
    json!({"source": source, "points": data, "start": start, "stop": stop, "x_increment": xinc,
           "y_increment": pre.get("y_increment"), "y_origin": pre.get("y_origin"), "y_reference": pre.get("y_reference"),
           "preamble": pre})
}

/// The zoom ladder's commands, from the model's library: (range query, range set with
/// `{}` for the value, digitize with `{}` for the sources, run).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZoomCmds {
    pub range_q: String,
    pub range_set: String,
    pub digitize: String,
    pub run: String,
}

/// The zoom ladder's commands a model declares, or None (no ladder).
pub fn zoom_commands(endpoints: &Value) -> Option<ZoomCmds> {
    static RQ: OnceLock<Regex> = OnceLock::new();
    static RS: OnceLock<Regex> = OnceLock::new();
    static DIG: OnceLock<Regex> = OnceLock::new();
    static RUN: OnceLock<Regex> = OnceLock::new();
    let rq = RQ.get_or_init(|| Regex::new(r"(?i)^:?TIM(ebase)?:RANG(e)?\?$").unwrap());
    let rs = RS.get_or_init(|| Regex::new(r"(?i)^(:?TIM(ebase)?:RANG(e)?) <[^>]+>$").unwrap());
    let dig = DIG.get_or_init(|| Regex::new(r"(?i)^(:?DIG(itize)?) <[^>]+>$").unwrap());
    let run = RUN.get_or_init(|| Regex::new(r"(?i)^:?RUN$").unwrap());
    let mut z = ZoomCmds::default();
    for v in ["get", "nab", "set", "do"] {
        for (_n, ep) in verb(endpoints, v) {
            let q = text(ep, "scpi").trim().to_string();
            if z.range_q.is_empty() && rq.is_match(&q) {
                z.range_q = rooted(&q);
            }
            if z.range_set.is_empty() {
                if let Some(c) = rs.captures(&q) {
                    z.range_set = format!("{} {{}}", rooted(&c[1]));
                }
            }
            if z.digitize.is_empty() {
                if let Some(c) = dig.captures(&q) {
                    z.digitize = format!("{} {{}}", rooted(&c[1]));
                }
            }
            if z.run.is_empty() && run.is_match(&q) {
                z.run = rooted(&q);
            }
        }
    }
    (!z.range_q.is_empty() && !z.range_set.is_empty() && !z.digitize.is_empty() && !z.run.is_empty()).then_some(z)
}

#[derive(Debug, Default)]
struct Unit {
    data: String,
    pre: String,
    channels: usize,
    steps: VecDeque<(String, String)>,
    got: BTreeMap<String, String>,
    inflight: Option<(String, String)>,
    sent: f64,
    next: f64,
    pending: Option<(String, Map<String, Value>)>,
    traces: u64,
    failures: u64,
    in_row: u32,
    last: Option<f64>,
    why: Option<String>,
    /// A swept box (sweep.rs) rather than a scope.
    sweep: Option<Sweep>,
    span: Option<(f64, f64)>,
    /// The step given up on at its timeout, with the steps after it: a shared GPIB gateway
    /// with a long queue answers late, and a late answer resumes the capture.
    late: Option<((String, String), VecDeque<(String, String)>, Option<(String, Map<String, Value>)>, BTreeMap<String, String>)>,
    /// The zoom ladder's commands (None: this model takes no ladder).
    zoom: Option<ZoomCmds>,
    zoom_next: f64,
    /// While a ladder runs: the person's own range, given back at the end.
    zoom_from: Option<f64>,
    /// The range the scope took at the level being read (the last zoom answer).
    zoom_range: Option<f64>,
    zooms: u64,
}

struct Cfg {
    every: f64,
    timeout: f64,
    points: usize,
    max_backoff: f64,
    zoom: Vec<String>,
    zoom_every: f64,
    zoom_factor: f64,
}

pub struct Tracer {
    cfg: Cfg,
    overrides: BTreeMap<String, String>,
    units: BTreeMap<String, Unit>,
    none: BTreeSet<String>,
}

impl Tracer {
    pub fn new(s: &Settings) -> Self {
        Tracer {
            cfg: Cfg { every: s.trace_every_s, timeout: s.trace_timeout_s, points: s.trace_points, max_backoff: s.nab_max_backoff_s,
                       zoom: s.trace_zoom.clone(), zoom_every: s.trace_zoom_every_s, zoom_factor: s.trace_zoom_factor },
            overrides: s.trace_devices.clone(),
            units: BTreeMap::new(),
            none: BTreeSet::new(),
        }
    }

    pub fn inflight(&self) -> impl Iterator<Item = &String> {
        self.units.iter().filter(|(_, u)| u.inflight.is_some()).map(|(d, _)| d)
    }

    fn consider(&mut self, device: &str, now: f64, lib: &Library) {
        if self.units.contains_key(device) || self.none.contains(device) {
            return;
        }
        let off = self.overrides.get(device).map(|v| matches!(v.to_lowercase().as_str(), "off" | "none")).unwrap_or(false);
        let cmds = if off || !device.starts_with("visa/") { None } else { trace_commands(&lib.endpoints(device)) };
        let n = lib.channels(device);
        let swept = if off || !device.starts_with("visa/") { None } else { sweep_commands(&lib.endpoints(device)) };
        match (cmds, swept) {
            (Some((data, pre)), _) if n > 0 => {
                let zoom = if self.cfg.zoom.len() > 1 { zoom_commands(&lib.endpoints(device)) } else { None };
                self.units.insert(device.to_string(), Unit { data, pre, channels: n, next: now, zoom, zoom_next: now, ..Default::default() });
            }
            (_, Some(sweep)) => {
                self.units.insert(device.to_string(), Unit { sweep: Some(sweep), next: now, ..Default::default() });
            }
            _ => {
                self.none.insert(device.to_string());
            }
        }
    }

    pub fn tick(&mut self, rec: &mut Recorder, lib: &Library, busy: &Busy, now: f64) {
        let recording: Vec<String> = rec.has_readings.iter().cloned().collect();
        for device in recording {
            self.consider(&device, now, lib);
        }
        let cfg = &self.cfg;
        for (device, u) in self.units.iter_mut() {
            if u.inflight.is_some() && now - u.sent > cfg.timeout {
                failed_on(cfg, Some((device.as_str(), &mut *rec)), u, now, "no reply");
            }
            if u.inflight.is_none() && now >= u.next {
                if busy.contains(device) {
                    u.next = now + 1.0; // the golden rule: after the exchange another asker has in flight
                    continue;
                }
                u.steps = match &u.sweep {
                    Some(sw) => {
                        u.span = None;
                        let mut steps: VecDeque<(String, String)> = sw.span.iter().map(|q| ("span".to_string(), q.clone())).collect();
                        steps.push_back(("sweep".to_string(), sw.data.clone()));
                        steps
                    }
                    None => {
                        let mut show = (1..=u.channels).map(|i| format!(":CHAN{i}:DISP?")).collect::<Vec<_>>().join(";");
                        let mut kind = "shown".to_string();
                        if let Some(z) = u.zoom.as_ref().filter(|_| now >= u.zoom_next) {
                            show = format!("{show};{}", z.range_q); // the person's own range, given back after
                            kind = "shown+range".to_string();
                        }
                        VecDeque::from([(kind, show)])
                    }
                };
                u.got.clear();
                send(cfg, device, u, rec, now);
            }
        }
    }

    /// True when this /Reply payload answers this unit's trace exchange (it is then handled here).
    pub fn claims(&mut self, device: &str, payload: &[u8], now: f64, rec: &mut Recorder) -> bool {
        let cfg = &self.cfg;
        let Some(u) = self.units.get_mut(device) else { return false };
        let Ok(env) = serde_json::from_slice::<Value>(payload) else { return false };
        // A LATE ANSWER resumes the capture it belonged to, when nothing newer is in flight.
        if u.inflight.is_none() && env.is_object() && u.late.as_ref().is_some_and(|l| echoed(&env) == l.0 .1) {
            let (step, steps, pending, got) = u.late.take().unwrap();
            u.inflight = Some(step);
            u.steps = steps;
            u.pending = pending;
            u.got = got;
            u.sent = now;
            answered(cfg, device, u, &env, now, rec);
            return true;
        }
        let Some((_, cmd)) = &u.inflight else { return false };
        if !env.is_object() || echoed(&env) != *cmd {
            return false;
        }
        answered(cfg, device, u, &env, now, rec);
        true
    }

    pub fn status(&self) -> Value {
        Value::Object(
            self.units
                .iter()
                .map(|(d, u)| {
                    let every = if u.in_row == 0 { self.cfg.every } else { backoff(self.cfg.every, u.in_row, self.cfg.max_backoff) };
                    (d.clone(), json!({"every_s": every, "traces": u.traces, "failures": u.failures, "last": u.last, "why": u.why, "channels": u.channels,
                                       "zoom": u.zoom.is_some().then(|| json!({"levels": self.cfg.zoom, "every_s": self.cfg.zoom_every, "ladders": u.zooms}))}))
                })
                .collect(),
        )
    }
}

fn give_back_cmd(z: &ZoomCmds, r0: f64) -> String {
    format!("{};{}", z.range_set.replace("{}", &format!("{r0:E}")), z.run)
}

fn send(cfg: &Cfg, device: &str, u: &mut Unit, rec: &mut Recorder, now: f64) {
    if u.steps.is_empty() || !rec.online {
        u.next = now + cfg.every;
        return;
    }
    let (kind, command) = u.steps.pop_front().unwrap();
    rec.write(device, &command);
    u.inflight = Some((kind, command));
    u.sent = now;
}

/// The person's own range back, and the scope running — the end of every ladder.
fn give_back(u: &mut Unit) -> Option<String> {
    let (z, r) = (u.zoom.as_ref()?, u.zoom_from.take()?);
    u.zoom_range = None;
    Some(format!("{};{}", z.range_set.replace("{}", &format!("{r:E}")), z.run))
}

fn failed(cfg: &Cfg, u: &mut Unit, now: f64, why: &str) {
    failed_on(cfg, None, u, now, why)
}

fn failed_on(cfg: &Cfg, device: Option<(&str, &mut Recorder)>, u: &mut Unit, now: f64, why: &str) {
    // a ladder broken off still gives the scope its own range back (no answer is waited for)
    // never mid-ladder: its range has just been given back, so the shots after would lie
    if why == "no reply" && u.zoom_from.is_none() {
        if let Some(step) = u.inflight.clone() {
            u.late = Some((step, u.steps.clone(), u.pending.clone(), u.got.clone()));
        }
    }
    if let (Some(back), Some((device, rec))) = (give_back(u), device) {
        rec.write(device, &back);
    }
    u.inflight = None;
    u.steps.clear();
    u.pending = None;
    u.failures += 1;
    u.in_row += 1;
    u.why = Some(cut(why, 200));
    u.next = now + backoff(cfg.every, u.in_row, cfg.max_backoff);
}

fn answered(cfg: &Cfg, device: &str, u: &mut Unit, env: &Value, now: f64, rec: &mut Recorder) {
    let Some((kind, _)) = u.inflight.take() else { return };
    if let Some(e) = field(env, "error") {
        return failed_on(cfg, Some((device, rec)), u, now, &e);
    }
    let raw = env.get("raw").and_then(Value::as_str).unwrap_or("").to_string();
    if kind == "span" {
        u.span = span_of(&split_answers(&raw));
        if u.span.is_none() {
            return failed(cfg, u, now, "the frequency span did not answer two numbers");
        }
    } else if kind == "sweep" {
        if let Some(sw) = &u.sweep {
            if let Some(doc) = sweep_doc(sw, &raw, u.span) {
                u.got.insert(format!("Trace/{}", sw.source), doc.to_string());
            }
        }
    } else if kind == "shown" || kind == "shown+range" {
        let answers = split_answers(&raw);
        let shown: Vec<String> = answers.iter().take(u.channels).enumerate()
            .filter(|(_, v)| matches!(v.trim(), "1" | "ON" | "+1"))
            .map(|(i, _)| format!("CHAN{}", i + 1))
            .collect();
        let read = |u: &mut Unit, tag: &str| {
            for src in &shown {
                u.steps.push_back((format!("pre:{src}{tag}"), format!(":WAV:SOUR {src};:WAV:FORM BYTE;:WAV:POIN {};{}", cfg.points, u.pre)));
                u.steps.push_back((format!("data:{src}{tag}"), u.data.clone()));
            }
        };
        read(u, "");
        let from = answers.get(u.channels).and_then(|r| r.trim().parse::<f64>().ok()).filter(|r| r.is_finite() && *r > 0.0);
        if let (true, Some(r0), Some(z), false) = (kind == "shown+range", from, u.zoom.clone(), shown.is_empty()) {
            u.zoom_from = Some(r0);
            u.zoom_next = now + cfg.zoom_every;
            for (i, level) in cfg.zoom.iter().enumerate().skip(1) {
                let r = r0 / cfg.zoom_factor.powi(i as i32);
                let shot = format!("{};{};{}", z.range_set.replace("{}", &format!("{r:E}")), z.digitize.replace("{}", &shown.join(",")), z.range_q);
                u.steps.push_back((format!("zoom:{level}"), shot));
                read(u, &format!("@{level}"));
            }
            u.steps.push_back(("restore".to_string(), format!("{};{}", give_back_cmd(&z, r0), z.range_q)));
        } else if kind == "shown+range" {
            u.zoom_next = now + cfg.zoom_every; // nothing shown, or no range said: next time
        }
    } else if let Some(level) = kind.strip_prefix("zoom:") {
        let took = split_answers(&raw).last().and_then(|r| r.trim().parse::<f64>().ok());
        let floor = matches!((took, u.zoom_range), (Some(t), Some(prev)) if t >= prev * 0.99);
        if took.is_none() || floor {
            // the scope will not go tighter (or said nothing): the ladder ends here
            while u.steps.front().map(|s| s.0 != "restore").unwrap_or(false) {
                u.steps.pop_front();
            }
            if took.is_none() {
                u.why = Some(format!("zoom {level}: the scope did not say its range"));
            }
        } else {
            u.zoom_range = took;
        }
    } else if kind == "restore" {
        u.zoom_from = None;
        u.zoom_range = None;
        u.zooms += 1;
    } else if let Some(src) = kind.strip_prefix("pre:") {
        u.pending = Some((src.to_string(), preamble(&raw)));
    } else if let Some(src) = kind.strip_prefix("data:") {
        let b64 = env.get("block").and_then(|b| b.get("base64")).and_then(Value::as_str).unwrap_or("");
        let clean: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        let data = base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()).unwrap_or_default();
        if let Some((psrc, pre)) = &u.pending {
            if !data.is_empty() && psrc == src {
                match src.split_once('@') {
                    Some((chan, level)) => {
                        let mut doc = trace_doc(chan, pre, &data);
                        doc["zoom"] = json!(level);
                        doc["level"] = json!(cfg.zoom.iter().position(|l| l == level).unwrap_or(0));
                        doc["range"] = json!(u.zoom_range);
                        u.got.insert(format!("Trace/Zoom/{level}/{chan}"), doc.to_string());
                    }
                    None => {
                        let mut doc = trace_doc(src, pre, &data);
                        if u.zoom_from.is_some() {
                            doc["zoom"] = json!(cfg.zoom.first());
                            doc["level"] = json!(0);
                            doc["range"] = json!(u.zoom_from);
                        }
                        u.got.insert(format!("Trace/{src}"), doc.to_string());
                    }
                }
            }
        }
        u.pending = None;
    }
    if !u.steps.is_empty() {
        return send(cfg, device, u, rec, now);
    }
    u.in_row = 0;
    u.why = None;
    let got = std::mem::take(&mut u.got);
    rec.traced(device, &got, now);
    if !got.is_empty() {
        u.traces += 1;
        u.last = Some(now);
    }
    u.next = now + cfg.every;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::fixture;
    use crate::recorder::tests::recorder;
    use crate::rig::LeafValue;

    const DEV: &str = "visa/Oscilloscope/54641D/Dev7";

    fn lib() -> Library {
        fixture(&[("Oscilloscope", "54641D", json!({"channels": 2, "endpoints": {"get": {
            "Get_Data": {"scpi": "WAVeform:DATA?"}, "Get_Pre": {"scpi": ":WAV:PRE?"}
        }}}))])
    }

    fn feed(t: &mut Tracer, rec: &mut Recorder, env: Value, now: f64) -> bool {
        t.claims(DEV, env.to_string().as_bytes(), now, rec)
    }

    fn last_write(rec: &Recorder) -> String {
        String::from_utf8(rec.out.iter().rev().find(|o| o.topic.ends_with("/Write")).unwrap().payload.clone()).unwrap()
    }

    #[test]
    fn a_shown_channel_becomes_one_trace_leaf_with_its_preamble() {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        let lib = lib();
        let mut t = Tracer::new(&Settings::defaults());
        t.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":CHAN1:DISP?;:CHAN2:DISP?");
        assert!(feed(&mut t, &mut rec, json!({"command": ":CHAN1:DISP?;:CHAN2:DISP?", "raw": "1;0"}), 1.1));
        assert_eq!(last_write(&rec), ":WAV:SOUR CHAN1;:WAV:FORM BYTE;:WAV:POIN 1000;:WAV:PRE?");
        let pre = last_write(&rec);
        feed(&mut t, &mut rec, json!({"command": pre, "raw": "0,0,3,1,1e-6,-5e-4,0,0.01,0,128"}), 1.2);
        assert_eq!(last_write(&rec), ":WAVeform:DATA?");
        feed(&mut t, &mut rec, json!({"command": ":WAVeform:DATA?", "block": {"base64": "AQID"}}), 1.3);
        let LeafValue::Text(doc) = &rec.rigs[DEV]["Trace/CHAN1"] else { panic!() };
        let doc: Value = serde_json::from_str(doc).unwrap();
        assert_eq!(doc["points"], json!([1, 2, 3]));
        assert_eq!(doc["preamble"]["points"], json!(3));
        assert!((doc["start"].as_f64().unwrap() + 5e-4).abs() < 1e-12);
        assert_eq!(t.units[DEV].traces, 1);
    }

    #[test]
    fn a_vna_asks_its_span_then_its_data_and_fills_one_trace_leaf() {
        const VNA: &str = "visa/VNA/E5071C/Dev9";
        let lib = fixture(&[("VNA", "E5071C", json!({"endpoints": {
            "get": {"Read_S_Parameter_Data": {"scpi": ":CALCulate:DATA? FDATA"}},
            "nab": {"Read_Frequency_Range": {"scpi": ":SENSe:FREQuency:STARt?;:SENSe:FREQuency:STOP?"}}
        }}))]);
        let mut rec = recorder();
        rec.ingest(0.0, VNA, "Reading/x", b"1", false);
        let mut t = Tracer::new(&Settings::defaults());
        t.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":SENSe:FREQuency:STARt?;:SENSe:FREQuency:STOP?");
        let mut claim = |env: Value, now: f64| t.claims(VNA, env.to_string().as_bytes(), now, &mut rec);
        assert!(claim(json!({"command": ":SENSe:FREQuency:STARt?;:SENSe:FREQuency:STOP?", "raw": "+3.0E+05;+8.5E+09"}), 1.1));
        assert!(claim(json!({"command": ":CALCulate:DATA? FDATA", "raw": "-1.0,0,-3.0,0,-2.0,0"}), 1.2));
        let LeafValue::Text(doc) = &rec.rigs[VNA]["Trace/FDATA"] else { panic!() };
        let doc: Value = serde_json::from_str(doc).unwrap();
        assert_eq!(doc["points"], json!([255, 0, 128]));
        assert_eq!((doc["start"].as_f64().unwrap(), doc["stop"].as_f64().unwrap()), (3.0e5, 8.5e9));
        assert_eq!(t.units[VNA].traces, 1);
        // the golden rule holds for a swept box too: busy waits, one exchange at a time
        t.tick(&mut rec, &lib, &[VNA.to_string()].into(), 100.0);
        assert!(t.inflight().next().is_none());
    }

    fn zoom_lib() -> Library {
        fixture(&[("Oscilloscope", "54641D", json!({"channels": 2, "endpoints": {
            "get": {"Get_Data": {"scpi": "WAVeform:DATA?"}, "Get_Pre": {"scpi": ":WAV:PRE?"}, "Get_Timebase_Range": {"scpi": ":TIMebase:RANGe?"}},
            "set": {"Set_Timebase_Range": {"scpi": ":TIMebase:RANGe <value>"}},
            "do": {"Digitize_Channel": {"scpi": "DIGitize <chan>"}, "Run": {"scpi": ":RUN"}}
        }}))])
    }

    fn settings_zoom(levels: &[&str]) -> Settings {
        let mut s = Settings::defaults();
        s.trace_zoom = levels.iter().map(|l| l.to_string()).collect();
        s
    }

    fn answer_data(t: &mut Tracer, rec: &mut Recorder, now: f64) {
        let pre = last_write(rec);
        feed(t, rec, json!({"command": pre, "raw": "0,0,3,1,1e-6,-5e-4,0,0.01,0,128"}), now);
        feed(t, rec, json!({"command": ":WAVeform:DATA?", "block": {"base64": "AQID"}}), now + 0.01);
    }

    #[test]
    fn the_ladder_commands_come_from_the_library() {
        let z = zoom_commands(&zoom_lib().endpoints(DEV)).unwrap();
        assert_eq!(z.range_set, ":TIMebase:RANGe {}");
        assert_eq!(z.digitize, ":DIGitize {}");
        assert_eq!(z.run, ":RUN");
        assert!(zoom_commands(&lib().endpoints(DEV)).is_none(), "no timebase in the library: no ladder");
    }

    #[test]
    fn a_scope_capture_zooms_forest_to_pore_and_gives_its_range_back() {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        let lib = zoom_lib();
        let mut t = Tracer::new(&settings_zoom(&["forest", "brush", "tree"]));
        t.tick(&mut rec, &lib, &Busy::new(), 1.0);
        assert_eq!(last_write(&rec), ":CHAN1:DISP?;:CHAN2:DISP?;:TIMebase:RANGe?");
        feed(&mut t, &mut rec, json!({"command": ":CHAN1:DISP?;:CHAN2:DISP?;:TIMebase:RANGe?", "raw": "1;0;+1.0E-03"}), 1.1);
        answer_data(&mut t, &mut rec, 1.2); // forest: the person's own view
        assert_eq!(last_write(&rec), ":TIMebase:RANGe 1E-4;:DIGitize CHAN1;:TIMebase:RANGe?");
        { let q = last_write(&rec); feed(&mut t, &mut rec, json!({"command": q, "raw": "+1.0E-04"}), 1.3); }
        answer_data(&mut t, &mut rec, 1.4); // brush
        assert_eq!(last_write(&rec), ":TIMebase:RANGe 1E-5;:DIGitize CHAN1;:TIMebase:RANGe?");
        { let q = last_write(&rec); feed(&mut t, &mut rec, json!({"command": q, "raw": "+1.0E-05"}), 1.5); }
        answer_data(&mut t, &mut rec, 1.6); // tree
        assert_eq!(last_write(&rec), ":TIMebase:RANGe 1E-3;:RUN;:TIMebase:RANGe?", "its own range back, running");
        { let q = last_write(&rec); feed(&mut t, &mut rec, json!({"command": q, "raw": "+1.0E-03"}), 1.7); }
        let doc = |l: &str| { let LeafValue::Text(d) = &rec.rigs[DEV][l] else { panic!("{l}") }; serde_json::from_str::<Value>(d).unwrap() };
        assert_eq!(doc("Trace/CHAN1")["zoom"], "forest");
        assert_eq!(doc("Trace/Zoom/brush/CHAN1")["range"], json!(1e-4));
        assert_eq!(doc("Trace/Zoom/tree/CHAN1")["level"], 2);
        assert_eq!(t.units[DEV].zooms, 1);
        // the next capture inside trace_zoom_every_s takes no ladder, and keeps the last one's shots
        t.tick(&mut rec, &lib, &Busy::new(), 20.0);
        assert_eq!(last_write(&rec), ":CHAN1:DISP?;:CHAN2:DISP?");
        feed(&mut t, &mut rec, json!({"command": ":CHAN1:DISP?;:CHAN2:DISP?", "raw": "1;0"}), 20.1);
        answer_data(&mut t, &mut rec, 20.2);
        assert!(rec.rigs[DEV].contains_key("Trace/Zoom/tree/CHAN1"));
    }

    #[test]
    fn a_broken_ladder_still_gives_the_scope_its_range_back() {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        let lib = zoom_lib();
        let mut t = Tracer::new(&settings_zoom(&["forest", "brush"]));
        t.tick(&mut rec, &lib, &Busy::new(), 1.0);
        feed(&mut t, &mut rec, json!({"command": ":CHAN1:DISP?;:CHAN2:DISP?;:TIMebase:RANGe?", "raw": "1;1;+2.0E-03"}), 1.1);
        answer_data(&mut t, &mut rec, 1.2);
        answer_data(&mut t, &mut rec, 1.3);
        assert_eq!(last_write(&rec), ":TIMebase:RANGe 2E-4;:DIGitize CHAN1,CHAN2;:TIMebase:RANGe?");
        t.tick(&mut rec, &lib, &Busy::new(), 100.0); // the digitize never came back
        assert_eq!(last_write(&rec), ":TIMebase:RANGe 2E-3;:RUN");
    }

    #[test]
    fn a_late_answer_resumes_the_capture() {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        let lib = lib();
        let mut t = Tracer::new(&Settings::defaults());
        t.tick(&mut rec, &lib, &Busy::new(), 1.0);
        t.tick(&mut rec, &lib, &Busy::new(), 40.0); // given up on
        assert!(t.inflight().next().is_none());
        assert!(feed(&mut t, &mut rec, json!({"command": ":CHAN1:DISP?;:CHAN2:DISP?", "raw": "1;0"}), 70.0), "a minute late");
        assert_eq!(last_write(&rec), ":WAV:SOUR CHAN1;:WAV:FORM BYTE;:WAV:POIN 1000;:WAV:PRE?");
        answer_data(&mut t, &mut rec, 70.1);
        assert!(rec.rigs[DEV].contains_key("Trace/CHAN1"));
    }

    #[test]
    fn a_scope_another_asker_holds_waits() {
        let mut rec = recorder();
        rec.ingest(0.0, DEV, "Reading/x", b"1", false);
        let mut t = Tracer::new(&Settings::defaults());
        t.tick(&mut rec, &lib(), &[DEV.to_string()].into(), 1.0);
        assert!(t.inflight().next().is_none());
    }
}
