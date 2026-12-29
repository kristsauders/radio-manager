//! Pure, dependency-light domain logic for ft8d.
//!
//! Nothing here touches the radio, audio, processes, or the filesystem, so
//! every rule (band windows, dwell scoring, jt9 parsing, interesting-call
//! detection) is unit-tested without hardware. The daemon crate wires these
//! rules to rigctld / arecord / sox / jt9 and SQLite.

pub mod adif;
pub mod band;
pub mod config;
pub mod decode;
pub mod encode;
pub mod station;
pub mod tx;

pub use adif::{novelty_for, normalize_call, normalize_grid, parse_adif, Novelty, WorkedQso, WorkedSet};
pub use band::{Band, BandScore, RotationPolicy, BANDS, choose_band, in_window};
pub use config::Config;
pub use decode::{distance_km, grid_of, grid_to_latlon, Decode, first_call, parse_jt9_output};
pub use encode::{encode_ft8, ft8_tones, ft8_wave, message_tones, pack77, EncodeError};
pub use station::{interesting_prefix, is_interesting, location_of, prefix_of, why_interesting};
pub use tx::{AbortReason, Action, AttemptBudget, Incoming, MsgKind, SlotOffsets, TxMachine, TxState, pick_offset};
