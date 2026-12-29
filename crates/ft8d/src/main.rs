//! ft8d: FT8 monitor daemon + CLI for the IC-7300.
//!
//! Direct CAT (rigctld) + USB audio (arecord) + jt9. No GUI, no WSJT-X.
//! All domain rules live in `ft8-core`; this crate only wires hardware,
//! processes, files, and SQLite together. See docs/DESIGN.md.

mod capture;
mod cli;
mod rig;
mod store;
mod web;

use std::path::PathBuf;

fn main() {
    let cfg = ft8_core::Config::from_env();
    let data_dir = cfg.data_dir();
    std::fs::create_dir_all(&data_dir).ok();
    let db_path = data_dir.join("ft8d.db");
    let state_path = data_dir.join("state.json");
    let control_path = data_dir.join("control.json");

    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "help".into());
    let arg = args.next();
    let exit = match cmd.as_str() {
        "daemon" => daemon::run(&cfg, &data_dir, &db_path, &state_path, &control_path),
        "web" => web::run(&db_path, &state_path, &cfg.home_grid, arg.as_deref()),
        "status" => cli::status(&db_path, &state_path),
        "latest" => cli::latest(&db_path, arg.as_deref()),
        "events" => cli::events(&db_path, arg.as_deref()),
        "bands" => cli::bands(&db_path),
        "import" => cli::import_adif(&cfg, &db_path),
        "worked" => cli::worked(&db_path),
        "pause" => write_control(&control_path, "pause", None),
        "resume" => write_control(&control_path, "resume", None),
        "stop" => write_control(&control_path, "stop", None),
        "tx-status" => cli::tx_status(&db_path),
        "tx-log" => cli::tx_log(&db_path, arg.as_deref()),
        "tx-enable" => cli::tx_enable(&db_path),
        "tx-arm" => cli::tx_arm(&db_path),
        "call" => cli::tx_call(&control_path, arg.as_deref()),
        "stop-tx" => write_control(&control_path, "stop-tx", None),
        "tune" => match arg {
            Some(f) => write_control(&control_path, "tune", Some(f)),
            None => cli::usage(),
        },
        "start" => cli::systemctl("start"),
        _ => cli::usage(),
    };
    std::process::exit(exit);
}

fn write_control(path: &PathBuf, cmd: &str, arg: Option<String>) -> i32 {
    let payload = serde_json::json!({ "cmd": cmd, "arg": arg, "ts": chrono_free_ts() });
    // Atomic replace so the daemon never reads a torn file.
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, payload.to_string()).is_ok() {
        std::fs::rename(&tmp, path).ok();
        0
    } else {
        eprintln!("ft8d: cannot write control file {}", path.display());
        1
    }
}

/// ISO-8601 UTC timestamp without pulling in a chrono dependency.
fn chrono_free_ts() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_from_epoch(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn civil_from_epoch(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (h, mi, s) = ((tod / 3600) as u32, ((tod % 3600) / 60) as u32, (tod % 60) as u32);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d, h, mi, s)
}

mod daemon {
    use super::*;
    use ft8_core::{Band, RotationPolicy, choose_band};

    struct State {
        running: bool,
        paused: bool,
        manual: Option<&'static Band>,
    }

