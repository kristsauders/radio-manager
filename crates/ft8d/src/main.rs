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
        pending_call: Option<String>,
        stop_tx: bool,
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
        let mut st = State { running: true, paused: false, manual: None, pending_call: None, stop_tx: false };
        let mut tx = TxDriver::new(&cfg.my_call, &cfg.home_grid);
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
            if st.stop_tx {
                st.stop_tx = false;
                st.pending_call = None;
                tx.handle_stop_tx(&mut store);
            }
            if let Some(c) = st.pending_call.take() { tx.pending = Some(c); }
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
                    // Dry-run TX only: feed decodes to the state machine
                    // and log would-be transmissions. No PTT, no audio.
                    tx.feed(&mut store, cfg, band, &rows, cycle_start);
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
            Some("call") => {
                if let Some(a) = v.get("arg").and_then(|a| a.as_str()) {
                    st.pending_call = Some(a.to_ascii_uppercase());
                }
            }
            Some("stop-tx") => st.stop_tx = true,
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

    /// Dry-run driver: feeds decoded slots to the pure `TxMachine`
    /// and records would-be transmissions in TX storage. It has no
    /// PTT or audio-output path at all; `dry_run != "1"` disables it.
    struct TxDriver {
        machine: ft8_core::TxMachine,
        pending: Option<String>,
        last3: Vec<ft8_core::SlotOffsets>,
        budget: ft8_core::AttemptBudget,
        attempt: Option<AttemptMeta>,
    }
    struct AttemptMeta {
        target: String,
        band: &'static str,
        freq_hz: u32,
        started_utc: String,
        offset: u32,
        slots: u32,
    }

    impl TxDriver {
        fn new(my_call: &str, my_grid: &str) -> Self {
            Self {
                machine: ft8_core::TxMachine::new(my_call, my_grid),
                pending: None,
                last3: Vec::new(),
                budget: ft8_core::AttemptBudget::new(20),
                attempt: None,
            }
        }

        fn handle_stop_tx(&mut self, store: &mut crate::store::Store) {
            if let ft8_core::Action::Abort(r) = self.machine.stop_tx() {
                self.finish_abort(store, r);
            }
        }

        fn feed(&mut self, store: &mut crate::store::Store, cfg: &ft8_core::Config, band: &'static Band, rows: &[ft8_core::Decode], cycle_start: f64) {
            let slot: ft8_core::SlotOffsets = rows.iter().filter_map(|d| ft8_core::first_call(&d.raw).map(|c| (c, d.offset))).collect();
            self.last3.push(slot);
            if self.last3.len() > 3 { self.last3.remove(0); }
            let incoming: Vec<ft8_core::Incoming> = rows.iter().map(|d| decode_to_incoming(d, cfg)).collect();
            let now_utc = store_utc(cycle_start);
            if self.machine.state() == ft8_core::TxState::Idle {
                if let Some(target) = self.pending.take() {
                    self.try_start(store, cfg, band, &incoming, &target, true, cycle_start, &now_utc);
                } else {
                    self.try_auto(store, cfg, band, &incoming, cycle_start, &now_utc);
                }
                return;
            }
            if let Some(a) = self.attempt.as_mut() { a.slots += 1; }
            match self.machine.on_slot(&incoming) {
                ft8_core::Action::Transmit(msg) => {
                    if let Some(a) = &self.attempt {
                        let _ = store.record_tx_audit(&a.started_utc, &a.target, a.offset, &msg, None, &format!("dry-run busy_slots={}", self.last3.len()));
                    }
                    eprintln!("ft8d: DRY-RUN TX would send: {msg}");
                }
                ft8_core::Action::Complete => self.finish_complete(store),
                ft8_core::Action::Abort(r) => self.finish_abort(store, r),
                ft8_core::Action::Wait => {}
            }
        }

        fn try_auto(&mut self, store: &mut crate::store::Store, cfg: &ft8_core::Config, band: &'static Band, incoming: &[ft8_core::Incoming], cycle_start: f64, now_utc: &str) {
            if !self.gates_open(store, cycle_start) { return; }
            let worked = store.worked_set();
            for d in incoming {
                if !d.addressed_to_us || d.garbled || cfg.my_calls.iter().any(|c| c.eq_ignore_ascii_case(&d.sender)) {
                    continue;
                }
                if !matches!(d.kind, ft8_core::MsgKind::Grid | ft8_core::MsgKind::Report(_)) { continue; }
                // Incoming carries no grid; novelty is judged on the
                // call (and country via prefix) only.
                if !ft8_core::novelty_for(&worked, &d.sender, None).is_any() { continue; }
                if store.tx_suppressed(&d.sender, now_utc) { continue; }
                self.try_start(store, cfg, band, incoming, &d.sender, false, cycle_start, now_utc);
                break;
            }
        }

        fn try_start(&mut self, store: &mut crate::store::Store, _cfg: &ft8_core::Config, band: &'static Band, incoming: &[ft8_core::Incoming], target: &str, _manual: bool, cycle_start: f64, now_utc: &str) {
            if !self.gates_open(store, cycle_start) { return; }
            if store.tx_suppressed(target, now_utc) { return; }
            let Some(offset) = ft8_core::pick_offset(&self.last3, target) else { return; };
            if !self.budget.try_record(cycle_start as u64) { return; }
            let snr = incoming.iter().find(|d| d.sender.eq_ignore_ascii_case(target) && !d.garbled).and_then(|d| d.snr);
            if let ft8_core::Action::Transmit(msg) = self.machine.start(target, snr) {
                self.attempt = Some(AttemptMeta { target: target.to_ascii_uppercase(), band: band.label, freq_hz: band.freq_hz, started_utc: now_utc.to_string(), offset, slots: 0 });
                let _ = store.record_tx_audit(now_utc, target, offset, &msg, None, &format!("dry-run busy_slots={}", self.last3.len()));
                eprintln!("ft8d: DRY-RUN TX would send: {msg} @ {offset} Hz");
            }
        }

        /// All start gates except suppression/budget: dry-run on,
        /// and both expiring confirmations present.
        fn gates_open(&self, store: &crate::store::Store, now: f64) -> bool {
            if store.tx_get("dry_run").as_deref() != Some("1") { return false; }
            let now = now as i64;
            let fresh = |k: &str| store.tx_get(k).and_then(|v| iso_epoch(&v)).is_some_and(|e| now >= e && now - e < 3600);
            fresh("tx_enable") && fresh("tx_arm")
        }

        fn finish_complete(&mut self, store: &mut crate::store::Store) {
            if let Some(a) = self.attempt.take() {
                let _ = store.record_tx_attempt(&a.started_utc, &a.target, a.band, a.freq_hz, "completed", None, a.slots);
            }
            self.machine.reset();
        }
        fn finish_abort(&mut self, store: &mut crate::store::Store, reason: ft8_core::AbortReason) {
            if let Some(a) = self.attempt.take() {
                let _ = store.record_tx_attempt(&a.started_utc, &a.target, a.band, a.freq_hz, "aborted", Some(&format!("{reason:?}")), a.slots);
                if !matches!(reason, ft8_core::AbortReason::StopTx) {
                    let until = store_utc(epoch_now() + 3600.0);
                    let _ = store.record_tx_suppression(&a.target, "failed", &until, &format!("{reason:?}"));
                }
            }
            self.machine.reset();
        }
    }

    fn store_utc(epoch: f64) -> String {
        let (y, mo, d, h, mi, s) = civil_from_epoch(epoch as i64);
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
    }
    fn iso_epoch(s: &str) -> Option<i64> {
        if s.len() != 20 || !s.ends_with('Z') { return None; }
        let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
        let (y, mo, d, h, mi, sec) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
        let yy = if mo <= 2 { y - 1 } else { y };
        let era = yy.div_euclid(400);
        let yoe = yy.rem_euclid(400);
        let mp = if mo > 2 { mo - 3 } else { mo + 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Some((era * 146_097 + doe - 719_468) * 86_400 + h * 3_600 + mi * 60 + sec)
    }
    fn decode_to_incoming(d: &ft8_core::Decode, cfg: &ft8_core::Config) -> ft8_core::Incoming {
        let Some(sender) = ft8_core::first_call(&d.raw) else {
            return ft8_core::Incoming::garbled("");
        };
        if d.raw.split_whitespace().any(|t| t.starts_with('<')) {
            return ft8_core::Incoming::garbled(&sender);
        }
        let tokens: Vec<&str> = d.raw.split_whitespace().collect();
        let addressed = tokens.get(1).is_some_and(|t| cfg.my_calls.iter().any(|c| c.eq_ignore_ascii_case(t)));
        let kind = if tokens.iter().any(|&t| t == "73") {
            ft8_core::MsgKind::SeventyThree
        } else if tokens.iter().any(|&t| t == "RR73" || t == "RRR") {
            ft8_core::MsgKind::Rr73
        } else if let Some(r) = tokens.iter().find_map(|t| parse_report(t)) {
            ft8_core::MsgKind::Report(r)
        } else if ft8_core::grid_of(&d.raw).is_some() {
            ft8_core::MsgKind::Grid
        } else {
            ft8_core::MsgKind::Other
        };
        ft8_core::Incoming::clean(&sender, addressed, kind, Some(d.snr.clamp(-128, 127) as i8))
    }
    pub(crate) fn parse_report(t: &str) -> Option<i8> {
        // `R-10` (their report to us, echoed form) or bare `-10`/`+05`
        // (the normal reply form). Anything else is not a report.
        let rest = t.strip_prefix('R').unwrap_or(t);
        if rest.len() < 2 { return None; }
        let (sign, digits) = rest.split_at(1);
        if !(sign == "-" || sign == "+") || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
        rest.parse::<i8>().ok()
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

#[cfg(test)]
mod tests {
    use super::daemon::parse_report;
    #[test]
    fn parse_report_forms() {
        assert_eq!(parse_report("R-10"), Some(-10));
        assert_eq!(parse_report("R+05"), Some(5));
        assert_eq!(parse_report("-10"), Some(-10));
        assert_eq!(parse_report("+05"), Some(5));
        assert_eq!(parse_report("R"), None);
        assert_eq!(parse_report("RR73"), None);
        assert_eq!(parse_report("FN31"), None);
        assert_eq!(parse_report("73"), None);
    }
}
