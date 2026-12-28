//! Band plan and smart rotation scoring.
//!
//! Rotation is deliberately *not* a round-robin: a band is revisited only
//! when it is due (hot, or long-neglected), and dwell adapts to the EWMA
//! decode rate. See `docs/DESIGN.md`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Band {
    pub label: &'static str,
    pub freq_hz: u32,
    /// UTC hour window; `end` may exceed 24 to wrap past midnight.
    pub utc_start: u32,
    pub utc_end: u32,
}

pub const BANDS: &[Band] = &[
    Band { label: "80m", freq_hz: 3_573_000, utc_start: 21, utc_end: 36 },
    Band { label: "40m", freq_hz: 7_074_000, utc_start: 0, utc_end: 24 },
    Band { label: "30m", freq_hz: 10_136_000, utc_start: 0, utc_end: 24 },
    Band { label: "20m", freq_hz: 14_074_000, utc_start: 0, utc_end: 24 },
    Band { label: "17m", freq_hz: 18_100_000, utc_start: 9, utc_end: 23 },
    Band { label: "15m", freq_hz: 21_074_000, utc_start: 10, utc_end: 22 },
    Band { label: "12m", freq_hz: 24_915_000, utc_start: 11, utc_end: 21 },
    Band { label: "10m", freq_hz: 28_074_000, utc_start: 11, utc_end: 22 },
    Band { label: "6m", freq_hz: 50_313_000, utc_start: 8, utc_end: 23 },
];

pub fn in_window(start: u32, end: u32, hour: u32) -> bool {
    if end <= 24 {
        start <= hour && hour < end
    } else {
        hour >= start || hour < end - 24
    }
}

pub fn eligible_bands(hour: u32) -> Vec<&'static Band> {
    BANDS.iter().filter(|b| in_window(b.utc_start, b.utc_end, hour)).collect()
}

/// Tunables for the rotation policy. Kept in one struct so tests and the
/// daemon share exactly one definition.
#[derive(Debug, Clone, Copy)]
pub struct RotationPolicy {
    pub min_dwell: u32,
    pub max_dwell: u32,
    pub hot_decode: f64,      // EWMA decodes/period: stay on a band
    pub dead_decode: f64,     // EWMA below this after min_dwell: leave
    pub exploration_cooldown_secs: f64,
}

impl Default for RotationPolicy {
    fn default() -> Self {
        Self {
            min_dwell: 3,
            max_dwell: 10,
            hot_decode: 6.0,
            dead_decode: 2.0,
            exploration_cooldown_secs: 900.0,
        }
    }
}

/// Snapshot of one band's persisted score, as read from `band_state`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BandScore {
    pub ewma: f64,
    pub last_seen_epoch: f64,
    pub visits: u64,
}

impl BandScore {
    pub fn update(self, decodes: usize, now_epoch: f64) -> Self {
        let ewma = if self.visits == 0 {
            decodes as f64
        } else {
            0.5 * self.ewma + 0.5 * decodes as f64
        };
        Self { ewma, last_seen_epoch: now_epoch, visits: self.visits + 1 }
    }
}

/// Choose the next band. `current`/`dwell` describe the band just decoded
/// (`dwell` is the number of periods already spent there, starting at 1).
pub fn choose_band(
    current: Option<&str>,
    dwell: u32,
    hour: u32,
    scores: &dyn Fn(&str) -> BandScore,
    now_epoch: f64,
    policy: &RotationPolicy,
) -> &'static Band {
    let eligible = eligible_bands(hour);
    let fallback = &BANDS[0];
    if eligible.is_empty() {
        return fallback;
    }
    if let Some(cur) = current {
        if let Some(band) = eligible.iter().find(|b| b.label == cur) {
            let ewma = scores(cur).ewma;
            if dwell < policy.min_dwell {
                return band;
            }
            if dwell < policy.max_dwell && ewma >= policy.hot_decode {
                return band;
            }
        }
    }
    // Explore: long-neglected bands first, then the hottest band.
    let mut candidates: Vec<&'static Band> =
        eligible.iter().copied().filter(|b| Some(b.label) != current).collect();
    if candidates.is_empty() {
        candidates = eligible.clone();
    }
    candidates
        .into_iter()
        .max_by(|a, b| {
            let (sa, sb) = (scores(a.label), scores(b.label));
            let neglected = |s: BandScore| now_epoch - s.last_seen_epoch > policy.exploration_cooldown_secs;
            neglected(sa)
                .cmp(&neglected(sb))
                .then(sa.ewma.partial_cmp(&sb.ewma).unwrap_or(std::cmp::Ordering::Equal))
                .then(sa.last_seen_epoch.partial_cmp(&sb.last_seen_epoch).unwrap_or(std::cmp::Ordering::Equal))
        })
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_wraps_midnight() {
        assert!(in_window(21, 36, 21));
        assert!(in_window(21, 36, 11));
        assert!(!in_window(21, 36, 12));
        assert!(!in_window(21, 36, 20));
    }

    #[test]
    fn eligible_daytime_has_all_bands() {
        assert_eq!(eligible_bands(11).len(), 9); // 11 UTC is inside 80m's wrapped window
        assert_eq!(eligible_bands(12).len(), 8);
    }

    #[test]
    fn eligible_early_morning_has_few_bands() {
        assert_eq!(eligible_bands(3).len(), 4); // 40, 30, 20, 80
    }

    #[test]
    fn stays_while_hot() {
        let picked = choose_band(Some("40m"), 3, 12, &|_| BandScore { ewma: 20.0, ..Default::default() }, 0.0, &RotationPolicy::default());
        assert_eq!(picked.label, "40m");
    }

    #[test]
    fn leaves_dead_band_after_min_dwell() {
        let picked = choose_band(Some("40m"), 3, 12, &|_| BandScore { ewma: 0.5, ..Default::default() }, 0.0, &RotationPolicy::default());
        assert_ne!(picked.label, "40m");
    }

    #[test]
    fn respects_min_dwell_even_when_dead() {
        let picked = choose_band(Some("40m"), 1, 12, &|_| BandScore { ewma: 0.0, ..Default::default() }, 0.0, &RotationPolicy::default());
        assert_eq!(picked.label, "40m");
    }

    #[test]
    fn ewma_blends() {
        let s = BandScore::default().update(10, 100.0).update(0, 115.0);
        assert_eq!(s.ewma, 5.0);
        assert_eq!(s.visits, 2);
    }
}