    pub fn run(
        cfg: &ft8_core::Config,
        data_dir: &PathBuf,
        db_path: &PathBuf,
        state_path: &PathBuf,
        control_path: &PathBuf,
    ) -> i32 {
        let work = data_dir.join("work");
        if std::fs::create_dir_all(&work).is_err() {
            eprintln!("ft8d: cannot create work dir {}", work.display());
            return 1;
        }
        let mut rig = match rig::Rig::start(cfg) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("ft8d: rigctld did not start: {e}");
                return 1;
            }
        };
        let mut store = match store::Store::open(db_path, &cfg.my_calls) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("ft8d: cannot open db: {e}");
                return 1;
            }
        };
        let mut st = State { running: true, paused: false, manual: None };
        let mut current: Option<&'static Band> = None;
        let mut dwell: u32 = 0;
        let mut last_start: Option<f64> = None;
        let policy = RotationPolicy::default();
        // Periodic ADIF import: at startup, then every adif_import_secs.
        let mut last_import: Option<f64> = None;
        while st.running {
            let now = epoch_now();
            if last_import.is_none() || now - last_import.unwrap() >= cfg.adif_import_secs as f64 {
                for src in &cfg.adif_sources {
                    let st2 = store.import_adif(src);
                    if st2.skipped_unchanged {
                        eprintln!("ft8d: adif import unchanged: {}", st2.path);
                    } else if let Some(err) = &st2.error {
                        eprintln!("ft8d: adif import {} failed: {err}", st2.path);
                    } else {
                        eprintln!(
                            "ft8d: adif import {}: {} qsos, +{} calls +{} grids +{} countries",
                            st2.path, st2.qsos, st2.added_calls, st2.added_grids, st2.added_countries
                        );
                    }
                }
                last_import = Some(now);
            }
            poll_control(control_path, &mut st);
            if st.paused {
                write_state(state_path, serde_json::json!({"state": "paused", "ts": chrono_free_ts()}));
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            }
            if let Some(band) = st.manual.take() {
                dwell = 0;
                current = Some(band);
            } else {
                dwell += 1;
                let hour = utc_hour();
                let picked = choose_band(
                    current.map(|b| b.label),
                    dwell,
                    hour,
                    &|label| store.band_score(label).unwrap_or_default(),
                    epoch_now(),
                    &policy,
                );
                current = Some(picked);
            }
            let Some(band) = current else { continue };
            write_state(state_path, serde_json::json!({
                "state": "tuning", "current_band": band.label, "freq": band.freq_hz, "dwell": dwell
            }));
            if let Err(e) = rig.tune(band.freq_hz) {
                eprintln!("ft8d: tune failed: {e}");
                dwell = 0;
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(cfg.settle_secs));
            // Prefer the boundary right after the previous capture (which
            // ended at last_start+15); falling back to the next boundary
            // would skip a period whenever decode takes >0s.
            // Allow up to 4s late: tune+settle+decode usually finishes
            // ~2s after the previous capture ends, and starting a few
            // seconds late still decodes most of the FT8 period.
            let boundary = match last_start {
                Some(prev) if prev + 15.0 > epoch_now() - 4.0 => prev + 15.0,
                _ => next_boundary(),
            };
            let cycle_start = boundary;
            last_start = Some(cycle_start);
            std::thread::sleep(std::time::Duration::from_secs_f64((boundary - epoch_now()).max(0.0)));
            match capture::capture_and_decode(cfg, &work, band, cycle_start) {
                Ok(rows) => {
                    store.store_cycle(band, cycle_start, &rows);
                    write_state(state_path, serde_json::json!({
                        "state": "idle", "current_band": band.label, "freq": band.freq_hz,
                        "dwell": dwell, "n_decodes": rows.len()
                    }));
                }
                Err(e) => {
                    eprintln!("ft8d: cycle failed on {}: {e}", band.label);
                    write_state(state_path, serde_json::json!({"state": "error", "error": e.to_string()}));
                    dwell = 0;
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            }
        }
        rig.stop();
        write_state(state_path, serde_json::json!({"state": "stopped", "ts": chrono_free_ts()}));
        0
    }

    fn poll_control(path: &PathBuf, st: &mut State) {
        let Ok(text) = std::fs::read_to_string(path) else { return };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            std::fs::remove_file(path).ok();
            return;
        };
        match v.get("cmd").and_then(|c| c.as_str()) {
            Some("pause") => st.paused = true,
            Some("resume") => st.paused = false,
            Some("stop") => st.running = false,
            Some("tune") => {
                if let Some(f) = v.get("arg").and_then(|a| a.as_str()).and_then(|s| s.parse::<u32>().ok()) {
                    // One-cycle manual tune, resolved to a known band so
                    // storage/scoring stay consistent. Unknown freqs ignored.
                    st.manual = ft8_core::BANDS.iter().find(|b| b.freq_hz == f);
                }
            }
            _ => {}
        }
        std::fs::remove_file(path).ok();
    }

    fn epoch_now() -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    fn utc_hour() -> u32 {
        super::civil_from_epoch(epoch_now() as i64).3
    }

    fn next_boundary() -> f64 {
        let now = epoch_now();
        let rem = now % 15.0;
        now + if rem > 0.05 { 15.0 - rem } else { 15.0 }
    }

    fn write_state(path: &PathBuf, value: serde_json::Value) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(&value).unwrap_or_default()).is_ok() {
            std::fs::rename(&tmp, path).ok();
        }
    }
}
