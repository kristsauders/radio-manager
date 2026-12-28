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

/// Best-effort prefix -> place. Longest matching prefix wins, so
/// `3D2` beats `3`. This is a coarse, prefix-only estimate: portable
/// suffixes (`/P`, `/M`, ...) and special-event calls can mislead it.
/// North-American prefixes are included so *every* call gets a location,
/// not just interesting ones.
const PREFIX_PLACES: &[(&str, &str)] = &[
    // Rare / interesting prefixes
    ("3D2", "Fiji"), ("8P", "Barbados"), ("VP", "Caribbean"), ("4J", "Azerbaijan"),
    ("5B", "Cyprus"), ("5Z", "Kenya"), ("9J", "Zambia"), ("C6", "Bahamas"),
    ("HC", "Ecuador"), ("KG", "Guam"), ("TN", "Tunisia"), ("TU", "Turkey"),
    ("V5", "Libya"), ("6Y", "Jamaica"), ("DU", "Philippines"), ("OD", "Lebanon"),
    ("4X", "Israel"), ("9H", "Malta"), ("A7", "Qatar"), ("CN", "Morocco"),
    ("EA", "Spain"), ("HK", "Colombia"), ("JA", "Japan"), ("VK", "Australia"),
    ("ZL", "New Zealand"), ("ZS", "South Africa"), ("PY", "Brazil"), ("LU", "Argentina"),
    ("XE", "Mexico"), ("F", "France"), ("G", "England"), ("I", "Italy"),
    ("DL", "Germany"), ("PA", "Netherlands"), ("CT", "Portugal"), ("HB", "Switzerland"),
    ("OE", "Austria"), ("IK", "Italy"), ("ON", "Belgium"), ("SM", "Sweden"),
    ("LA", "Norway"), ("OH", "Finland"), ("OK", "Czechia"), ("OM", "Slovakia"),
    ("OZ", "Denmark"), ("SV", "Greece"), ("TA", "Turkey"), ("TF", "Iceland"),
    ("TM", "France"), ("UR", "Ukraine"), ("RA", "Russia"), ("YL", "Latvia"),
    ("P", "Argentina"),
    // North America (local for this station, but still located)
    ("K", "USA"), ("W", "USA"), ("N", "USA"), ("AA", "USA"), ("AB", "USA"),
    ("AC", "USA"), ("AD", "USA"), ("AE", "USA"), ("AF", "USA"), ("AG", "USA"),
    ("AH", "USA"), ("AI", "USA"), ("AJ", "USA"), ("AK", "USA"), ("AL", "USA"),
    ("VE", "Canada"), ("VY", "Canada"), ("CY", "Canada"),
];

/// Place implied by the callsign prefix, if known. Prefix-only estimate.
pub fn location_of(call: &str) -> Option<&'static str> {
    PREFIX_PLACES
        .iter()
        .filter(|(p, _)| call.starts_with(p))
        .max_by_key(|(p, _)| p.len())
        .map(|(_, place)| *place)
}

/// Why a call is flagged interesting, or `None` if it is not.
/// North-American prefixes (N/AA-AL, K/W, VE/VY) are local, not interesting.
pub fn why_interesting(call: &str) -> Option<&'static str> {
    if call.starts_with("VE") || call.starts_with("VY") || call.starts_with('N') || call.starts_with('W') {
        return None;
    }
    if call.starts_with('K') || (call.starts_with('A') && call.len() >= 2 && ('A'..='L').contains(&(call.as_bytes()[1] as char))) {
        return None;
    }
    let matched = INTERESTING_PREFIXES
        .iter()
        .filter(|p| call.starts_with(**p))
        .max_by_key(|p| p.len())?;
    let place = location_of(call).unwrap_or("outside North America");
    // Leak-free: caller only needs a &'static str; build from a fixed
    // template via a small static cache is overkill, so return the
    // matched prefix's place and let callers compose the sentence.
    let _ = matched;
    Some(place)
}

/// The matched interesting prefix itself (e.g. `"SV"` for `SV2DGH`).
pub fn interesting_prefix(call: &str) -> Option<&str> {
    if why_interesting(call).is_none() {
        return None;
    }
    INTERESTING_PREFIXES
        .iter()
        .filter(|p| call.starts_with(**p))
        .max_by_key(|p| p.len())
        .copied()
}

/// North-American local prefixes (N/AA-AL, K/W, VE/VY) are deprioritised;
/// everything else in the interesting set is flagged.
pub fn is_interesting(call: &str) -> bool {
    why_interesting(call).is_some()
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

    #[test]
    fn locations_use_longest_prefix() {
        assert_eq!(location_of("SV2DGH"), Some("Greece"));
        assert_eq!(location_of("3D2AGW"), Some("Fiji"));
        assert_eq!(location_of("W1AW"), Some("USA"));
        assert_eq!(location_of("VE3ABC"), Some("Canada"));
        assert_eq!(location_of("ZZ9ZZZ"), None);
    }

    #[test]
    fn interesting_reason_names_prefix_and_place() {
        assert_eq!(interesting_prefix("SV2DGH"), Some("SV"));
        assert_eq!(why_interesting("SV2DGH"), Some("Greece"));
        assert_eq!(interesting_prefix("W1AW"), None);
        assert_eq!(why_interesting("K1SM"), None);
    }
}
