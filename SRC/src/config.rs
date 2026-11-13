// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Every tunable, from `config.ini` `[captures]` — `APKOS_CAPTURES_<KEY>` wins.
//!
//! The keys and the environment prefix are the ones WEB.OsApi's recorder read
//! before ROAD-3532 moved it here, so a compose file or a shell that tuned the
//! old recorder tunes this one. Nothing about any device is here: which
//! commands a unit is asked comes from its model's library file.

use std::collections::BTreeMap;
use std::path::Path;

use regex::Regex;

/// `[section] key = value`, configparser's way: `#`/`;` comment lines, an
/// indented line continues the value above. Values are taken verbatim (no
/// escapes, no inline comments) — `nab_skip` is a regex full of `\` and `|`.
pub fn parse_ini(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut section = String::new();
    let mut last: Option<String> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if raw.starts_with([' ', '\t']) {
            if let Some(key) = &last {
                if let Some(v) = out.get_mut(&section).and_then(|s| s.get_mut(key)) {
                    v.push('\n');
                    v.push_str(trimmed);
                }
            }
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_string();
            last = None;
            continue;
        }
        let at = match (trimmed.find('='), trimmed.find(':')) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => continue,
        };
        let key = trimmed[..at].trim().to_lowercase();
        let value = trimmed[at + 1..].trim().to_string();
        out.entry(section.clone()).or_default().insert(key.clone(), value);
        last = Some(key);
    }
    out
}

/// One source of settings: the file's `[captures]`, then the environment.
#[derive(Clone, Debug, Default)]
pub struct Source {
    file: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
}

impl Source {
    pub fn load(path: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let file = parse_ini(&text).remove("captures").unwrap_or_default();
        let env = std::env::vars()
            .filter_map(|(k, v)| k.strip_prefix("APKOS_CAPTURES_").map(|key| (key.to_lowercase(), v)))
            .collect();
        Source { file, env }
    }

    /// For tests: only these pairs.
    pub fn of(pairs: &[(&str, &str)]) -> Self {
        Source { file: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), env: BTreeMap::new() }
    }

    pub fn get(&self, key: &str, fallback: &str) -> String {
        self.env.get(key).or_else(|| self.file.get(key)).cloned().unwrap_or_else(|| fallback.to_string())
    }
    fn f(&self, key: &str, fallback: f64) -> f64 {
        self.get(key, "").trim().parse().unwrap_or(fallback)
    }
    fn n(&self, key: &str, fallback: usize) -> usize {
        self.get(key, "").trim().parse().unwrap_or(fallback)
    }
    fn b(&self, key: &str, fallback: bool) -> bool {
        match self.get(key, "").trim().to_lowercase().as_str() {
            "0" | "false" | "no" | "off" => false,
            "1" | "true" | "yes" | "on" => true,
            _ => fallback,
        }
    }
    fn pairs(&self, key: &str) -> BTreeMap<String, String> {
        self.get(key, "")
            .split(';')
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect()
    }
    fn list(&self, key: &str, fallback: &str, sep: char) -> Vec<String> {
        self.get(key, fallback).split(sep).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    }
    fn regex(&self, key: &str, fallback: &str) -> Regex {
        let raw = self.get(key, fallback);
        Regex::new(&format!("(?i){raw}")).unwrap_or_else(|_| Regex::new(&format!("(?i){fallback}")).expect("fallback regex"))
    }
}

const ROUND_ROBIN_SKIP: &str = r":MEAS:(CONT|DIOD)";
const NAB_SKIP: &str = r"MEAS|READ\?|FETC|INIT|\*TST|\*OPC|\*ESR|\*WAI|\*RST|\*LRN|EVEN|ERR|DATA|HCOP|SDUM|IMAG|CURV|TRAC|WAV|CAL";
const NAB_INDEFINITE: &str = r"^\*IDN\?$|:DISP(LAY)?:TEXT|:SYST(EM)?:ERR";

