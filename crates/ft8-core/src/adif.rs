//! ADIF parsing for worked-log imports (POTACAT / WSJT-X exports).
//!
//! Pure text parsing: no filesystem, no SQLite. The daemon feeds file
//! contents in and stores the resulting worked set. Country is a
//! prefix-derived place (see `station::location_of`), which is a coarse
//! DXCC proxy: prefix-only, so portable suffixes and special-event
//! calls can mislead it. Grids are truncated to the 4-character square.

use std::collections::HashSet;

use crate::station::location_of;

/// One QSO record, reduced to what novelty checks need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkedQso {
    pub call: String,
    pub grid: Option<String>,
    pub country: Option<&'static str>,
}

/// Normalize a callsign to its base call: uppercase, drop any
/// `/suffix` portable suffix. `K2AKA/P` -> `K2AKA`.
pub fn normalize_call(raw: &str) -> String {
    raw.trim().to_uppercase().split('/').next().unwrap_or("").to_string()
}

/// Normalize a grid to its first 4 characters, uppercase.
pub fn normalize_grid(raw: &str) -> Option<String> {
    let g: String = raw.trim().to_uppercase().chars().take(4).collect();
    if g.len() == 4 && g.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(g)
    } else {
        None
    }
}

/// Parse one `<TAG:LEN>` or `<TAG:LEN:TYPE>` field at `pos`.
/// Returns (tag, value, next_pos). ADIF lengths are byte counts.
fn parse_field(text: &str, pos: usize) -> Option<(String, String, usize)> {
    let bytes = text.as_bytes();
    if pos >= bytes.len() || bytes[pos] != b'<' {
        return None;
    }
    let close = bytes[pos..].iter().position(|&b| b == b'>')? + pos;
    let header = &text[pos + 1..close];
    let mut parts = header.split(':');
    let tag = parts.next()?.to_ascii_uppercase();
    // Bare markers like <EOH> and <EOR> have no length or value.
    let Some(len_s) = parts.next() else {
        return Some((tag, String::new(), close + 1));
    };
    let len: usize = len_s.parse().ok()?;
    let start = close + 1;
    let end = start.checked_add(len)?;
    // ADIF lengths are byte counts; some logs contain multi-byte
    // characters, so never slice on a non-boundary.
    let value = text.get(start..end)?.to_string();
    Some((tag, value, end))
}

/// Parse all QSO records from an ADIF document. Header fields before
/// `<EOH>` are ignored; malformed fields are skipped, not fatal.
pub fn parse_adif(text: &str) -> Vec<WorkedQso> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let bytes = text.as_bytes();
    let mut cur: Option<(Option<String>, Option<String>)> = None; // (call, grid)
    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            pos += 1;
            continue;
        }
        match parse_field(text, pos) {
            Some((tag, value, next)) => {
                pos = next;
                match tag.as_str() {
                    "EOH" => cur = None,
                    "CALL" => {
                        let c = normalize_call(&value);
                        if !c.is_empty() {
                            cur.get_or_insert((None, None)).0 = Some(c);
                        }
                    }
                    "GRIDSQUARE" => {
                        cur.get_or_insert((None, None)).1 = normalize_grid(&value);
                    }
                    "EOR" => {
                        if let Some((Some(call), grid)) = cur.take() {
                            let country = location_of(&call);
                            out.push(WorkedQso { call, grid, country });
                        }
                    }
                    _ => {}
                }
            }
            None => pos += 1,
        }
    }
    out
}

/// The worked set built from imported ADIF records.
#[derive(Debug, Default)]
pub struct WorkedSet {
    pub calls: HashSet<String>,
    pub grids: HashSet<String>,
    pub countries: HashSet<String>,
}

impl WorkedSet {
    pub fn from_qsos(qsos: &[WorkedQso]) -> Self {
        let mut s = Self::default();
        for q in qsos {
            s.calls.insert(q.call.clone());
            if let Some(g) = &q.grid {
                s.grids.insert(g.clone());
            }
            if let Some(c) = q.country {
                s.countries.insert(c.to_string());
            }
        }
        s
    }

    pub fn add(&mut self, q: &WorkedQso) {
        self.calls.insert(q.call.clone());
        if let Some(g) = &q.grid {
            self.grids.insert(g.clone());
        }
        if let Some(c) = q.country {
            self.countries.insert(c.to_string());
        }
    }
}

/// What is new about a decoded station, relative to the worked set.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Novelty {
    pub new_call: bool,
    pub new_grid: bool,
    pub new_country: bool,
}

impl Novelty {
    pub fn is_any(&self) -> bool {
        self.new_call || self.new_grid || self.new_country
    }
    /// Highest-priority label for event/dashboard use.
    pub fn label(&self) -> &'static str {
        if self.new_country {
            "new_country"
        } else if self.new_grid {
            "new_grid"
        } else if self.new_call {
            "new_call"
        } else {
            "worked"
        }
    }
}

/// Compute novelty for a decoded call (and its grid, if any).
/// Country novelty is only judged when the prefix is known.
pub fn novelty_for(set: &WorkedSet, call: &str, grid: Option<&str>) -> Novelty {
    let base = normalize_call(call);
    let grid4 = grid.and_then(normalize_grid);
    Novelty {
        new_call: !set.calls.contains(&base),
        new_grid: grid4.as_ref().is_some_and(|g| !set.grids.contains(g)),
        new_country: location_of(&base).is_some_and(|c| !set.countries.contains(c)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<ADIF_VER:5>3.1.4
<PROGRAMID:7>POTACAT
<EOH>
<CALL:6>HI3QMT <GRIDSQUARE:6>EN62DA <MODE:3>FT8 <EOR>
<call:6>mi7xht <gridsquare:4>io64 <eor>
<CALL:6>K2AKA/P <GRIDSQUARE:6>FN31AL <EOR>
<CALL:5>JA1AB <GRIDSQUARE:2>PM <EOR>
<badfield <CALL:3>ZZ9
"#;

    #[test]
    fn parses_records_and_normalizes() {
        let qsos = parse_adif(SAMPLE);
        assert_eq!(qsos.len(), 4); // JA1AB kept: short grid normalizes to None
        assert_eq!(qsos[0].call, "HI3QMT");
        assert_eq!(qsos[0].grid.as_deref(), Some("EN62"));
        assert_eq!(qsos[0].country, None); // HI is not in PREFIX_PLACES yet
        assert_eq!(qsos[1].call, "MI7XHT");
        assert_eq!(qsos[1].grid.as_deref(), Some("IO64"));
        assert_eq!(qsos[2].call, "K2AKA");
        assert_eq!(qsos[2].grid.as_deref(), Some("FN31"));
    }

    #[test]
    fn worked_set_and_novelty() {
        let set = WorkedSet::from_qsos(&parse_adif(SAMPLE));
        assert!(set.calls.contains("HI3QMT"));
        // HI prefix is not in PREFIX_PLACES, so country is None; only
        // calls and grids are tracked for it.
        let n = novelty_for(&set, "HI3QMT", Some("EN62"));
        assert!(!n.new_call && !n.new_grid && !n.new_country);
        let n = novelty_for(&set, "HI3QMT", Some("EN63"));
        assert!(n.new_grid && !n.new_call);
        assert_eq!(n.label(), "new_grid");
        let n = novelty_for(&set, "SV2DGH", Some("PM95"));
        assert!(n.new_call && n.new_grid && n.new_country);
        assert_eq!(n.label(), "new_country");
        // Unknown prefix: country novelty is not judged.
        let n = novelty_for(&set, "ZZ9ZZ", None);
        assert!(n.new_call && !n.new_country);
    }
}
