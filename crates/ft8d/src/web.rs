//! Read-only dashboard server. Binds 127.0.0.1 only, serves the static
//! page embedded at build time and JSON views of the same data the CLI
//! reads. No POST/state-changing endpoints: control stays on the CLI.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

const INDEX: &str = include_str!("../../../web/index.html");

pub fn run(db_path: &PathBuf, state_path: &PathBuf, home_grid: &str, arg: Option<&str>) -> i32 {
    let port: u16 = arg
        .and_then(|a| a.parse().ok())
        .or_else(|| std::env::var("FT8D_WEB_PORT").ok().and_then(|v| v.parse().ok()))
        .unwrap_or(8080);
    // Default to loopback; FT8D_WEB_BIND=0.0.0.0 exposes it on the home
    // LAN only (this is a read-only view of local data, no control).
    let bind: std::net::IpAddr = std::env::var("FT8D_WEB_BIND")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| "127.0.0.1".parse().unwrap());
    let listener = match TcpListener::bind((bind, port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ft8d: cannot bind {bind}:{port}: {e}");
            return 1;
        }
    };
    println!("ft8d web: http://{bind}:{port}/");
    for stream in listener.incoming() {
        if let Ok(mut s) = stream {
            // A stalled client must not block the single-threaded server.
            s.set_read_timeout(Some(std::time::Duration::from_secs(2))).ok();
            handle(&mut s, db_path, state_path, home_grid);
        }
    }
    0
}

fn handle(s: &mut std::net::TcpStream, db: &PathBuf, state: &PathBuf, home_grid: &str) {
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();
    let query = req.split_whitespace().nth(1).unwrap_or("").split('?').nth(1).unwrap_or("");
    let (status, ctype, body) = match path.as_str() {
        "/" | "/index.html" => (200, "text/html; charset=utf-8", INDEX.to_string()),
        "/api/status" => (200, "application/json", api_status(db, state)),
        "/api/bands" => (200, "application/json", api_bands(db, home_grid)),
        "/api/latest" => (200, "application/json", api_latest(db, query, home_grid)),
        "/api/events" => (200, "application/json", api_events(db, query)),
        "/api/worked" => (200, "application/json", api_worked(db)),
        "/api/tx" => (200, "application/json", api_tx(db, query)),
        _ => (404, "text/plain", "not found".to_string()),
    };
    let _ = write!(
        s,
        "HTTP/1.1 {status} {}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        if status == 200 { "OK" } else { "Not Found" },
        body.len()
    );
}

fn open(db: &PathBuf) -> Option<Connection> {
    Connection::open(db).ok()
}

fn limit(query: &str, default: i64) -> i64 {
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("n=").and_then(|v| v.parse().ok()))
        .unwrap_or(default)
        .clamp(1, 200)
}

fn api_status(db: &PathBuf, state: &PathBuf) -> String {
    let mut v = match std::fs::read_to_string(state) {
        Ok(t) => serde_json::from_str::<Value>(&t).unwrap_or(json!({"state": "unknown"})),
        Err(_) => json!({"state": "not running (no state.json)"}),
    };
    if let Some(con) = open(db) {
        if let Ok(total) = con.query_row("SELECT COUNT(*) FROM decodes", [], |r| r.get::<_, i64>(0)) {
            v["total_decodes"] = json!(total);
        }
        if let Ok(new) = con.query_row(
            "SELECT COUNT(*) FROM seen WHERE first_seen >= datetime('now', '-1 hour')",
            [],
            |r| r.get::<_, i64>(0),
        ) {
            v["new_calls_last_hour"] = json!(new);
        }
    }
    v.to_string()
}

