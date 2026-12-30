//! Read-only CLI views over the SQLite database + state file.

use std::path::PathBuf;
use std::process::Command;

use rusqlite::{params, Connection};

pub fn usage() -> i32 {
    println!("usage: ft8d <daemon|web [port]|start|stop|status|latest [n]|events [n]|bands|import|worked|pause|resume|tune <freq_hz>|tx-status|tx-log [n]|tx-enable|tx-arm|call <target>|stop-tx>");
    0
}

pub fn systemctl(action: &str) -> i32 {
    Command::new("systemctl")
        .args(["--user", action, "ft8d"])
        .status()
        .map(|s| if s.success() { 0 } else { 1 })
        .unwrap_or(1)
}

fn open(path: &PathBuf) -> Option<Connection> {
    Connection::open(path).ok()
}

pub fn status(db: &PathBuf, state: &PathBuf) -> i32 {
    match std::fs::read_to_string(state) {
        Ok(text) => println!("{text}"),
        Err(_) => println!("not running (no state.json)"),
    }
    if let Some(con) = open(db) {
        if let Ok(mut stmt) = con.prepare("SELECT band, ewma, visits FROM band_state ORDER BY ewma DESC LIMIT 8") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, u64>(2)?))) {
                let scores: Vec<_> = rows.flatten().map(|(b, e, v)| format!("{b}={e:.1} ({v} visits)")).collect();
                println!("Band scores (EWMA decodes/period): {}", scores.join(", "));
            }
        }
        if let Ok(count) = con.query_row("SELECT COUNT(*) FROM decodes", [], |r| r.get::<_, i64>(0)) {
            println!("Total decodes stored: {count}");
        }
    }
    0
}

pub fn latest(db: &PathBuf, arg: Option<&str>) -> i32 {
    let n: i64 = arg.and_then(|a| a.parse().ok()).unwrap_or(20);
    if let Some(con) = open(db) {
        if let Ok(mut stmt) = con.prepare("SELECT utc_start, band, freq, snr, raw FROM decodes ORDER BY id DESC LIMIT ?1") {
            if let Ok(rows) = stmt.query_map(params![n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i32>(3)?, r.get::<_, String>(4)?))
            }) {
                for row in rows.flatten() {
                    println!("{} {:>4} {:.4} MHz {:+} dB  {}", row.0, row.1, row.2 as f64 / 1e6, row.3, row.4);
                }
            }
        }
    }
    0
}

pub fn events(db: &PathBuf, arg: Option<&str>) -> i32 {
    let n: i64 = arg.and_then(|a| a.parse().ok()).unwrap_or(20);
    if let Some(con) = open(db) {
        if let Ok(mut stmt) = con.prepare("SELECT utc, kind, band, freq, call, detail FROM events ORDER BY id DESC LIMIT ?1") {
            if let Ok(rows) = stmt.query_map(params![n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?))
            }) {
                for row in rows.flatten() {
                    println!("{} {:<15} {:>4} {:.4} MHz {:<10} {}", row.0, row.1, row.2, row.3 as f64 / 1e6, row.4.unwrap_or_default(), row.5.unwrap_or_default());
                }
            }
        }
    }
    0
}

pub fn import_adif(cfg: &ft8_core::Config, db: &PathBuf) -> i32 {
    let mut store = match crate::store::Store::open(db, &cfg.my_calls) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ft8d: cannot open db: {e}");
            return 1;
        }
    };
    for src in &cfg.adif_sources {
        let st = store.import_adif(src);
        if st.skipped_unchanged {
            println!("{}: unchanged, skipped", st.path);
        } else if let Some(err) = &st.error {
            println!("{}: ERROR {err}", st.path);
        } else {
            println!(
                "{}: {} qsos, +{} calls +{} grids +{} countries",
                st.path, st.qsos, st.added_calls, st.added_grids, st.added_countries
            );
        }
    }
    let (calls, grids, countries) = store.worked_counts();
    println!("worked set: {calls} calls, {grids} grids, {countries} countries");
    0
}

pub fn worked(db: &PathBuf) -> i32 {
    if let Ok(store) = crate::store::Store::open(db, &[]) {
        let (calls, grids, countries) = store.worked_counts();
        println!("worked set: {calls} calls, {grids} grids, {countries} countries");
        for row in store.adif_source_rows() {
            println!("  {row}");
        }
    } else {
        eprintln!("ft8d: cannot open db");
        return 1;
    }
    0
}