/// Everything the recorder and its askers are tuned by.
#[derive(Clone, Debug)]
pub struct Settings {
    pub database: String,
    pub keep_days: f64,
    pub keep_reads_days: f64,
    pub rig_every_s: f64,
    pub rig_other_every_s: f64,
    pub max_value_bytes: usize,
    pub max_rig_publish_bytes: usize,
    pub record_other: bool,
    pub state_leaves: Vec<String>,
    // the screen shooter
    pub screens: bool,
    pub screen_ladder: Vec<f64>,
    pub screen_timeout_s: f64,
    pub screen_max_backoff_s: f64,
    pub screen_devices: BTreeMap<String, String>,
    pub screen_models: BTreeMap<String, String>,
    // NAB ALL
    pub nab_all: bool,
    pub nab_every_s: f64,
    pub nab_timeout_s: f64,
    pub nab_settle_after: u32,
    pub nab_settled_every_s: f64,
    pub nab_unverified: bool,
    pub nab_max_backoff_s: f64,
    pub nab_max_chars: usize,
    pub nab_skip: Regex,
    pub nab_indefinite: Regex,
    pub nab_devices: BTreeMap<String, String>,
    // READ ALWAYS
    pub read_all: bool,
    pub read_active_every_s: f64,
    pub read_idle_every_s: f64,
    pub read_timeout_s: f64,
    /// TRUST (unreachable is dead; nothing unverified this long is trusted): a unit's data is
    /// recorded only while a real answer proved it alive within this many seconds.
    pub trust_s: f64,
    // ROUND ROBIN
    pub round_robin: bool,
    pub round_robin_families: Vec<String>,
    pub round_robin_every_s: f64,
    pub round_robin_timeout_s: f64,
    pub round_robin_max_backoff_s: f64,
    pub round_robin_skip: Regex,
    // traces
    pub traces: bool,
    pub trace_every_s: f64,
    pub trace_points: usize,
    pub trace_timeout_s: f64,
    pub trace_devices: BTreeMap<String, String>,
    /// THE ZOOM LADDER's level names, widest first (owner, 2026-11-12: "forest brush tree
    /// branch leaf pore"). The first is the person's own timebase; each next is
    /// `trace_zoom_factor` × tighter. Empty = no ladder.
    pub trace_zoom: Vec<String>,
    pub trace_zoom_every_s: f64,
    pub trace_zoom_factor: f64,
    // the relay (ROAD-3553): other programs' writes behind the same gate
    pub relay_ttl_s: f64,
    pub relay_timeout_s: f64,
    // REPEATING READINGS (src/repeats.rs, owner 2026-11-12)
    pub repeat_count: u32,
    pub mute_proof_every_s: f64,
    pub mute_ask_every_s: f64,
    pub repeat_problem_ttl_s: u64,
    // the agent's own
    pub status_every_s: f64,
    pub setups_file: String,
}

