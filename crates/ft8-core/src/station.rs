//! Callsign prefix heuristics for flagging interesting / DX-ish stations.
//! This is deliberately a first pass: a real prefix database replaces the
//! static set later (see docs/ROADMAP.md).

const INTERESTING_PREFIXES: &[&str] = &[
    "3D2", "8P", "VP", "4J", "5B", "5Z", "9J", "C6", "HC", "KG", "TN", "TU",
    "V5", "6Y", "DU", "OD", "4X", "9H", "A7", "CN", "EA", "HK", "JA", "VK",
    "ZL", "ZS", "PY", "LU", "XE", "P", "F", "G", "I", "DL", "PA", "CT", "HB",
    "OE", "IK", "ON", "SM", "LA", "OH", "OK", "OM", "OZ", "SV", "TA", "TF",
    "TM", "UR", "RA", "YL",
];

/// Best-effort ITU-ish prefix: one digit + letter, or one/two letters.
pub fn prefix_of(call: &str) -> &str {
    let bytes = call.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_digit() && bytes[1].is_ascii_alphabetic() {
        return &call[..2];
    }
    let letters = bytes.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    &call[..letters.min(2).max(1).min(bytes.len())]
}

/// North-American local prefixes (N/AA-AL, K/W, VE/VY) are deprioritised;
/// everything else in the interesting set is flagged.
pub fn is_interesting(call: &str) -> bool {
    if call.starts_with("VE") || call.starts_with("VY") || call.starts_with('N') || call.starts_with('W') {
        return false;
    }
    if call.starts_with('K') || (call.starts_with('A') && call.len() >= 2 && ('A'..='L').contains(&(call.as_bytes()[1] as char))) {
        return false;
    }
    INTERESTING_PREFIXES.iter().any(|p| call.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        assert_eq!(prefix_of("JA1ABC"), "JA");
        assert_eq!(prefix_of("3D2X"), "3D");
        assert_eq!(prefix_of("W1AW"), "W");
    }

    #[test]
    fn interesting_flags_dx_not_local() {
        assert!(is_interesting("JA1XYZ"));
        assert!(is_interesting("3D2AGW"));
        assert!(!is_interesting("W1AW"));
        assert!(!is_interesting("K1SM"));
        assert!(!is_interesting("VE3ABC"));
    }
}