fn api_bands(db: &PathBuf, home_grid: &str) -> String {
    let mut bands = Vec::new();
    if let Some(con) = open(db) {
        for band in ft8_core::BANDS {
            let score = con
                .query_row(
                    "SELECT ewma, visits FROM band_state WHERE band = ?1",
                    params![band.label],
                    |r| Ok((r.get::<_, f64>(0)?, r.get::<_, u64>(1)?)),
                )
                .ok();
            let last = con
                .query_row(
                    "SELECT utc_start, n_decodes, unique_calls, mean_snr, n_cq FROM cycles WHERE band = ?1 ORDER BY id DESC LIMIT 1",
                    params![band.label],
                    |r| Ok(json!({"utc_start": r.get::<_, String>(0)?, "n_decodes": r.get::<_, i64>(1)?, "unique_calls": r.get::<_, i64>(2)?, "mean_snr": r.get::<_, Option<f64>>(3)?, "n_cq": r.get::<_, i64>(4)?})),
                )
                .ok();
            // Baseline: mean decodes over this band's last 20 cycles.
            // Hotness is judged against the band's own history, not a
            // global threshold (20m is naturally busier than 80m).
            let baseline: Option<f64> = con
                .query_row(
                    "SELECT AVG(n_decodes) FROM (SELECT n_decodes FROM cycles WHERE band = ?1 ORDER BY id DESC LIMIT 20)",
                    params![band.label],
                    |r| r.get::<_, Option<f64>>(0),
                )
                .ok()
                .flatten();
            let ewma = score.map(|s| s.0);
            let ratio = match (ewma, baseline) {
                (Some(e), Some(b)) if b > 0.0 => Some(e / b),
                _ => None,
            };
            // Propagation in the last hour: distances from grids in
            // decodes on this band (sender's grid, prefix-independent).
            let mut dists: Vec<f64> = Vec::new();
            if let Some(home) = ft8_core::grid_to_latlon(&home_grid) {
                if let Ok(mut stmt) = con.prepare(
                    "SELECT raw FROM decodes WHERE band = ?1 AND utc_start >= datetime('now','-1 hour')",
                ) {
                    if let Ok(rows) = stmt.query_map(params![band.label], |r| r.get::<_, String>(0)) {
                        for raw in rows.flatten() {
                            if let Some(g) = ft8_core::grid_of(&raw) {
                                if let Some(ll) = ft8_core::grid_to_latlon(g) {
                                    dists.push(ft8_core::distance_km(home, ll));
                                }
                            }
                        }
                    }
                }
            }
            dists.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median_km = if dists.is_empty() {
                None
            } else {
                Some(dists[dists.len() / 2])
            };
            let max_km = dists.last().copied();
            bands.push(json!({
                "label": band.label,
                "freq_hz": band.freq_hz,
                "utc_start": band.utc_start,
                "utc_end": band.utc_end,
                "ewma": ewma,
                "baseline": baseline,
                "ratio": ratio,
                "visits": score.map(|s| s.1),
                "last_cycle": last,
                "last_hour": {
                    "gridded": dists.len(),
                    "median_km": median_km,
                    "max_km": max_km,
                },
            }));
        }
        // Recent cycles for the chart, newest last.
        let mut cycles = Vec::new();
        if let Ok(mut stmt) = con.prepare("SELECT utc_start, band, n_decodes, unique_calls FROM cycles ORDER BY id DESC LIMIT 48") {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(json!({"utc_start": r.get::<_, String>(0)?, "band": r.get::<_, String>(1)?, "n_decodes": r.get::<_, i64>(2)?, "unique_calls": r.get::<_, i64>(3)?}))
            }) {
                cycles.extend(rows.flatten());
            }
        }
        cycles.reverse();
        return json!({"bands": bands, "recent_cycles": cycles}).to_string();
    }
    json!({"bands": bands, "recent_cycles": []}).to_string()
}

fn api_latest(db: &PathBuf, query: &str, home_grid: &str) -> String {
    let n = limit(query, 50);
    let mut out = Vec::new();
    let worked = crate::store::Store::open(db, &[]).ok().map(|s| s.worked_set());
    if let Some(con) = open(db) {
        if let Ok(mut stmt) = con.prepare("SELECT utc_start, band, freq, snr, offset, raw FROM decodes ORDER BY id DESC LIMIT ?1") {
            if let Ok(rows) = stmt.query_map(params![n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i32>(3)?, r.get::<_, i32>(4)?, r.get::<_, String>(5)?))
            }) {
                for row in rows.flatten() {
                    let call = ft8_core::first_call(&row.5);
                    let grid = ft8_core::grid_of(&row.5).map(str::to_string);
                    let dist_km = grid
                        .as_deref()
                        .and_then(ft8_core::grid_to_latlon)
                        .and_then(|ll| ft8_core::grid_to_latlon(home_grid).map(|h| ft8_core::distance_km(h, ll)));
                    let nov = worked
                        .as_ref()
                        .and_then(|w| call.as_deref().map(|c| ft8_core::novelty_for(w, c, grid.as_deref())));
                    out.push(json!({
                        "utc_start": row.0, "band": row.1, "freq": row.2, "snr": row.3,
                        "offset": row.4, "raw": row.5, "call": call,
                        "interesting": call.as_ref().is_some_and(|c| ft8_core::is_interesting(&c)),
                        "interesting_prefix": call.as_deref().and_then(ft8_core::interesting_prefix),
                        "why": call.as_deref().and_then(ft8_core::why_interesting),
                        "location": call.as_deref().and_then(ft8_core::location_of),
                        "grid": grid, "dist_km": dist_km,
                        "new_call": nov.map(|x| x.new_call).unwrap_or(false),
                        "new_grid": nov.map(|x| x.new_grid).unwrap_or(false),
                        "new_country": nov.map(|x| x.new_country).unwrap_or(false),
                        "new_label": nov.map(|x| x.label()).unwrap_or(""),
                    }));
                }
            }
        }
    }
    json!(out).to_string()
}

