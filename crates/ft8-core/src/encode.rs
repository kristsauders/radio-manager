//! Pure-Rust FT8 encoder: standard messages only (see `docs/TX-SPEC.md` §2).
//!
//! Implements the WSJT-X algorithm from scratch: 77-bit packing of a
//! two-callsign message with an optional grid / report / RRR / RR73 / 73,
//! CRC-14, LDPC(174,91) systematic encoding, Costas + Gray-coded tone map,
//! and Gaussian-pulse (BT = 2.0) GFSK waveform at 1200 baud. No I/O, no
//! dependencies. Only callsigns, grids, and report forms the TX state
//! machine actually sends are accepted; anything else is an error, never a
//! guessed frame. The LDPC generator table is the WSJT-X published table
//! (data, `ft8_generator.txt`), read at compile time.
//!
//! Proven by unit tests here and by a `jt9 -8 -M` round-trip: encode a
//! message, resample if needed, decode, and require the text back.

use std::fmt;

/// Why a message cannot be encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// Not a standard two-callsign form (see module docs).
    BadMessage,
    /// A callsign is not a plain 3-6 character standard callsign.
    BadCall,
    /// Third/fourth field is not a valid 4-character grid square.
    BadGrid,
    /// Report is not a signed integer in -50..=99.
    BadReport,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::BadMessage => write!(f, "not a standard FT8 message"),
            EncodeError::BadCall => write!(f, "invalid callsign"),
            EncodeError::BadGrid => write!(f, "invalid grid square"),
            EncodeError::BadReport => write!(f, "invalid report"),
        }
    }
}

impl std::error::Error for EncodeError {}

const NTOKENS: i64 = 2_063_592;
const MAX22: i64 = 4_194_304;
const MAXGRID4: i64 = 32_400;

const COSTAS: [i32; 7] = [3, 1, 4, 0, 6, 5, 2];
const GRAY: [i32; 8] = [0, 1, 3, 2, 5, 6, 4, 7];

// ---------------------------------------------------------------- packing

fn digit(alphabet: &[u8], c: u8) -> Option<i64> {
    // 0-based position in the alphabet (WSJT-X `index(...) - 1` with 1-based index).
    alphabet.iter().position(|&x| x == c).map(|i| i as i64)
}

/// Validate a plain callsign (no `/` suffix, no brackets) and return its
/// 6-character blank-padded form, following WSJT-X `chkcall`'s plain-call
/// rules: first char a letter (not `Q` unless `QU1RK`), a digit area at
/// position 2 or 3, then 1-3 letters.
fn base_call(call: &str) -> Result<[u8; 6], EncodeError> {
    let b = call.as_bytes();
    if !(3..=6).contains(&b.len()) || !b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return Err(EncodeError::BadCall);
    }
    if !b[0].is_ascii_alphabetic() || (b[0] == b'Q' && b != b"QU1RK") {
        return Err(EncodeError::BadCall);
    }
    let i1 = if b.len() > 2 && b[2].is_ascii_digit() {
        3
    } else if b.len() > 1 && b[1].is_ascii_digit() {
        2
    } else {
        return Err(EncodeError::BadCall);
    };
    if i1 >= b.len() {
        return Err(EncodeError::BadCall);
    }
    let suffix = &b[i1..];
    if !(1..=3).contains(&suffix.len()) || !suffix.iter().all(|c| c.is_ascii_alphabetic()) {
        return Err(EncodeError::BadCall);
    }
    let mut out = [b' '; 6];
    out[..b.len()].copy_from_slice(b);
    Ok(out)
}

