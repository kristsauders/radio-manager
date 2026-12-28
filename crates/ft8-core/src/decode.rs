//! Parsing of `jt9 -8 -M` text output.
//!
//! Example line:
//! `205015 -10 0.2 1219 ~ CQ KE9GTL EN41`

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decode {
    /// HHMMSS of the 15 s period.
    pub hhmmss: String,
    pub snr: i32,
    pub dt: f64,
    pub offset: u32,
    pub raw: String,
}

/// Returns the first callsign token of a decoded message, if any.
/// Handles plain calls and `<...>` placeholders (returns `None` for those).
pub fn first_call(raw: &str) -> Option<String> {
    raw.split_whitespace()
        .filter(|t| *t != "CQ" && !t.starts_with('<'))
        .find(|t| is_callsign(t))
        .map(str::to_string)
}

fn is_callsign(tok: &str) -> bool {
    let body = tok.strip_suffix('/').unwrap_or(tok);
    let mut chars = body.chars();
    let Some(first) = chars.next() else { return false };
    if !first.is_ascii_alphanumeric() || first == '<' {
        return false;
    }
    let len = body.chars().count();
    (3..=12).contains(&len) && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '/')
}

pub fn parse_jt9_output(text: &str) -> Vec<Decode> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let hhmmss = parts.next()?;
            if hhmmss.len() != 6 || !hhmmss.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let snr: i32 = parts.next()?.parse().ok()?;
            let dt: f64 = parts.next()?.parse().ok()?;
            let offset: u32 = parts.next()?.parse().ok()?;
            if parts.next()? != "~" {
                return None;
            }
            let raw = parts.collect::<Vec<_>>().join(" ");
            if raw.is_empty() {
                return None;
            }
            Some(Decode { hhmmss: hhmmss.to_string(), snr, dt, offset, raw })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
ALLCALL7.TXT is too short or broken?             d
205015 -10 0.2 1219 ~ CQ KE9GTL EN41
205015   2 0.1 2729 ~ W3RDM W9GY EN57
205015   3 0.1 2011 ~ <...> WB2JIV R-23
205015  -8 0.1  369 ~ <...> N0AMY EM57
205015  -3 0.4 2774 ~ CO2JD W2OR -16
";

    #[test]
    fn parses_real_jt9_sample() {
        let rows = parse_jt9_output(SAMPLE);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], Decode { hhmmss: "205015".into(), snr: -10, dt: 0.2, offset: 1219, raw: "CQ KE9GTL EN41".into() });
        assert_eq!(rows[4].snr, -3);
    }

    #[test]
    fn first_call_skips_placeholders() {
        assert_eq!(first_call("CQ KE9GTL EN41").as_deref(), Some("KE9GTL"));
        assert_eq!(first_call("W3RDM W9GY EN57").as_deref(), Some("W3RDM"));
        assert_eq!(first_call("<...> WB2JIV R-23").as_deref(), Some("WB2JIV"));
        assert_eq!(first_call("<...>"), None);
    }
}