fn api_worked(db: &PathBuf) -> String {
    match crate::store::Store::open(db, &[]) {
        Ok(store) => {
            let (calls, grids, countries) = store.worked_counts();
            json!({"calls": calls, "grids": grids, "countries": countries,
                   "sources": store.adif_source_rows()}).to_string()
        }
        Err(_) => json!({"error": "cannot open db"}).to_string(),
    }
}

fn api_tx(db: &PathBuf, query: &str) -> String {
    let n = limit(query, 20);
    let mut out = json!({"dry_run": true, "tx_enable": null, "tx_arm": null,
        "attempts_last_hour": 0, "suppressed": 0, "active": null,
        "attempts": [], "audit": []});
    if let Ok(store) = crate::store::Store::open(db, &[]) {
        out["dry_run"] = json!(store.tx_get("dry_run").as_deref() != Some("0"));
        out["tx_enable"] = store.tx_get("tx_enable").map(|v| json!(v)).unwrap_or(json!(null));
        out["tx_arm"] = store.tx_get("tx_arm").map(|v| json!(v)).unwrap_or(json!(null));
        out["audit"] = json!(store.tx_log_rows(n).iter().map(|r| {
            json!({"utc_start": r.0, "target": r.1, "offset": r.2, "text": r.3, "power": r.4})
        }).collect::<Vec<_>>());
    }
    if let Some(con) = open(db) {
        out["attempts_last_hour"] = json!(con
            .query_row("SELECT COUNT(*) FROM tx_attempts WHERE started_utc >= datetime('now','-1 hour')", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0));
        out["suppressed"] = json!(con
            .query_row("SELECT COUNT(*) FROM tx_suppression WHERE until_utc > datetime('now')", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0));
        // A QSO is in progress while audit rows arrive and no attempt has
        // been recorded for it yet; attempts are written on completion.
        out["active"] = con
            .query_row(
                "SELECT utc_start, target, text FROM tx_audit WHERE utc_start >= datetime('now','-2 minutes') ORDER BY id DESC LIMIT 1",
                [], |r| Ok(json!({"utc_start": r.get::<_, String>(0)?, "target": r.get::<_, String>(1)?, "last": r.get::<_, String>(2)?})),
            ).ok().unwrap_or(json!(null));
        if let Ok(mut stmt) = con.prepare("SELECT started_utc, target, band, freq_hz, outcome, reason, n_slots FROM tx_attempts ORDER BY id DESC LIMIT 5") {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(json!({"started_utc": r.get::<_, String>(0)?, "target": r.get::<_, String>(1)?, "band": r.get::<_, String>(2)?, "freq_hz": r.get::<_, i64>(3)?, "outcome": r.get::<_, String>(4)?, "reason": r.get::<_, Option<String>>(5)?, "n_slots": r.get::<_, i64>(6)?}))
            }) {
                out["attempts"] = json!(rows.flatten().collect::<Vec<_>>());
            }
        }
    }
    out.to_string()
}

fn api_events(db: &PathBuf, query: &str) -> String {
    let n = limit(query, 50);
    let mut out = Vec::new();
    if let Some(con) = open(db) {
        if let Ok(mut stmt) = con.prepare("SELECT utc, kind, band, freq, call, detail FROM events ORDER BY id DESC LIMIT ?1") {
            if let Ok(rows) = stmt.query_map(params![n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?))
            }) {
                for row in rows.flatten() {
                    let call = row.4.clone();
                    out.push(json!({
                        "utc": row.0, "kind": row.1, "band": row.2, "freq": row.3,
                        "call": call, "detail": row.5,
                        "interesting": call.as_ref().is_some_and(|c| ft8_core::is_interesting(&c)),
                        "interesting_prefix": call.as_deref().and_then(ft8_core::interesting_prefix),
                        "why": call.as_deref().and_then(ft8_core::why_interesting),
                        "location": call.as_deref().and_then(ft8_core::location_of),
                    }));
                }
            }
        }
    }
    json!(out).to_string()
}