/// `pack28` for a standard callsign, following WSJT-X `packjt77.f90`.
fn pack28(call: &str) -> Result<i64, EncodeError> {
    let bc = base_call(call)?;
    // Area: last digit at or after position 2 (1-based), falling back to
    // the start when the call has no digit there; standard calls always do.
    let n = bc.iter().rposition(|&c| c != b' ').map_or(0, |i| i + 1);
    let mut iarea = n;
    while iarea >= 2 && !bc[iarea - 1].is_ascii_digit() {
        iarea -= 1;
    }
    if !(2..=3).contains(&iarea) {
        return Err(EncodeError::BadCall);
    }
    let callsign = if iarea == 2 {
        let mut s = [b' '; 6];
        s[1..].copy_from_slice(&bc[..5]);
        s
    } else {
        bc
    };
    const A1: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const A2: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const A3: &[u8] = b"0123456789";
    const A4: &[u8] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let i1 = digit(A1, callsign[0]).ok_or(EncodeError::BadCall)?;
    let i2 = digit(A2, callsign[1]).ok_or(EncodeError::BadCall)?;
    let i3 = digit(A3, callsign[2]).ok_or(EncodeError::BadCall)?;
    let i4 = digit(A4, callsign[3]).ok_or(EncodeError::BadCall)?;
    let i5 = digit(A4, callsign[4]).ok_or(EncodeError::BadCall)?;
    let i6 = digit(A4, callsign[5]).ok_or(EncodeError::BadCall)?;
    Ok(36 * 10 * 27 * 27 * 27 * i1 + 10 * 27 * 27 * 27 * i2 + 27 * 27 * 27 * i3 + 27 * 27 * i4
        + 27 * i5
        + i6
        + NTOKENS
        + MAX22)
}

fn is_grid4(g: &[u8]) -> bool {
    g.len() == 4 && (b'A'..=b'R').contains(&g[0]) && (b'A'..=b'R').contains(&g[1]) && g[2].is_ascii_digit() && g[3].is_ascii_digit()
}

fn grid4_value(g: &[u8]) -> i64 {
    i64::from(g[0] - b'A') * 18 * 10 * 10 + i64::from(g[1] - b'A') * 10 * 10 + i64::from(g[2] - b'0') * 10 + i64::from(g[3] - b'0')
}

fn parse_report(field: &str) -> Result<i64, EncodeError> {
    let v: i32 = field.parse().map_err(|_| EncodeError::BadReport)?;
    if !(-50..=99).contains(&v) {
        return Err(EncodeError::BadReport);
    }
    let mut v = i64::from(v);
    if (-50..=-31).contains(&v) {
        v += 101;
    }
    Ok(v + 35)
}

struct Bits(Vec<u8>);
impl Bits {
    fn new() -> Self {
        Bits(Vec::with_capacity(77))
    }
    fn b(&mut self, v: i64, w: u32) {
        debug_assert!(v >= 0 && v < (1i64 << w), "field {v} overflows {w} bits");
        for k in (0..w).rev() {
            self.0.push(((v >> k) & 1) as u8);
        }
    }
    fn done(self) -> [u8; 77] {
        self.0.try_into().expect("pack77 writes exactly 77 bits")
    }
}

/// Pack a standard message into its 77 message bits.
///
/// Accepted forms (calls plain, uppercase):
/// `A B`, `A B GRID`, `A B R GRID`, `A B +NN` / `A B -NN`,
/// `A B R+NN` / `A B R-NN`, `A B RRR`, `A B RR73`, `A B 73`.
pub fn pack77(msg: &str) -> Result<[u8; 77], EncodeError> {
    let words: Vec<&str> = msg.split_whitespace().collect();
    if !(2..=4).contains(&words.len()) {
        return Err(EncodeError::BadMessage);
    }
    let n28a = pack28(words[0])?;
    let n28b = pack28(words[1])?;
    let (ir, igrid4, i3) = match words.len() {
        2 => (0i64, MAXGRID4 + 1, 1i64),
        3 => {
            let last = words[2].as_bytes();
            if is_grid4(last) {
                (0, grid4_value(last), 1)
            } else if words[2].starts_with('+') || words[2].starts_with('-') {
                (0, MAXGRID4 + parse_report(words[2])?, 1)
            } else if words[2].starts_with("R+") || words[2].starts_with("R-") {
                (1, MAXGRID4 + parse_report(&words[2][1..])?, 1)
            } else if words[2] == "RRR" {
                (0, MAXGRID4 + 2, 1)
            } else if words[2] == "RR73" {
                (0, MAXGRID4 + 3, 1)
            } else if words[2] == "73" {
                (0, MAXGRID4 + 4, 1)
            } else {
                return Err(EncodeError::BadMessage);
            }
        }
        _ => {
            // 4 words: only `A B R GRID`.
            if words[2] != "R" || !is_grid4(words[3].as_bytes()) {
                return Err(EncodeError::BadMessage);
            }
            (1, grid4_value(words[3].as_bytes()), 1)
        }
    };
    let mut c = Bits::new();
    c.b(n28a, 28);
    c.b(0, 1);
    c.b(n28b, 28);
    c.b(0, 1);
    c.b(ir, 1);
    c.b(igrid4, 15);
    c.b(i3, 3);
    Ok(c.done())
}

