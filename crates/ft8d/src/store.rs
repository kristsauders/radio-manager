//! SQLite persistence: cycles, decodes, seen stations, band scores, events.

use std::path::PathBuf;

use ft8_core::{
    Band, BandScore, Decode, WorkedSet, first_call, grid_of, is_interesting
};
use rusqlite::{params, Connection};

pub struct Store {
    con: Connection,
    /// Callsigns I operate under; never flagged as new.
    my_calls: Vec<String>,
}

/// Result of one ADIF import attempt.
#[derive(Debug, Default)]
pub struct ImportStats {
    pub path: String,
    pub qsos: usize,
    pub added_calls: usize,
    pub added_grids: usize,
    pub added_countries: usize,
    pub skipped_unchanged: bool,
    pub error: Option<String>,
}

impl Store {
    pub fn open(path: &PathBuf, my_calls: &[String]) -> Result<Self, rusqlite::Error> {
        let con = Connection::open(path)?;
        con.execute_batch(
            "CREATE TABLE IF NOT EXISTS cycles(
                id INTEGER PRIMARY KEY, utc_start TEXT, band TEXT, freq INTEGER,
                n_decodes INTEGER, unique_calls INTEGER, mean_snr REAL,
                max_snr INTEGER, n_cq INTEGER, decode_secs REAL);
             CREATE TABLE IF NOT EXISTS decodes(
                id INTEGER PRIMARY KEY, cycle_id INTEGER, utc_start TEXT, band TEXT,
                freq INTEGER, snr INTEGER, offset INTEGER, raw TEXT);
             CREATE TABLE IF NOT EXISTS seen(
                call TEXT PRIMARY KEY, first_seen TEXT, last_seen TEXT, count INTEGER,
                first_band TEXT, last_band TEXT);
             CREATE TABLE IF NOT EXISTS band_state(
                band TEXT PRIMARY KEY, ewma REAL, last_seen REAL, visits INTEGER);
             CREATE TABLE IF NOT EXISTS events(
                id INTEGER PRIMARY KEY, utc TEXT, kind TEXT, band TEXT, freq INTEGER,
                call TEXT, detail TEXT);
             CREATE TABLE IF NOT EXISTS worked_calls(call TEXT PRIMARY KEY, source TEXT, first_imported TEXT);
             CREATE TABLE IF NOT EXISTS worked_grids(grid TEXT PRIMARY KEY, source TEXT, first_imported TEXT);
             CREATE TABLE IF NOT EXISTS worked_countries(country TEXT PRIMARY KEY, source TEXT, first_imported TEXT);
             CREATE TABLE IF NOT EXISTS adif_sources(
                path TEXT PRIMARY KEY, mtime_ns INTEGER, size INTEGER, qsos INTEGER,
                last_import TEXT, error TEXT);
              CREATE TABLE IF NOT EXISTS tx_attempts(
                 id INTEGER PRIMARY KEY, started_utc TEXT, target TEXT, band TEXT,
                 freq_hz INTEGER, outcome TEXT, reason TEXT, n_slots INTEGER);
              CREATE TABLE IF NOT EXISTS tx_suppression(
                 call TEXT PRIMARY KEY, kind TEXT, until_utc TEXT, reason TEXT);
              CREATE TABLE IF NOT EXISTS tx_audit(
                 id INTEGER PRIMARY KEY, utc_start TEXT, target TEXT, offset INTEGER,
                 text TEXT, power REAL, busy_snapshot TEXT);
              CREATE TABLE IF NOT EXISTS tx_state(key TEXT PRIMARY KEY, value TEXT);",
        )?;
        // `cycles.kind` ('rx'/'tx') for TX-slot exclusion. Migrate
        // pre-TX databases in place.
        let has_kind: bool = con
            .prepare("PRAGMA table_info(cycles)")
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
                for row in rows.flatten() {
                    if row == "kind" { return Ok(true); }
                }
                Ok(false)
            })
            .unwrap_or(false);
        if !has_kind {
            let _ = con.execute("ALTER TABLE cycles ADD COLUMN kind TEXT NOT NULL DEFAULT 'rx'", []);
        }
        // Dry-run is the default until a later step wires TX output;
        // CLI confirmations only ever record flags, never RF.
        let _ = con.execute("INSERT OR IGNORE INTO tx_state(key, value) VALUES('dry_run', '1')", []);
        Ok(Self { con, my_calls: my_calls.to_vec() })
    }

    /// Load the worked set from SQLite (for novelty checks at serve time).
    pub fn worked_set(&self) -> WorkedSet {
        let mut set = WorkedSet::default();
        if let Ok(mut stmt) = self.con.prepare("SELECT call FROM worked_calls") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                for c in rows.flatten() { set.calls.insert(c); }
            }
        }
        if let Ok(mut stmt) = self.con.prepare("SELECT grid FROM worked_grids") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                for g in rows.flatten() { set.grids.insert(g); }
            }
        }
        if let Ok(mut stmt) = self.con.prepare("SELECT country FROM worked_countries") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                for c in rows.flatten() { set.countries.insert(c); }
            }
        }
        set
    }

    pub fn worked_counts(&self) -> (i64, i64, i64) {
        let q = |sql: &str| self.con.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0);
        (q("SELECT COUNT(*) FROM worked_calls"), q("SELECT COUNT(*) FROM worked_grids"), q("SELECT COUNT(*) FROM worked_countries"))
    }

    pub fn adif_source_rows(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        if let Ok(mut stmt) = self
            .con
            .prepare("SELECT path, qsos, last_import, error FROM adif_sources ORDER BY path")
        {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(serde_json::json!({
                    "path": r.get::<_, String>(0)?,
                    "qsos": r.get::<_, Option<i64>>(1)?,
                    "last_import": r.get::<_, Option<String>>(2)?,
                    "error": r.get::<_, Option<String>>(3)?,
                }))
            }) {
                out.extend(rows.flatten());
            }
        }
        out
    }

    /// Import one ADIF file. Skipped when the file's mtime+size match
    /// the last import, so periodic runs are cheap and idempotent.
    pub fn import_adif(&mut self, raw_path: &str) -> ImportStats {
        let mut st = ImportStats { path: raw_path.to_string(), ..Default::default() };
        let path = expand_tilde(raw_path);
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                st.error = Some(format!("cannot stat {}: {e}", path.display()));
                self.record_source(&path, None, None, &st.error);
                return st;
            }
        };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        let size = meta.len() as i64;
        if let Ok((prev_mtime, prev_size)) = self.con.query_row(
            "SELECT mtime_ns, size FROM adif_sources WHERE path = ?1",
            params![path.display().to_string()],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        ) {
            if prev_mtime == mtime_ns && prev_size == size {
                st.skipped_unchanged = true;
                return st;
            }
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                st.error = Some(format!("cannot read {}: {e}", path.display()));
                self.record_source(&path, Some(mtime_ns), Some(size), &st.error);
                return st;
            }
        };
        let qsos = ft8_core::parse_adif(&text);
        st.qsos = qsos.len();
        let imported = super::chrono_free_ts();
        let tx = match self.con.transaction() {
            Ok(tx) => tx,
            Err(e) => {
                st.error = Some(e.to_string());
                return st;
            }
        };
        for q in &qsos {
            if tx
                .execute(
                    "INSERT OR IGNORE INTO worked_calls(call, source, first_imported) VALUES(?1,?2,?3)",
                    params![q.call, path.display().to_string(), imported],
                )
                .is_ok() && tx.changes() > 0
            {
                st.added_calls += 1;
            }
            if let Some(g) = &q.grid {
                if tx
                    .execute(
                        "INSERT OR IGNORE INTO worked_grids(grid, source, first_imported) VALUES(?1,?2,?3)",
                        params![g, path.display().to_string(), imported],
                    )
                    .is_ok() && tx.changes() > 0
                {
                    st.added_grids += 1;
                }
            }
            if let Some(c) = q.country {
                if tx
                    .execute(
                        "INSERT OR IGNORE INTO worked_countries(country, source, first_imported) VALUES(?1,?2,?3)",
                        params![c, path.display().to_string(), imported],
                    )
                    .is_ok() && tx.changes() > 0
                {
                    st.added_countries += 1;
                }
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO adif_sources(path, mtime_ns, size, qsos, last_import, error) VALUES(?1,?2,?3,?4,?5,NULL)",
            params![path.display().to_string(), mtime_ns, size, st.qsos as i64, imported],
        )
        .ok();
        tx.commit().ok();
        st
    }

    fn record_source(&self, path: &std::path::Path, mtime_ns: Option<i64>, size: Option<i64>, error: &Option<String>) {
        let _ = self.con.execute(
            "INSERT OR REPLACE INTO adif_sources(path, mtime_ns, size, qsos, last_import, error) VALUES(?1,?2,?3,NULL,NULL,?4)",
            params![path.display().to_string(), mtime_ns, size, error],
        );
    }


    pub fn band_score(&self, band: &str) -> Option<BandScore> {
        self.con
            .query_row(
                "SELECT ewma, last_seen, visits FROM band_state WHERE band = ?1",
                params![band],
                |r| {
                    Ok(BandScore {
                        ewma: r.get(0)?,
                        last_seen_epoch: r.get(1)?,
                        visits: r.get(2)?,
                    })
                },
            )
            .ok()
    }

    pub fn store_cycle(&mut self, band: &Band, cycle_start_epoch: f64, rows: &[Decode]) {
        let utc = format_epoch_utc(cycle_start_epoch);
        let unique: std::collections::HashSet<String> =
            rows.iter().filter_map(|r| first_call(&r.raw)).collect();
        let mean_snr = if rows.is_empty() {
            None
        } else {
            Some(rows.iter().map(|r| r.snr as f64).sum::<f64>() / rows.len() as f64)
        };
        let max_snr = rows.iter().map(|r| r.snr).max();
        let n_cq = rows.iter().filter(|r| r.raw.starts_with("CQ ")).count() as i64;

        // Snapshot the worked set once per cycle for novelty checks.
        let worked = self.worked_set();
        let prev = self.band_score(band.label).unwrap_or_default();
        let updated = prev.update(rows.len(), cycle_start_epoch);
        let mut tx = self.con.transaction().ok();
        if let Some(tx) = tx.as_mut() {
            let cid = tx
                .execute(
                    "INSERT INTO cycles(utc_start,band,freq,n_decodes,unique_calls,mean_snr,max_snr,n_cq,decode_secs,kind)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,NULL,'rx')",
                    params![utc, band.label, band.freq_hz, rows.len() as i64, unique.len() as i64, mean_snr, max_snr, n_cq],
                )
                .ok()
                .map(|_| tx.last_insert_rowid())
                .unwrap_or_default();

            for r in rows {
                tx.execute(
                    "INSERT INTO decodes(cycle_id,utc_start,band,freq,snr,offset,raw) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![cid, utc, band.label, band.freq_hz, r.snr, r.offset, r.raw],
                )
                .ok();
                if let Some(call) = first_call(&r.raw) {
                    let first_seen: Option<String> = tx
                        .query_row("SELECT first_seen FROM seen WHERE call = ?1", params![call], |r| r.get(0))
                        .ok();
                    if first_seen.is_none() {
                        tx.execute(
                            "INSERT INTO seen(call,first_seen,last_seen,count,first_band,last_band) VALUES(?1,?2,?2,1,?3,?3)",
                            params![call, utc, band.label],
                        )
                        .ok();
                        tx.execute(
                            "INSERT INTO events(utc,kind,band,freq,call,detail) VALUES(?1,'first_seen',?2,?3,?4,?5)",
                            params![utc, band.label, band.freq_hz, call, if is_interesting(&call) { "interesting" } else { "" }],
                        )
                        .ok();
                        // Novelty vs the imported worked log, only on
                        // first ft8d sighting so each station flags once.
                        // Own callsigns are never "new".
                        if !self.my_calls.iter().any(|c| c.eq_ignore_ascii_case(&call)) {
                            let nov = ft8_core::novelty_for(&worked, &call, grid_of(&r.raw));
                            if nov.is_any() {
                                let detail = [
                                    if nov.new_country { Some(format!("new country: {}", ft8_core::location_of(&call).unwrap_or("?"))) } else { None },
                                    if nov.new_grid { Some(format!("new grid {}", grid_of(&r.raw).unwrap_or("?"))) } else { None },
                                    if nov.new_call { Some("new callsign".to_string()) } else { None },
                                ]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join("; ");
                                tx.execute(
                                    "INSERT INTO events(utc,kind,band,freq,call,detail) VALUES(?1,?2,?3,?4,?5,?6)",
                                    params![utc, nov.label(), band.label, band.freq_hz, call, detail],
                                )
                                .ok();
                            }
                        }
                    } else {
                        tx.execute(
                            "UPDATE seen SET last_seen=?1, count=count+1, last_band=?2 WHERE call=?3",
                            params![utc, band.label, call],
                        )
                        .ok();
                    }
                    if r.raw.starts_with("CQ ") && is_interesting(&call) {
                        tx.execute(
                            "INSERT INTO events(utc,kind,band,freq,call,detail) VALUES(?1,'cq_interesting',?2,?3,?4,?5)",
                            params![utc, band.label, band.freq_hz, call, r.raw],
                        )
                        .ok();
                    }
                }
            }
            tx.execute(
                "INSERT OR REPLACE INTO band_state(band,ewma,last_seen,visits) VALUES(?1,?2,?3,?4)",
                params![band.label, updated.ewma, updated.last_seen_epoch, updated.visits],
            )
            .ok();
            if rows.len() >= 25 {
                tx.execute(
                    "INSERT INTO events(utc,kind,band,freq,detail) VALUES(?1,'hot_band',?2,?3,?4)",
                    params![utc, band.label, band.freq_hz, format!("{} decodes", rows.len())],
                )
                .ok();
            }
        }
        if let Some(tx) = tx.take() {
            tx.commit().ok();
        }
    }

    // ---- TX (dry-run storage; no RF path reads these yet) ----

    pub fn tx_get(&self, key: &str) -> Option<String> {
        self.con.query_row("SELECT value FROM tx_state WHERE key = ?1", params![key], |r| r.get(0)).ok()
    }
    pub fn tx_set(&self, key: &str, value: &str) -> Result<(), rusqlite::Error> {
        self.con.execute("INSERT OR REPLACE INTO tx_state(key, value) VALUES(?1, ?2)", params![key, value])?;
        Ok(())
    }
    #[allow(dead_code)] // dry-run storage; wired in step 5
    pub fn record_tx_attempt(&self, utc: &str, target: &str, band: &str, freq_hz: u32, outcome: &str, reason: Option<&str>, n_slots: u32) -> Result<(), rusqlite::Error> {
        self.con.execute("INSERT INTO tx_attempts(started_utc, target, band, freq_hz, outcome, reason, n_slots) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![utc, target, band, freq_hz as i64, outcome, reason, n_slots as i64])?;
        Ok(())
    }
    #[allow(dead_code)] // dry-run storage; wired in step 5
    pub fn record_tx_audit(&self, utc: &str, target: &str, offset: u32, text: &str, power: Option<f64>, busy_snapshot: &str) -> Result<(), rusqlite::Error> {
        self.con.execute("INSERT INTO tx_audit(utc_start, target, offset, text, power, busy_snapshot) VALUES(?1,?2,?3,?4,?5,?6)", params![utc, target, offset as i64, text, power, busy_snapshot])?;
        Ok(())
    }
    #[allow(dead_code)] // dry-run storage; wired in step 5
    pub fn record_tx_suppression(&self, call: &str, kind: &str, until_utc: &str, reason: &str) -> Result<(), rusqlite::Error> {
        self.con.execute("INSERT OR REPLACE INTO tx_suppression(call, kind, until_utc, reason) VALUES(?1,?2,?3,?4)", params![call.to_ascii_uppercase(), kind, until_utc, reason])?;
        Ok(())
    }
    #[allow(dead_code)] // dry-run storage; wired in step 5
    pub fn tx_suppressed(&self, call: &str, now_utc: &str) -> bool {
        // until_utc is ISO-8601 Z; lexicographic compare is valid.
        self.con.query_row("SELECT COUNT(*) FROM tx_suppression WHERE call = ?1 AND until_utc > ?2", params![call.to_ascii_uppercase(), now_utc], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(false)
    }
    /// (attempts in last hour by UTC string, active suppressions, last attempt)
    pub fn tx_summary(&self, since_utc: &str) -> (i64, i64, Option<String>) {
        let attempts = self.con.query_row("SELECT COUNT(*) FROM tx_attempts WHERE started_utc >= ?1", params![since_utc], |r| r.get(0)).unwrap_or(0);
        let suppressed = self.con.query_row("SELECT COUNT(*) FROM tx_suppression WHERE until_utc > ?1", params![since_utc], |r| r.get(0)).unwrap_or(0);
        let last = self.con.query_row("SELECT started_utc || ' ' || target || ' ' || outcome || COALESCE(' (' || reason || ')', '') FROM tx_attempts ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).ok();
        (attempts, suppressed, last)
    }
    pub fn tx_log_rows(&self, n: i64) -> Vec<(String, String, i64, String, Option<f64>)> {
        let mut out = Vec::new();
        if let Ok(mut stmt) = self.con.prepare("SELECT utc_start, target, offset, text, power FROM tx_audit ORDER BY id DESC LIMIT ?1") {
            if let Ok(rows) = stmt.query_map(params![n], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<f64>>(4)?))) {
                out.extend(rows.flatten());
            }
        }
        out
    }

}
fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