impl Settings {
    pub fn from(src: &Source) -> Self {
        Settings {
            database: src.get("database", "/data/captures/captures.sqlite"),
            keep_days: src.f("keep_days", 7.0),
            keep_reads_days: src.f("keep_reads_days", 2.0),
            rig_every_s: src.f("rig_every_s", 10.0),
            rig_other_every_s: src.f("rig_other_every_s", 300.0),
            max_value_bytes: src.n("max_value_bytes", 1_048_576),
            max_rig_publish_bytes: src.n("max_rig_publish_bytes", 262_144),
            record_other: src.b("record_other", false),
            state_leaves: src.list("state_leaves", "status,state,presence", ',').into_iter().map(|s| s.to_lowercase()).collect(),
            screens: src.b("screens", false),
            screen_ladder: {
                let l: Vec<f64> = src.list("screen_ladder", "60,30,20,10,5,3,2,1", ',').iter().filter_map(|x| x.parse().ok()).collect();
                if l.is_empty() { vec![60.0] } else { l }
            },
            screen_timeout_s: src.f("screen_timeout_s", 20.0),
            screen_max_backoff_s: src.f("screen_max_backoff_s", 900.0),
            screen_devices: src.pairs("screen_devices"),
            screen_models: src.pairs("screen_models"),
            nab_all: src.b("nab_all", true),
            nab_every_s: src.f("nab_every_s", 10.0),
            nab_timeout_s: src.f("nab_timeout_s", 30.0),
            nab_settle_after: src.n("nab_settle_after", 2) as u32,
            nab_settled_every_s: src.f("nab_settled_every_s", 0.0),
            nab_unverified: src.b("nab_unverified", true),
            nab_max_backoff_s: src.f("nab_max_backoff_s", 300.0),
            nab_max_chars: src.n("nab_max_chars", 200),
            nab_skip: src.regex("nab_skip", NAB_SKIP),
            nab_indefinite: src.regex("nab_indefinite", NAB_INDEFINITE),
            nab_devices: src.pairs("nab_devices"),
            read_all: src.b("read_all", true),
            read_active_every_s: src.f("read_active_every_s", 5.0),
            read_idle_every_s: src.f("read_idle_every_s", 30.0),
            read_timeout_s: src.f("read_timeout_s", 30.0),
            trust_s: src.f("trust_s", 300.0),
            round_robin: src.b("round_robin", true),
            round_robin_families: src.list("round_robin_families", "DMM, LCR, Power, Oscilloscope", ','),
            round_robin_every_s: src.f("round_robin_every_s", 1.0),
            round_robin_timeout_s: src.f("round_robin_timeout_s", 30.0),
            round_robin_max_backoff_s: src.f("round_robin_max_backoff_s", 300.0),
            round_robin_skip: src.regex("round_robin_skip", ROUND_ROBIN_SKIP),
            traces: src.b("traces", true),
            trace_every_s: src.f("trace_every_s", 10.0),
            trace_points: src.n("trace_points", 1000),
            trace_timeout_s: src.f("trace_timeout_s", 30.0),
            trace_devices: src.pairs("trace_devices"),
            trace_zoom: src.list("trace_zoom", "forest, brush, tree, branch, leaf, pore", ','),
            trace_zoom_every_s: src.f("trace_zoom_every_s", 60.0),
            trace_zoom_factor: src.f("trace_zoom_factor", 10.0).max(1.01),
            relay_ttl_s: src.f("relay_ttl_s", 5.0),
            relay_timeout_s: src.f("relay_timeout_s", 10.0),
            repeat_count: (src.n("repeat_count", 10) as u32).max(2),
            mute_proof_every_s: src.f("mute_proof_every_s", 3600.0),
            mute_ask_every_s: src.f("mute_ask_every_s", 600.0),
            repeat_problem_ttl_s: src.n("repeat_problem_ttl_s", 900) as u64,
            status_every_s: src.f("status_every_s", 10.0),
            setups_file: src.get("setups_file", "setups.sqlite"),
        }
    }

    /// The defaults alone (tests).
    pub fn defaults() -> Self {
        Settings::from(&Source::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_verbatim_and_comments_are_whole_lines() {
        let ini = parse_ini("[captures]\n# a comment\nnab_skip = MEAS|READ\\?\nscreen_devices = a=x;b=off\n[other]\nk=v\n");
        assert_eq!(ini["captures"]["nab_skip"], "MEAS|READ\\?");
        assert_eq!(ini["captures"]["screen_devices"], "a=x;b=off");
        assert_eq!(ini["other"]["k"], "v");
    }

    #[test]
    fn the_shipped_config_ini_parses_and_names_every_key() {
        let text = include_str!("../config.ini");
        let ini = parse_ini(text);
        let s = Settings::from(&Source { file: ini["captures"].clone(), env: BTreeMap::new() });
        assert_eq!(s.screen_models.get("54641D").map(String::as_str), Some(":DISPlay:DATA? TIFF, SCReen"));
        assert!(s.nab_skip.is_match(":MEAS:VOLT?"));
        assert!(!s.nab_skip.is_match(":VOLT:RANG?"));
        assert!(s.nab_indefinite.is_match("*IDN?"));
        assert_eq!(s.round_robin_families, vec!["DMM", "LCR", "Power", "Oscilloscope"]);
        assert_eq!((s.repeat_count, s.mute_proof_every_s, s.mute_ask_every_s), (10, 3600.0, 600.0));
    }
}
