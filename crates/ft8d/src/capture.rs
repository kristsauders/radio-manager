//! One FT8 period: 48 kHz capture -> 12 kHz resample -> jt9 decode.

use std::path::PathBuf;
use std::process::Command;

use ft8_core::{Decode, parse_jt9_output};

fn stamp(epoch: f64) -> String {
    let (y, mo, d, h, mi, s) = super::civil_from_epoch(epoch as i64);
    format!("{y:04}{mo:02}{d:02}_{h:02}{mi:02}{s:02}")
}

pub fn capture_and_decode(
    cfg: &ft8_core::Config,
    work: &PathBuf,
    band: &ft8_core::Band,
    cycle_start_epoch: f64,
) -> Result<Vec<Decode>, String> {
    let raw48 = work.join(format!("{}_{}_48k.wav", band.label, stamp(cycle_start_epoch)));
    let wav12 = work.join(format!("{}_{}.wav", band.label, stamp(cycle_start_epoch)));

    let r = Command::new("arecord")
        .args(["-q", "-D", &cfg.audio_device, "-c", "1", "-r", "48000", "-f", "S16_LE", "-d", "15"])
        .arg(&raw48)
        .output()
        .map_err(|e| e.to_string())?;
    if !r.status.success() || !raw48.exists() {
        return Err(format!("arecord failed: {}", String::from_utf8_lossy(&r.stderr).trim()));
    }
    Command::new("sox")
        .args(["-q"])
        .arg(&raw48)
        .args(["-r", "12000"])
        .arg(&wav12)
        .status()
        .map_err(|e| e.to_string())?;

    let r = Command::new("nice")
        .args(["-n", "10", "jt9", "-8", "-M", "-m", &cfg.jt9_threads.to_string(), "-N", &cfg.jt9_nthreads.to_string(), "-a"])
        .arg(work)
        .args(["-t"])
        .arg(work)
        .arg(&wav12)
        .output()
        .map_err(|e| e.to_string())?;
    if !r.status.success() {
        return Err(format!("jt9 failed: {}", String::from_utf8_lossy(&r.stderr).trim()));
    }
    prune_old_wavs(work);
    Ok(parse_jt9_output(&String::from_utf8_lossy(&r.stdout)))
}

fn prune_old_wavs(work: &PathBuf) {
    let mut wavs: Vec<PathBuf> = match std::fs::read_dir(work) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "wav")).collect(),
        Err(_) => return,
    };
    wavs.sort();
    for old in wavs.iter().take(wavs.len().saturating_sub(20)) {
        std::fs::remove_file(old).ok();
    }
}
