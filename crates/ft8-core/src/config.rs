//! Runtime configuration. Single source of truth for hardware settings;
//! overridden by environment variables where noted (see docs/DESIGN.md).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Hamlib rig model for the IC-7300.
    pub rig_model: i32,
    pub rig_port: String,
    pub rig_baud: u32,
    pub rigctld_port: u16,
    /// ALSA capture device for the radio's USB audio codec.
    pub audio_device: String,
    pub jt9_threads: u32,
    pub jt9_nthreads: u32,
    pub settle_secs: f64,
    /// Where SQLite, state.json and work files live. Default: $XDG_DATA_HOME/ft8d or ~/ft8d/data.
    pub data_dir: Option<String>,
    /// Home maidenhead grid (4+ chars), used for decode distances.
    /// Default FN31 (the FN31AL operating position).
    pub home_grid: String,
    /// My current callsign (vanity). Default K2AKA.
    pub my_call: String,
    /// All callsigns I have operated under; excluded from novelty
    /// detection. Default: K2AKA plus the original KE2IPN.
    pub my_calls: Vec<String>,
    /// ADIF log files to import periodically for worked-set novelty.
    /// Default: POTACAT and WSJT-X IC-7300 exports.
    pub adif_sources: Vec<String>,
    /// Seconds between periodic ADIF imports. Default 900 (15 min).
    pub adif_import_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rig_model: 3073,
            rig_port: "/dev/ttyUSB0".to_string(),
            rig_baud: 115_200,
            rigctld_port: 4532,
            audio_device: "hw:3,0".to_string(),
            jt9_threads: 2,
            jt9_nthreads: 2,
            settle_secs: 1.0,
            data_dir: None,
            home_grid: "FN31".to_string(),
            my_call: "K2AKA".to_string(),
            my_calls: vec!["K2AKA".to_string(), "KE2IPN".to_string()],
            adif_sources: vec![
                "~/.config/POTACAT/potacat_qso_log.adi".to_string(),
                "~/.local/share/WSJT-X - IC7300/wsjtx_log.adi".to_string(),
            ],
            adif_import_secs: 900,
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(v) = std::env::var("FT8D_RIG_PORT") { cfg.rig_port = v; }
        if let Ok(v) = std::env::var("FT8D_AUDIO_DEVICE") { cfg.audio_device = v; }
        if let Ok(v) = std::env::var("FT8D_RIGCTLD_PORT") { if let Ok(p) = v.parse() { cfg.rigctld_port = p; } }
        if let Ok(v) = std::env::var("FT8D_DATA_DIR") { cfg.data_dir = Some(v); }
        if let Ok(v) = std::env::var("FT8D_HOME_GRID") { if !v.is_empty() { cfg.home_grid = v; } }
        if let Ok(v) = std::env::var("FT8D_MY_CALL") {
            if !v.is_empty() {
                cfg.my_call = v.trim().to_uppercase();
                if !cfg.my_calls.contains(&cfg.my_call) {
                    cfg.my_calls.push(cfg.my_call.clone());
                }
            }
        }
        if let Ok(v) = std::env::var("FT8D_ADIF_SOURCES") {
            if !v.is_empty() {
                cfg.adif_sources = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            }
        }
        if let Ok(v) = std::env::var("FT8D_ADIF_IMPORT_SECS") {
            if let Ok(n) = v.parse() { if n > 0 { cfg.adif_import_secs = n; } }
        }
        cfg
    }

    pub fn data_dir(&self) -> std::path::PathBuf {
        if let Some(d) = &self.data_dir {
            return std::path::PathBuf::from(d);
        }
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return std::path::PathBuf::from(xdg).join("ft8d");
            }
        }
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
            .join(".local").join("share").join("ft8d")
    }
}