pub fn bands(db: &PathBuf) -> i32 {
    for band in ft8_core::BANDS {
        let line = match open(db).and_then(|con| {
            con.query_row("SELECT ewma, visits FROM band_state WHERE band = ?1", params![band.label], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, u64>(1)?))).ok()
        }) {
            Some((ewma, visits)) => format!("ewma={ewma:.1} visits={visits}"),
            None => "never visited".to_string(),
        };
        println!("{:>4} {:8.4} MHz  UTC {:02}-{:02}  {}", band.label, band.freq_hz as f64 / 1e6, band.utc_start, band.utc_end % 24, line);
    }
    0
}

// ---- TX visibility (dry-run only: records flags, never transmits) ----

fn epoch_now_i64() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn ts_plus(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = crate::civil_from_epoch(epoch_now_i64() + secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
fn ts_epoch(s: &str) -> Option<i64> {
    // Parse the YYYY-MM-DDTHH:MM:SSZ form we write ourselves.
    if s.len() != 20 || s.as_bytes().get(19) != Some(&b'Z') { return None; }
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // Howard Hinnant days_from_civil, relative to 1970-01-01.
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + h * 3_600 + mi * 60 + sec)
}

pub fn tx_status(db: &PathBuf) -> i32 {
    if let Ok(store) = crate::store::Store::open(db, &[]) {
        let dry = store.tx_get("dry_run").as_deref() == Some("1");
        let enable_ok = store.tx_get("tx_enable").and_then(|v| ts_epoch(&v)).is_some_and(|e| epoch_now_i64() >= e && epoch_now_i64() - e < 3600);
        let armed = store.tx_get("tx_arm").and_then(|v| ts_epoch(&v)).is_some_and(|e| epoch_now_i64() >= e && epoch_now_i64() - e < 3600);
        let (attempts_hour, suppressed, last) = store.tx_summary(&ts_plus(-3600));
        println!("TX: dry-run={dry} enable_valid={enable_ok} armed={armed}");
        println!("attempts last hour: {attempts_hour} (cap 20); active suppressions: {suppressed}");
        println!("last attempt: {}", last.unwrap_or_else(|| "none".into()));
    } else {
        eprintln!("ft8d: cannot open db"); return 1;
    }
    0
}

pub fn tx_log(db: &PathBuf, arg: Option<&str>) -> i32 {
    let n: i64 = arg.and_then(|a| a.parse().ok()).unwrap_or(20);
    if let Ok(store) = crate::store::Store::open(db, &[]) {
        for (utc, target, offset, text, power) in store.tx_log_rows(n) {
            println!("{utc} {target:>7} @{offset:>4} Hz power={}  {text}", power.map(|p| format!("{p:.2}")).unwrap_or_else(|| "-".into()));
        }
    }
    0
}

/// Session confirmation 1 of 2. Records an expiring flag only.
pub fn tx_enable(db: &PathBuf) -> i32 {
    if let Ok(store) = crate::store::Store::open(db, &[]) {
        store.tx_set("tx_enable", &crate::chrono_free_ts()).ok();
        println!("tx-enable recorded (valid 1 hour). This does not transmit.");
    }
    0
}

/// Session confirmation 2 of 2. Requires a valid tx-enable.
/// Still dry-run: the daemon has no TX output wired in this build.
pub fn tx_arm(db: &PathBuf) -> i32 {
    if let Ok(store) = crate::store::Store::open(db, &[]) {
        let ok = store.tx_get("tx_enable").and_then(|v| ts_epoch(&v)).is_some_and(|e| epoch_now_i64() >= e && epoch_now_i64() - e < 3600);
        if !ok { eprintln!("tx-arm refused: no valid tx-enable in the last hour"); return 1; }
        store.tx_set("tx_arm", &crate::chrono_free_ts()).ok();
        println!("tx-arm recorded (valid 1 hour). DRY-RUN still on: daemon has no TX output wired.");
    }
    0
}

pub fn tx_call(control: &PathBuf, target: Option<&str>) -> i32 {
    let Some(raw) = target else { return usage(); };
    let target = raw.to_ascii_uppercase();
    if !(3..=6).contains(&target.len()) || !target.chars().all(|c| c.is_ascii_alphanumeric()) {
        eprintln!("ft8d: invalid target callsign: {raw}"); return 1;
    }
    if ft8_core::pack77(&format!("K2AKA {target} FN31")).is_err() {
        eprintln!("ft8d: message to {target} does not encode"); return 1;
    }
    println!("DRY-RUN: would call {target} next slot (no RF in this build).");
    crate::write_control(control, "call", Some(target))
}
