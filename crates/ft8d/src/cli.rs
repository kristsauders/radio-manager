//! Read-only CLI views over the SQLite database + state file.

use std::path::PathBuf;
use std::process::Command;

use rusqlite::{params, Connection};

pub fn usage() -> i32 {
    println!("usage: ft8d <daemon|web [port]|start|stop|status|latest [n]|events [n]|bands|import|worked|pause|resume|tune <freq_hz>>");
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