// ------------------------------------------------------- CRC-14 + LDPC(174,91)

fn parse_generator() -> [u128; 83] {
    let mut rows = [0u128; 83];
    for (r, line) in include_str!("ft8_generator.txt").lines().enumerate() {
        let hex = line.trim();
        assert_eq!(hex.len(), 23, "generator row must be 23 hex digits");
        let mut v: u128 = 0;
        for c in hex.bytes() {
            let d = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => panic!("generator row holds a non-hex digit"),
            };
            v = (v << 4) | d as u128;
        }
        rows[r] = v >> 1;
    }
    rows
}
static GENERATOR: std::sync::OnceLock<[u128; 83]> = std::sync::OnceLock::new();
fn generator() -> &'static [u128; 83] {
    GENERATOR.get_or_init(parse_generator)
}

fn crc14(msg: &[u8; 77]) -> u16 {
    let mut rem: u16 = 0;
    for bit in msg.iter().map(|&b| u16::from(b)).chain(std::iter::repeat_n(0u16, 19)) {
        let top = (rem >> 13) & 1;
        rem = ((rem << 1) | bit) & 0x3FFF;
        if top == 1 {
            rem ^= 0x2757;
        }
    }
    rem
}

fn codeword(msg: &[u8; 77]) -> [u8; 174] {
    let crc = crc14(msg);
    let mut cw = [0u8; 174];
    cw[..77].copy_from_slice(msg);
    for k in 0..14 {
        cw[77 + k] = ((crc >> (13 - k)) & 1) as u8;
    }
    let m = cw[..91].iter().fold(0u128, |v, &b| (v << 1) | u128::from(b));
    for (i, row) in generator().iter().enumerate() {
        cw[91 + i] = ((row & m).count_ones() & 1) as u8;
    }
    cw
}

/// The 79 FT8 tones for a packed message: three Costas arrays plus
/// 58 Gray-coded 3-bit symbols from the codeword.
pub fn ft8_tones(msg: &[u8; 77]) -> [i32; 79] {
    let cw = codeword(msg);
    let mut itone = [0i32; 79];
    itone[..7].copy_from_slice(&COSTAS);
    itone[36..43].copy_from_slice(&COSTAS);
    itone[72..].copy_from_slice(&COSTAS);
    for j in 0..58 {
        let k = if j < 29 { 7 + j } else { 14 + j };
        let b = &cw[3 * j..3 * j + 3];
        itone[k] = GRAY[usize::from(b[0] * 4 + b[1] * 2 + b[2])];
    }
    itone
}

/// Convenience: pack then map to tones.
pub fn message_tones(msg: &str) -> Result<[i32; 79], EncodeError> {
    Ok(ft8_tones(&pack77(msg)?))
}

// ---------------------------------------------------------------- waveform