fn format_epoch_utc(epoch: f64) -> String {
    let (y, mo, d, h, mi, s) = super::civil_from_epoch(epoch as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp_db(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir().join(format!("ft8d-test-{name}-{}", std::process::id()));
        p.set_extension("db");
        let _ = std::fs::remove_file(&p);
        p
    }
    #[test]
    fn tx_tables_suppression_and_reopen() {
        let p = tmp_db("tx1");
        {
            let s = Store::open(&p, &["K2AKA".into()]).unwrap();
            assert_eq!(s.tx_get("dry_run").as_deref(), Some("1"));
            s.record_tx_attempt("2026-12-29T22:00:00Z", "W9XYZ", "20m", 14_074_000, "aborted", Some("NoReply"), 6).unwrap();
            s.record_tx_audit("2026-12-29T22:00:00Z", "W9XYZ", 1500, "K2AKA W9XYZ FN31", Some(0.62), "busy:3").unwrap();
            s.record_tx_suppression("W9XYZ", "failed", "2026-12-29T23:00:00Z", "no reply").unwrap();
            assert!(s.tx_suppressed("W9XYZ", "2026-12-29T22:30:00Z"));
            assert!(!s.tx_suppressed("W9XYZ", "2026-12-29T23:00:01Z"));
            assert!(!s.tx_suppressed("N0CALL", "2026-12-29T22:30:00Z"));
            let (att, supp, last) = s.tx_summary("2026-12-29T21:00:00Z");
            assert_eq!((att, supp), (1, 1));
            assert!(last.unwrap().contains("W9XYZ"));
            assert_eq!(s.tx_log_rows(10).len(), 1);
            assert_eq!(s.tx_log_rows(10)[0].3, "K2AKA W9XYZ FN31");
            s.tx_set("tx_enable", "2026-12-29T22:00:00Z").unwrap();
        }
        // Reopen: migration must be idempotent, data survives.
        let s = Store::open(&p, &[]).unwrap();
        assert_eq!(s.tx_get("tx_enable").as_deref(), Some("2026-12-29T22:00:00Z"));
        assert!(s.tx_suppressed("W9XYZ", "2026-12-29T22:30:00Z"));
        let _ = std::fs::remove_file(&p);
    }
    #[test]
    fn cycles_kind_migrates_from_pre_tx_schema() {
        let p = tmp_db("tx2");
        {
            let con = Connection::open(&p).unwrap();
            con.execute("CREATE TABLE cycles(id INTEGER PRIMARY KEY, utc_start TEXT, band TEXT, freq INTEGER, n_decodes INTEGER, unique_calls INTEGER, mean_snr REAL, max_snr INTEGER, n_cq INTEGER, decode_secs REAL)", []).unwrap();
            con.execute("INSERT INTO cycles(utc_start, band) VALUES('2026-12-29T21:00:00Z', '20m')", []).unwrap();
        }
        let _s = Store::open(&p, &[]).unwrap();
        let con = Connection::open(&p).unwrap();
        let kind: String = con.query_row("SELECT kind FROM cycles WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(kind, "rx");
        let _ = std::fs::remove_file(&p);
    }
}
