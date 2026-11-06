// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The askers — everything the recorder asks a unit on its own.
//!
//! THE GOLDEN RULE OF GPIB (owner, 2026-11-04): one exchange in flight per
//! unit across EVERY asker. A 34401A on RS-232 holds one command; a second
//! behind it overflowed its buffer (+521, a beep each), and on the shared GPIB
//! gateway three askers per unit queued replies past every timeout. So each
//! asker's tick is handed `busy` — the units another asker has in flight —
//! and sends nothing to one of them (bench.rs computes it). The trace asker is
//! held to it too: in WEB.OsApi's Python it was the one asker the gate missed.

use std::collections::BTreeSet;

use regex::Regex;
use std::sync::OnceLock;

pub mod nabber;
pub mod reader;
pub mod relay;
pub mod round_robin;
pub mod shooter;
pub mod tracer;

/// Units another asker has an exchange in flight with.
pub type Busy = BTreeSet<String>;

/// A query as nab_known keeps it: no spaces, upper-case, from the root (`:MEAS:VOLT?`, `*IDN?`).
pub fn norm(query: &str) -> String {
    let q: String = query.split_whitespace().collect::<String>().to_uppercase();
    if q.starts_with('*') || q.starts_with(':') { q } else { format!(":{q}") }
}

/// From the root, so a stack does not wander down a path.
pub fn rooted(q: &str) -> String {
    if q.starts_with('*') || q.starts_with(':') { q.to_string() } else { format!(":{q}") }
}

/// A LOSER is a query the unit does not know: an SCPI COMMAND error (-100…-199,
/// e.g. -113 "Undefined header"), or NAB ALL's "no answer, three times while it
/// answers others". +550 (local), -2xx, -4xx are the unit's STATE, not the query's.
pub fn is_loser(why: &str) -> bool {
    if why.contains("no answer, three times") {
        return true;
    }
    static CODE: OnceLock<Regex> = OnceLock::new();
    let code = CODE.get_or_init(|| Regex::new(r"-1\d\d\b").unwrap());
    code.find_iter(why).any(|m| {
        let before = why[..m.start()].chars().last();
        !matches!(before, Some(c) if c.is_ascii_digit() || c == '+')
    })
}

/// The unit says it is in LOCAL — a 34401A on RS-232 measures nothing until told SYST:REM.
pub fn in_local(said: &str) -> bool {
    static LOCAL: OnceLock<Regex> = OnceLock::new();
    LOCAL.get_or_init(|| Regex::new(r"(?i)\+550\b|not allowed in local").unwrap()).is_match(said)
}

/// At most once a minute per unit: someone pressing Local wins for a while.
pub const REMOTE_EVERY_S: f64 = 60.0;

/// The model's own go-remote command (`SYST:REM` on a 34401A), from its library file's `do`.
pub fn remote_command(endpoints: &serde_json::Value) -> Option<String> {
    for (_name, ep) in crate::library::verb(endpoints, "do") {
        let q = norm(&crate::library::fast(ep));
        if (q == ":SYST:REM" || q == ":SYSTEM:REMOTE") && !crate::library::truthy(ep.get("args")) {
            return Some(q);
        }
    }
    None
}

/// `min(cap, every * 2**n)` — the doubling backoff every asker uses.
pub fn backoff(every: f64, n: u32, cap: f64) -> f64 {
    cap.min(every * 2f64.powi(n.min(60) as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loser_is_a_command_error_only() {
        assert!(is_loser("refused: -113,\"Undefined header\""));
        assert!(is_loser("refused: no answer, three times, while it answers others"));
        assert!(!is_loser("+550,\"Command not allowed in local\""));
        assert!(!is_loser("-222,\"Data out of range\""));
        assert!(!is_loser("-410,\"Query INTERRUPTED\""));
        assert!(!is_loser("+-113"));
        assert!(!is_loser("2-113"));
    }

    #[test]
    fn a_query_is_kept_upper_case_from_the_root() {
        assert_eq!(norm("meas:volt?"), ":MEAS:VOLT?");
        assert_eq!(norm(" *idn? "), "*IDN?");
        assert!(in_local("+550,\"Command not allowed in local\""));
    }
}