fn erf_approx(x: f32) -> f32 {
    // Abramowitz & Stegun 7.1.26, |error| <= 1.5e-7: plenty for a GMSK pulse
    // (jt9's decoder is far less precise than this).
    let sign = x.signum();
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let poly = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    sign * (1.0 - poly * (-x * x).exp())
}

fn gfsk_pulse(bt: f32, t: f32) -> f32 {
    const C: f32 = 5.3364463; // pi * sqrt(2 / ln 2), as folded in WSJT-X
    0.5 * (erf_approx((t + 0.5) * C * bt) - erf_approx((t - 0.5) * C * bt))
}

fn ramp(i: usize, n: usize, rising: bool) -> f32 {
    let c = (std::f32::consts::TAU * i as f32 / (2.0 * n as f32)).cos();
    if rising { 1.0 - c } else { 1.0 + c }
}

/// GFSK waveform for `itone` at `fsample` Hz, tone spacing `fsample / nsps`
/// with `nsps = fsample / 1200` samples per symbol. Output length is
/// `itone.len() * nsps` f32 samples in [-1, 1].
pub fn ft8_wave(itone: &[i32], fsample: f32, f0: f32) -> Vec<f32> {
    // One symbol is 160 ms: 1920 samples at 12 kHz, 7680 at 48 kHz.
    let nsps = (fsample * 0.16).round() as usize;
    let nsym = itone.len();
    if nsym == 0 {
        return Vec::new();
    }
    let nwave = nsym * nsps;
    let pulse: Vec<f32> = (1..=3 * nsps).map(|i| gfsk_pulse(2.0, (i as f32 - 1.5 * nsps as f32) / nsps as f32)).collect();
    let dphi_peak = std::f32::consts::TAU / nsps as f32;
    let mut dphi = vec![0f32; (nsym + 2) * nsps];
    for (j, &tone) in itone.iter().enumerate() {
        let ib = j * nsps;
        for (d, &p) in dphi[ib..ib + 3 * nsps].iter_mut().zip(&pulse) {
            *d += dphi_peak * p * tone as f32;
        }
    }
    let first = dphi_peak * itone[0] as f32;
    for (d, &p) in dphi[..2 * nsps].iter_mut().zip(&pulse[nsps..]) {
        *d += first * p;
    }
    let last = dphi_peak * itone[nsym - 1] as f32;
    for (d, &p) in dphi[nsym * nsps..].iter_mut().zip(&pulse[..2 * nsps]) {
        *d += last * p;
    }
    let shift = std::f32::consts::TAU * f0 / fsample;
    for d in &mut dphi {
        *d += shift;
    }
    let mut wave = vec![0f32; nwave];
    let mut phi = 0f32;
    for (k, s) in wave.iter_mut().enumerate() {
        *s = phi.sin();
        phi = (phi + dphi[nsps + k]) % std::f32::consts::TAU;
    }
    let nramp = (nsps as f32 / 8.0).round() as usize;
    for (i, s) in wave[..nramp].iter_mut().enumerate() {
        *s = *s * ramp(i, nramp, true) / 2.0;
    }
    let k1 = nwave - nramp;
    for (i, s) in wave[k1..].iter_mut().enumerate() {
        *s = *s * ramp(i, nramp, false) / 2.0;
    }
    wave
}

