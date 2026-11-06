// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! A swept instrument's trace — a spectrum analyser's TRACe, a VNA's formatted
//! data — kept as the data to redraw it, beside the scopes' (tracer.rs).
//!
//! ROAD-3543. The Spectrum, VNA and TestSet families say `monitoring` in their
//! thing.json; SPOG and the touch pad draw any `Trace/<source>` leaf in a rig.
//! A scope's comes from `WAV:DATA?` + `WAV:PRE?`; a swept box's from what its
//! own library file declares, no model named here:
//!
//!   DATA  one query, no arguments, holding exactly one trace-data part —
//!         `:TRACe<n>:DATA?` or `:CALCulate<n>:DATA? FDATA` — and optionally the
//!         sweep's own `FREQuency:STARt?` / `STOP?` in the same exchange
//!         (the spectrum libraries' `trace_data_1`);
//!   SPAN  else a query that is exactly `FREQuency:STARt?;FREQuency:STOP?`
//!         (`SENSe:` optional), asked first (the VNA libraries' frequency range).
//!
//! The lowest-numbered trace is the one kept: one data exchange per sweep, so a
//! spectrum analyser on a shared GPIB gateway costs one ask, not four. The ASCII
//! values are scaled onto the 0..255 a lane draws, with `y_increment` and
//! `y_origin` such that value = p * y_increment + y_origin, and `start` / `stop`
//! in Hz. `FDATA` answers two numbers per point (primary, secondary); the
//! primary is the trace.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

use super::rooted;
use crate::library::{text, truthy, verb};
use crate::recorder::split_answers;

/// What a swept unit is asked.
#[derive(Debug, Clone, PartialEq)]
pub struct Sweep {
    /// The leaf's source name: `TRACE1`, `FDATA`.
    pub source: String,
    /// The data query (with its own start/stop when `spanned`).
    pub data: String,
    pub spanned: bool,
    /// The separate start/stop query, when `data` carries none.
    pub span: Option<String>,
    /// `FDATA`: two values per point, the first is the trace.
    pub pairs: bool,
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}

fn is_start(p: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?i)^:?(SENS(e)?\d*:)?FREQ(uency)?:STAR(t)?\?$").is_match(p.trim())
}

fn is_stop(p: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?i)^:?(SENS(e)?\d*:)?FREQ(uency)?:STOP\?$").is_match(p.trim())
}

/// `(source, sort number, pairs)` when `part` is one trace-data query.
fn data_part(part: &str) -> Option<(String, u32, bool)> {
    static TRAC: OnceLock<Regex> = OnceLock::new();
    static CALC: OnceLock<Regex> = OnceLock::new();
    let part = part.trim();
    if let Some(c) = re(&TRAC, r"(?i)^:?TRAC(e)?(\d*):DATA\?$").captures(part) {
        let n: u32 = c.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty()).unwrap_or("1").parse().ok()?;
        return Some((format!("TRACE{n}"), n, false));
    }
    if let Some(c) = re(&CALC, r"(?i)^:?CALC(ulate)?(\d*):DATA\?\s+FDATA$").captures(part) {
        let n: u32 = c.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty()).unwrap_or("1").parse().ok()?;
        return Some(("FDATA".to_string(), n, true));
    }
    None
}

/// The sweep a model's library file declares, or None (nothing is guessed).
pub fn sweep_commands(endpoints: &Value) -> Option<Sweep> {
    let mut best: Option<(u32, Sweep)> = None;
    let mut span: Option<String> = None;
    for v in ["get", "nab"] {
        for (_n, ep) in verb(endpoints, v) {
            if truthy(ep.get("args")) {
                continue;
            }
            let q = text(ep, "scpi").trim().to_string();
            if q.contains('<') {
                continue; // a template (`:TRACe<trace_number>:DATA?`) is not a query
            }
            let parts: Vec<&str> = q.split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
            if parts.len() == 2 && is_start(parts[0]) && is_stop(parts[1]) {
                span.get_or_insert_with(|| rooted(&q));
                continue;
            }
            let datas: Vec<_> = parts.iter().filter_map(|p| data_part(p)).collect();
            let rest: Vec<&&str> = parts.iter().filter(|p| data_part(p).is_none()).collect();
            if datas.len() != 1 {
                continue;
            }
            let spanned = rest.len() == 2 && is_start(rest[0]) && is_stop(rest[1]);
            if !rest.is_empty() && !spanned {
                continue;
            }
            let (source, n, pairs) = datas[0].clone();
            let better = match &best {
                None => true,
                Some((bn, b)) => n < *bn || (n == *bn && spanned && !b.spanned),
            };
            if better {
                best = Some((n, Sweep { source, data: rooted(&q), spanned, span: None, pairs }));
            }
        }
    }
    let (_, mut s) = best?;
    if !s.spanned {
        s.span = Some(span?);
    }
    Some(s)
}

/// Numbers out of one ASCII answer (`-7.1E+01,-6.9E+01,…`); empty when any is not.
fn numbers(answer: &str) -> Vec<f64> {
    let v: Vec<Option<f64>> = answer.split(',').map(|t| t.trim().parse::<f64>().ok().filter(|f| f.is_finite())).collect();
    if v.iter().any(Option::is_none) { Vec::new() } else { v.into_iter().flatten().collect() }
}

