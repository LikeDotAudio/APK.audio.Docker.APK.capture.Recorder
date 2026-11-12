// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The one SQLite file — the same tables, the same columns, the same file the
//! Python recorder kept (so a bench keeps its history across ROAD-3532), plus
//! `agent`, the row WEB.OsApi reads this agent's status from, and `sessions`,
//! every RECORD / STOP edge with its time (ROAD-3744: the Gantivity chart's session lane).
//!
//! ONE WRITER: this agent. WEB.OsApi opens the file read-only
//! (SRC/capture_store.py) for /api/os/captures*.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reads (ts REAL NOT NULL, device TEXT NOT NULL, leaf TEXT NOT NULL, value TEXT);
CREATE INDEX IF NOT EXISTS reads_device_ts ON reads (device, ts);
CREATE TABLE IF NOT EXISTS rigs (ts REAL NOT NULL, device TEXT NOT NULL, readings INTEGER NOT NULL, state TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS rigs_device_ts ON rigs (device, ts);
CREATE TABLE IF NOT EXISTS attention (ts REAL NOT NULL, device TEXT NOT NULL, leaf TEXT NOT NULL, word TEXT NOT NULL, was TEXT);
CREATE INDEX IF NOT EXISTS attention_ts ON attention (ts);
CREATE TABLE IF NOT EXISTS screens (ts REAL NOT NULL, device TEXT NOT NULL, sha TEXT NOT NULL, format TEXT, bytes INTEGER);
CREATE INDEX IF NOT EXISTS screens_device_ts ON screens (device, ts);
CREATE TABLE IF NOT EXISTS blobs (sha TEXT PRIMARY KEY, format TEXT, data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS nab_known (device TEXT NOT NULL, command TEXT NOT NULL, ok INTEGER NOT NULL, why TEXT, ts REAL NOT NULL,
                                      PRIMARY KEY (device, command));
CREATE TABLE IF NOT EXISTS agent (name TEXT PRIMARY KEY, ts REAL NOT NULL, doc TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS selftests (hour TEXT NOT NULL, device TEXT NOT NULL, ts REAL NOT NULL, verdict TEXT,
                                      calibrated TEXT, since_days REAL, cal_count INTEGER, doc TEXT NOT NULL,
                                      PRIMARY KEY (device, hour));
CREATE TABLE IF NOT EXISTS sessions (ts REAL NOT NULL, recording INTEGER NOT NULL, why TEXT);
CREATE INDEX IF NOT EXISTS sessions_ts ON sessions (ts);
CREATE TABLE IF NOT EXISTS muted (device TEXT NOT NULL, leaf TEXT NOT NULL, since REAL NOT NULL, why TEXT, by TEXT,
                                  PRIMARY KEY (device, leaf));
";

/// The database, or nothing (a recorder with no file still broadcasts).
pub struct Store {
    pub db: Connection,
    pub path: String,
    in_tx: bool,
}

impl Store {
    /// Open (creating) the file at `path`, else the fallback in the user's cache.
    pub fn open(path: &str, fallback: &str) -> Result<Store, String> {
        let try_open = |p: &str| -> Result<Connection, String> {
            if p != ":memory:" {
                if let Some(dir) = Path::new(p).parent() {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                }
            }
            let db = Connection::open(p).map_err(|e| e.to_string())?;
            db.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
            Ok(db)
        };
        let (db, path) = match try_open(path) {
            Ok(db) => (db, path.to_string()),
            Err(_) => (try_open(fallback)?, fallback.to_string()),
        };
        let _ = db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()));
        let _ = db.busy_timeout(std::time::Duration::from_secs(10));
        Ok(Store { db, path, in_tx: false })
    }

    pub fn memory() -> Store {
        Store::open(":memory:", ":memory:").expect("an in-memory database")
    }

    /// Writes batch into one transaction until `commit()` — the Python
    /// recorder's implicit transaction, so a busy bench is not an fsync per read.
    fn begin(&mut self) {
        if !self.in_tx {
            let _ = self.db.execute_batch("BEGIN");
            self.in_tx = true;
        }
    }

    pub fn commit(&mut self) {
        if self.in_tx {
            let _ = self.db.execute_batch("COMMIT");
            self.in_tx = false;
        }
    }

    pub fn read(&mut self, ts: f64, device: &str, leaf: &str, value: Option<&str>) {
        self.begin();
        let _ = self.db.execute("INSERT INTO reads VALUES (?,?,?,?)", params![ts, device, leaf, value]);
    }

    /// Whether a unit's newest read is a NULL — the explicit "no data" a tombstone writes:
    /// it is in a gap already (a restart does not write the gap's NULL a second time).
    pub fn in_gap(&self, device: &str) -> bool {
        self.db
            .query_row("SELECT value IS NULL FROM reads WHERE device=? ORDER BY ts DESC LIMIT 1", [device], |r| r.get::<_, bool>(0))
            .unwrap_or(false)
    }

    /// A unit's hourly self-test report (`<device>/SelfTest`, AUDIO.komand's the_hour), with its
    /// calibration — one row per device per hour, NEVER PRUNED: the unit's own record of how it
    /// tested and how long since it was calibrated (owner, 2026-11-07). The retained copy read
    /// again on a restart is the same (device, hour) and adds nothing.
    pub fn self_test(&mut self, ts: f64, device: &str, doc: &str) -> bool {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(doc) else { return false };
        let Some(hour) = v.get("hour").and_then(|h| h.as_str()) else { return false };
        let cal = v.get("calibration");
        self.begin();
        self.db.execute("INSERT OR IGNORE INTO selftests VALUES (?,?,?,?,?,?,?,?)", params![
            hour, device, ts, v.get("verdict").and_then(|x| x.as_str()),
            cal.and_then(|c| c.get("last")).and_then(|x| x.as_str()),
            cal.and_then(|c| c.get("since_days")).and_then(|x| x.as_f64()),
            cal.and_then(|c| c.get("count")).and_then(|x| x.as_i64()),
            doc,
        ]).map(|n| n == 1).unwrap_or(false)
    }

    /// (hour, verdict, calibrated, since_days, count) of one device, newest first.
    pub fn self_tests(&self, device: &str) -> Vec<(String, Option<String>, Option<String>, Option<f64>, Option<i64>)> {
        let Ok(mut q) = self.db.prepare("SELECT hour, verdict, calibrated, since_days, cal_count FROM selftests \
                                          WHERE device=? ORDER BY hour DESC") else { return Vec::new() };
        q.query_map(params![device], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    pub fn rig(&mut self, ts: f64, device: &str, readings: u32, state: &[u8]) {
        self.begin();
        let _ = self.db.execute("INSERT INTO rigs VALUES (?,?,?,?)", params![ts, device, readings, state]);
    }

    pub fn attention(&mut self, ts: f64, device: &str, leaf: &str, word: &str, was: Option<&str>) {
        self.begin();
        let _ = self.db.execute("INSERT INTO attention VALUES (?,?,?,?,?)", params![ts, device, leaf, word, was]);
    }

    pub fn screen(&mut self, ts: f64, device: &str, sha: &str, format: &str, data: &[u8]) {
        self.begin();
        let _ = self.db.execute("INSERT OR IGNORE INTO blobs VALUES (?,?,?)", params![sha, format, data]);
        let _ = self.db.execute("INSERT INTO screens VALUES (?,?,?,?,?)", params![ts, device, sha, format, data.len() as i64]);
    }

    /// The last attention word of every (device, leaf) — so a restart does not
    /// flag a device that was already dead before it as new news.
    pub fn last_attention(&self) -> Vec<(String, String, String)> {
        let sql = "SELECT device, leaf, word FROM attention a WHERE ts = \
                   (SELECT MAX(ts) FROM attention b WHERE b.device = a.device AND b.leaf = a.leaf)";
        let mut out = Vec::new();
        if let Ok(mut st) = self.db.prepare(sql) {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) {
                out.extend(rows.flatten());
            }
        }
        out
    }

    // -- nab_known: the bench's own evidence, which query each unit answered alone

    /// (command, ok, why) for one device.
    pub fn known(&self, device: &str) -> Vec<(String, bool, Option<String>)> {
        self.known_where("device=?", device)
    }

    /// (command, ok, why) for every unit of one model (`visa/<Family>/<Model>`).
    pub fn known_for_model(&self, model: &str) -> Vec<(String, bool, Option<String>)> {
        self.known_where("device LIKE ?", &format!("{model}/%"))
    }

    fn known_where(&self, clause: &str, arg: &str) -> Vec<(String, bool, Option<String>)> {
        let mut out = Vec::new();
        if let Ok(mut st) = self.db.prepare(&format!("SELECT command, ok, why FROM nab_known WHERE {clause}")) {
            if let Ok(rows) = st.query_map([arg], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?))) {
                out.extend(rows.flatten());
            }
        }
        out
    }

    pub fn learn(&mut self, device: &str, command: &str, ok: bool, why: Option<&str>, ts: f64) {
        self.begin();
        let _ = self.db.execute("INSERT OR REPLACE INTO nab_known VALUES (?,?,?,?,?)", params![device, command, ok as i64, why, ts]);
    }

    /// A winner, unless the table already has a verdict for it.
    pub fn learn_if_new(&mut self, device: &str, command: &str, ts: f64) {
        self.begin();
        let _ = self.db.execute("INSERT OR IGNORE INTO nab_known VALUES (?,?,?,?,?)", params![device, command, 1i64, Option::<String>::None, ts]);
    }

    pub fn forget(&mut self, device: &str, command: &str) {
        self.begin();
        let _ = self.db.execute("DELETE FROM nab_known WHERE device=? AND command=?", params![device, command]);
    }

    /// (device, count, newest ts) of nab_known, per device.
    pub fn known_marks(&self) -> Vec<(String, i64, f64)> {
        let mut out = Vec::new();
        if let Ok(mut st) = self.db.prepare("SELECT device, COUNT(*), MAX(ts) FROM nab_known GROUP BY device") {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<f64>>(2)?.unwrap_or(0.0)))) {
                out.extend(rows.flatten());
            }
        }
        out
    }

    /// (command, ok, why) of one device, by command.
    pub fn known_sorted(&self, device: &str) -> Vec<(String, bool, Option<String>)> {
        let mut rows = self.known(device);
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    pub fn prune(&mut self, now: f64, keep_reads_days: f64, keep_days: f64) {
        self.begin();
        let _ = self.db.execute("DELETE FROM reads WHERE ts < ?", params![now - keep_reads_days * 86400.0]);
        for table in ["rigs", "attention", "screens"] {
            let _ = self.db.execute(&format!("DELETE FROM {table} WHERE ts < ?"), params![now - keep_days * 86400.0]);
        }
        let _ = self.db.execute("DELETE FROM blobs WHERE sha NOT IN (SELECT DISTINCT sha FROM screens)", []);
    }

    // -- sessions: every RECORD / STOP edge, with its time (ROAD-3744)

    /// One RECORD (`on`) or STOP edge. Committed at once: an edge is rare and must survive a crash.
    /// Never pruned — a few rows a day, and the Gantivity chart's session lane is read from them.
    pub fn session_edge(&mut self, ts: f64, on: bool, why: &str) {
        self.begin();
        let _ = self.db.execute("INSERT INTO sessions VALUES (?,?,?)", params![ts, on as i64, why]);
        self.commit();
    }

    /// The newest edge: (ts, on), or None before the first RECORD.
    pub fn last_session_edge(&self) -> Option<(f64, bool)> {
        self.db
            .query_row("SELECT ts, recording FROM sessions ORDER BY ts DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
            .optional().ok().flatten()
    }

    /// When the agent last wrote its status row — the last moment a previous run was proven alive.
    pub fn agent_said(&self, name: &str) -> Option<f64> {
        self.db.query_row("SELECT ts FROM agent WHERE name=?", [name], |r| r.get(0)).optional().ok().flatten()
    }

    /// A session a previous run left open (it ended — crash, rebuild — while RECORD was on):
    /// closed at that run's last status, the last moment it was proven to be recording.
    /// Nothing is claimed past it (haze until proven). True when one was closed.
    pub fn close_dangling_session(&mut self, now: f64) -> bool {
        let Some((ts, true)) = self.last_session_edge() else { return false };
        let at = self.agent_said("recorder").filter(|&s| s >= ts).unwrap_or(ts).min(now);
        self.session_edge(at, false, "the recorder ended while recording (its last status)");
        true
    }

    // -- muted: the readings a person muted (src/repeats.rs) — kept across restarts, never pruned

    /// Committed at once: a person's press must survive a crash.
    pub fn mute(&mut self, device: &str, leaf: &str, since: f64, why: &str, by: &str) {
        self.begin();
        let _ = self.db.execute("INSERT OR REPLACE INTO muted VALUES (?,?,?,?,?)", params![device, leaf, since, why, by]);
        self.commit();
    }

    pub fn unmute(&mut self, device: &str, leaf: &str) {
        self.begin();
        let _ = self.db.execute("DELETE FROM muted WHERE device=? AND leaf=?", params![device, leaf]);
        self.commit();
    }

    /// (device, leaf, since, why, by) of every muted reading.
    pub fn mutes(&self) -> Vec<(String, String, f64, String, String)> {
        let Ok(mut q) = self.db.prepare("SELECT device, leaf, since, COALESCE(why, ''), COALESCE(by, '') FROM muted ORDER BY device, leaf")
        else { return Vec::new() };
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map(|rows| rows.flatten().collect()).unwrap_or_default()
    }

    /// The newest stored row of one (device, leaf): (value, ts) — what a muted reading last kept.
    pub fn last_value(&self, device: &str, leaf: &str) -> Option<(Option<String>, f64)> {
        self.db
            .query_row("SELECT value, ts FROM reads WHERE device=? AND leaf=? ORDER BY ts DESC LIMIT 1",
                       params![device, leaf], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional().ok().flatten()
    }

    /// This agent's status document, for WEB.OsApi's /api/os/captures.
    pub fn say_status(&mut self, name: &str, ts: f64, doc: &str) {
        self.begin();
        let _ = self.db.execute("INSERT OR REPLACE INTO agent VALUES (?,?,?)", params![name, ts, doc]);
    }

    pub fn count(&self, sql: &str) -> i64 {
        self.db.query_row(sql, [], |r| r.get(0)).optional().ok().flatten().unwrap_or(0)
    }
}

/// The setups a person saved (WEB.OsApi capture_setups.py writes `setups.sqlite`
/// beside this file): {device: newest doc}, for restating the Setup slots.
pub fn latest_setups(path: &Path) -> Vec<String> {
    let Ok(db) = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    let sql = "SELECT s.doc FROM setups s JOIN (SELECT device, MAX(ts) AS ts FROM setups GROUP BY device) m \
               ON s.device = m.device AND s.ts = m.ts";
    let mut out = Vec::new();
    if let Ok(mut st) = db.prepare(sql) {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) {
            out.extend(rows.flatten());
        }
    }
    out
}