/// Encode `msg` to 16-bit mono PCM at `fsample` Hz (12_000 or 48_000 in
/// practice), peak-scaled to 0.9 of full scale. The frame is one 15 s slot
/// of audio: 12.64 s of signal at the start, padded with silence to the
/// full slot (`15.0 * fsample` samples).
pub fn encode_ft8(msg: &str, fsample: f32, f0: f32) -> Result<Vec<i16>, EncodeError> {
    let tones = message_tones(msg)?;
    let wave = ft8_wave(&tones, fsample, f0);
    let slot = (15.0 * fsample).round() as usize;
    let mut out = vec![0i16; slot];
    for (i, &s) in wave.iter().enumerate().take(slot) {
        out[i] = (s * 0.9 * 32767.0).clamp(-32768.0, 32767.0) as i16;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_first_and_last_rows() {
        assert_eq!(generator()[0], 0x8329ce11bf31eaf509f27fc >> 1);
        assert_eq!(generator()[82], 0x608cc857594bfbb55d69600 >> 1);
    }

    #[test]
    fn pack_standard_forms_have_77_bits() {
        for msg in [
            "K2AKA W9XYZ FN31",
            "K2AKA W9XYZ R FN31",
            "K2AKA W9XYZ -10",
            "K2AKA W9XYZ R-10",
            "K2AKA W9XYZ R+07",
            "K2AKA W9XYZ RRR",
            "K2AKA W9XYZ RR73",
            "K2AKA W9XYZ 73",
            "K2AKA W9XYZ",
            "KE2IPN JA1ABC FN31",
            "K2AKA W9XYZ -30",
            "K2AKA W9XYZ +30",
        ] {
            assert_eq!(pack77(msg).unwrap().len(), 77, "{msg}");
        }
    }

    #[test]
    fn pack_rejects_non_standard() {
        for msg in ["CQ K2AKA FN31", "K2AKA W9XYZ FN31AB", "K2AKA W9XYZ 5NN", "K2AKA W9XYZ R", "K2AKA", "", "K2AKA W9XYZ FN31 EXTRA EXTRA", "K2AKA W9XYZ +99x"] {
            assert!(pack77(msg).is_err(), "{msg:?} must be rejected");
        }
        assert!(pack77("K2AKA W9XYZ +100").is_err());
        assert!(pack77("K2AKA W9XYZ -51").is_err());
        assert!(pack77("K2AKA W9XYZ ZZ99").is_err());
    }

    #[test]
    fn tones_sync_arrays_present() {
        let tones = message_tones("K2AKA W9XYZ FN31").unwrap();
        assert_eq!(&tones[..7], &COSTAS);
        assert_eq!(&tones[36..43], &COSTAS);
        assert_eq!(&tones[72..], &COSTAS);
        assert!(tones.iter().all(|&t| (0..=7).contains(&t)));
    }

    #[test]
    fn waveform_lengths_and_bounds() {
        let tones = message_tones("K2AKA W9XYZ FN31").unwrap();
        let w12 = ft8_wave(&tones, 12_000.0, 1500.0);
        assert_eq!(w12.len(), 79 * 1920);
        let w48 = ft8_wave(&tones, 48_000.0, 1500.0);
        assert_eq!(w48.len(), 79 * 7680);
        assert!(w12.iter().all(|&s| s.is_finite() && s.abs() <= 1.0));
        // First sample is zero phase (sin 0) and the ramp starts at ~0.
        assert_eq!(w12[0], 0.0);
        assert!(w12[..10].iter().all(|&s| s.abs() < 0.01));
        let pcm12 = encode_ft8("K2AKA W9XYZ FN31", 12_000.0, 1500.0).unwrap();
        assert_eq!(pcm12.len(), 180_000);
        assert!(pcm12[..151_680].iter().any(|&s| s.abs() > 29_000));
        assert!(pcm12[151_680..].iter().all(|&s| s == 0));
        let pcm48 = encode_ft8("K2AKA W9XYZ FN31", 48_000.0, 1500.0).unwrap();
        assert_eq!(pcm48.len(), 720_000);
        assert_eq!(pcm48.len() - 79 * 7680, 113_280);
    }

    #[test]
    fn encode_is_deterministic() {
        assert_eq!(encode_ft8("K2AKA W9XYZ R-10", 12_000.0, 1500.0).unwrap(), encode_ft8("K2AKA W9XYZ R-10", 12_000.0, 1500.0).unwrap());
        assert_ne!(encode_ft8("K2AKA W9XYZ FN31", 12_000.0, 1500.0).unwrap(), encode_ft8("K2AKA W9XYZ FN32", 12_000.0, 1500.0).unwrap());
    }
}