/// (start, stop) from a span answer `+1.0E+06;+3.0E+09` (or its tail).
pub fn span_of(answers: &[String]) -> Option<(f64, f64)> {
    let n: Vec<f64> = answers.iter().filter_map(|a| a.trim().parse::<f64>().ok()).collect();
    (n.len() == 2).then(|| (n[0], n[1]))
}

/// The Trace/<source> leaf from a data answer, or None when it holds no trace.
/// `span`: the separate start/stop answer, when the data query carried none.
pub fn sweep_doc(s: &Sweep, raw: &str, span: Option<(f64, f64)>) -> Option<Value> {
    let answers = split_answers(raw);
    let first = answers.first()?;
    let mut values = numbers(first);
    if s.pairs {
        values = values.into_iter().step_by(2).collect();
    }
    if values.len() < 2 {
        return None;
    }
    let (start, stop) = if s.spanned { span_of(&answers[1..])? } else { span? };
    let lo = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let hi = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let inc = if hi > lo { (hi - lo) / 255.0 } else { 1.0 };
    let points: Vec<u8> = values.iter().map(|v| if hi > lo { ((v - lo) / inc).round().clamp(0.0, 255.0) as u8 } else { 128 }).collect();
    Some(json!({
        "source": s.source, "points": points, "start": start, "stop": stop, "x_unit": "Hz",
        "x_increment": (stop - start) / (values.len() - 1) as f64,
        "y_increment": inc, "y_origin": if hi > lo { lo } else { lo - 128.0 }, "y_reference": 0,
        "min": lo, "max": hi,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spectrum_library_gives_its_first_trace_with_its_own_span() {
        // The N9340B's own nab entries (INSTRUMENT.Spectrum/N9340B), abridged.
        let eps = json!({"nab": {
            "trace_data_all": {"scpi": ":TRACe1:DATA?;:TRACe2:DATA?;:FREQuency:STARt?;:FREQuency:STOP?"},
            "trace_data_2": {"scpi": ":TRACe2:DATA?;:FREQuency:STARt?;:FREQuency:STOP?"},
            "trace_data_1": {"scpi": ":TRACe1:DATA?;:FREQuency:STARt?;:FREQuency:STOP?"},
            "trace_data": {"scpi": ":TRACe<trace_number>:DATA?;:FREQuency:STARt?;:FREQuency:STOP?"},
            "Frequency_settings": {"scpi": ":FREQuency:STARt?;:FREQuency:STOP?;:FREQuency:CENTer?;:FREQuency:SPAN?"}}});
        let s = sweep_commands(&eps).unwrap();
        assert_eq!(s, Sweep { source: "TRACE1".into(), data: ":TRACe1:DATA?;:FREQuency:STARt?;:FREQuency:STOP?".into(),
                              spanned: true, span: None, pairs: false });
        let doc = sweep_doc(&s, "-80.0,-40.0,-60.0;+1.0E+06;+3.0E+09", None).unwrap();
        assert_eq!(doc["points"], json!([0, 255, 128]));
        assert_eq!(doc["start"], json!(1.0e6));
        assert_eq!(doc["stop"], json!(3.0e9));
        let v = |p: f64| p * doc["y_increment"].as_f64().unwrap() + doc["y_origin"].as_f64().unwrap();
        assert!((v(255.0) + 40.0).abs() < 1e-9 && (v(0.0) + 80.0).abs() < 1e-9);
    }

    #[test]
    fn a_vna_library_asks_its_frequency_range_and_keeps_the_primary_of_each_pair() {
        // The E5071C's (INSTRUMENT.VNA/E5071C).
        let eps = json!({"get": {"Read_S_Parameter_Data": {"scpi": ":CALCulate:DATA? FDATA"}},
                         "nab": {"Read_Frequency_Range": {"scpi": ":SENSe:FREQuency:STARt?;:SENSe:FREQuency:STOP?"}}});
        let s = sweep_commands(&eps).unwrap();
        assert_eq!((s.source.as_str(), s.spanned, s.pairs), ("FDATA", false, true));
        assert_eq!(s.span.as_deref(), Some(":SENSe:FREQuency:STARt?;:SENSe:FREQuency:STOP?"));
        let span = span_of(&split_answers("+3.0E+05;+8.5E+09"));
        let doc = sweep_doc(&s, "-1.0,0,-3.0,0,-2.0,0", span).unwrap();
        assert_eq!(doc["points"].as_array().unwrap().len(), 3, "one point per pair");
        assert_eq!(doc["stop"], json!(8.5e9));
    }

    #[test]
    fn nothing_is_guessed() {
        assert!(sweep_commands(&json!({"get": {"Idn": {"scpi": "*IDN?"}}})).is_none());
        // a data query with no span anywhere is not a trace: no x-axis
        assert!(sweep_commands(&json!({"get": {"D": {"scpi": ":CALCulate:DATA? FDATA"}}})).is_none());
        // a data query that needs arguments is not asked
        assert!(sweep_commands(&json!({"get": {"D": {"scpi": ":TRACe1:DATA?;:FREQ:STAR?;:FREQ:STOP?", "args": [{"name": "x"}]}}})).is_none());
        let s = Sweep { source: "TRACE1".into(), data: String::new(), spanned: true, span: None, pairs: false };
        assert!(sweep_doc(&s, "-113,\"Undefined header\"", None).is_none(), "an error is not a trace");
    }
}
