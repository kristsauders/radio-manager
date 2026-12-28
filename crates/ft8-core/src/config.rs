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
