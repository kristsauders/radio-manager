//! Pure FT8 transmit / QSO state machine (dry-run only, no I/O).
//!
//! Implements `docs/TX-SPEC.md` sections 2, 4 and 9 as far as can be
//! proven without RF: one QSO at a time, respond-only, retry with a
//! one-slot gap, missed-step recovery, early-`73` abort, and open
//! TX-frequency selection from the last 3 decoded slots. The daemon
//! (later step) only feeds decoded slots in and plays out the
//! returned [`Action`]; nothing here touches radio, audio or disk.

use crate::encode::pack77;
use std::collections::VecDeque;

pub const MAX_TX_PER_STATE: u32 = 3; // 1 initial + 2 retries
pub const OFFSET_MIN_HZ: u32 = 500;
pub const OFFSET_MAX_HZ: u32 = 2500;
pub const OFFSET_STEP_HZ: u32 = 6;
/// Preferred offset: middle of the 1500-2500 Hz calling region.
pub const OFFSET_PREFERRED_HZ: u32 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgKind {
    Grid,
    Report(i8),
    Rr73,
    SeventyThree,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub sender: String,
    /// True when the message is addressed to one of our callsigns.
    pub addressed_to_us: bool,
    pub kind: MsgKind,
    /// jt9 SNR of this decode, used as our report when it is a
    /// clean decode of the target. `None` for garbled decodes.
    pub snr: Option<i8>,
    /// True for garbled/partial decodes (`<...>` fields, bad report).
    pub garbled: bool,
    /// The sender's grid square from this decode, if any.
    pub grid: Option<String>,
    /// True for a CQ call (first token `CQ`); sender is the CQ caller.
    pub is_cq: bool,
}

impl Incoming {
    pub fn clean(sender: &str, addressed_to_us: bool, kind: MsgKind, snr: Option<i8>) -> Self {
        Self { sender: sender.to_ascii_uppercase(), addressed_to_us, kind, snr, garbled: false, grid: None, is_cq: false }
    }
    pub fn garbled(sender: &str) -> Self {
        Self { sender: sender.to_ascii_uppercase(), addressed_to_us: false, kind: MsgKind::Other, snr: None, garbled: true, grid: None, is_cq: false }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxState {
    Idle,
    Call,
    Report,
    Rr73,
    Done,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    NoReply,
    Early73,
    EncodeError,
    StopTx,
    QsoTooLong,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Transmit this exact message in the upcoming slot.
    Transmit(String),
    /// Stay listening this slot (includes the one-slot retry gap).
    Wait,
    /// QSO finished cleanly; candidate log record may be written.
    Complete,
    Abort(AbortReason),
}

pub const MAX_QSO_SLOTS: u32 = 12;

#[derive(Debug, Clone)]
pub struct TxMachine {
    state: TxState,
    my_call: String,
    my_grid: String,
    target: String,
    /// Last clean SNR of the target, for our report.
    target_snr: Option<i8>,
    /// Transmissions sent in the current state.
    tx_count: u32,
    /// Slots elapsed since the last transmission in this state.
    /// 0 = transmitted this slot, 1 = reply window, >=2 = may retry.
    since_tx: u32,
    slots: u32,
    abort_reason: Option<AbortReason>,
    /// True only when we have actually sent `73` in DONE. A `73`
    /// received in REPORT ends the QSO without us sending one, and
    /// must not be resent (spec §2: a station that sends `73` ends
    /// the QSO; do not send anything more).
    done_sent_73: bool,
}

impl TxMachine {
    pub fn new(my_call: &str, my_grid: &str) -> Self {
        Self {
            state: TxState::Idle,
            my_call: my_call.to_ascii_uppercase(),
            my_grid: my_grid.to_ascii_uppercase(),
            target: String::new(),
            target_snr: None,
            tx_count: 0,
            since_tx: 0,
            slots: 0,
            abort_reason: None,
            done_sent_73: false,
        }
    }

    /// Return to Idle after a Complete/Abort so a new attempt can
    /// start. The daemon must call this exactly once per finished
    /// QSO; `start` refuses to run from Done/Aborted on purpose.
    pub fn reset(&mut self) {
        self.state = TxState::Idle;
        self.target.clear();
        self.target_snr = None;
        self.tx_count = 0;
        self.since_tx = 0;
        self.slots = 0;
        self.abort_reason = None;
        self.done_sent_73 = false;
    }

    pub fn state(&self) -> TxState { self.state }
    pub fn target(&self) -> &str { &self.target }
    pub fn my_call(&self) -> &str { &self.my_call }
    pub fn my_grid(&self) -> &str { &self.my_grid }
    pub fn target_snr(&self) -> Option<i8> { self.target_snr }

    /// Enter CALL for `target`. Caller must have checked novelty,
    /// suppression and the hourly cap. Returns the first message.
    pub fn start(&mut self, target: &str, target_snr: Option<i8>) -> Action {
        if self.state != TxState::Idle {
            return Action::Wait;
        }
        self.target = target.to_ascii_uppercase();
        self.target_snr = target_snr;
        self.state = TxState::Call;
        self.tx_count = 0;
        self.since_tx = 0;
        self.slots = 0;
        self.abort_reason = None;
        self.done_sent_73 = false;
        self.transmit(&format!("{} {} {}", self.my_call, self.target, self.my_grid))
    }

    pub fn stop_tx(&mut self) -> Action {
        if self.state == TxState::Idle { return Action::Wait; }
        self.abort(AbortReason::StopTx)
    }

    fn abort(&mut self, reason: AbortReason) -> Action {
        self.state = TxState::Aborted;
        self.abort_reason = Some(reason);
        Action::Abort(reason)
    }

    fn transmit(&mut self, msg: &str) -> Action {
        if pack77(msg).is_err() {
            return self.abort(AbortReason::EncodeError);
        }
        self.tx_count += 1;
        self.since_tx = 0;
        Action::Transmit(msg.to_string())
    }

    /// Feed one completed RX slot's decodes. Returns what to do
    /// for the next slot. Decodes from the TX slot itself never
    /// exist (we were transmitting), so callers feed RX slots only.
    pub fn on_slot(&mut self, decodes: &[Incoming]) -> Action {
        if self.state == TxState::Idle || self.state == TxState::Aborted {
            return Action::Wait;
        }
        self.slots += 1;
        self.since_tx += 1;
        if self.slots > MAX_QSO_SLOTS {
            return self.abort(AbortReason::QsoTooLong);
        }
        // Track the target's last clean SNR for our report.
        for d in decodes {
            if !d.garbled && d.sender == self.target {
                if let Some(s) = d.snr { self.target_snr = Some(s.clamp(-30, 30)); }
            }
        }
        // First matching, non-garbled, addressed reply wins; dedup
        // by construction (single pass, first occurrence only).
        let reply = decodes.iter().find(|d| {
            !d.garbled && d.sender == self.target && d.addressed_to_us
        });
        match self.state {
            TxState::Call => match reply.map(|d| d.kind) {
                Some(MsgKind::Grid) | Some(MsgKind::Report(_)) => {
                    self.state = TxState::Report;
                    self.tx_count = 0;
                    self.since_tx = 0;
                    let r = self.target_snr.unwrap_or(0);
                    self.transmit(&format!("{} {} R{:+03}", self.my_call, self.target, r))
                }
                Some(MsgKind::SeventyThree) => self.abort(AbortReason::Early73),
                // They already sent RR73, so they decoded a report
                // we never got to send (missed step): advance, do
                // not retry the grid (spec §4).
                Some(MsgKind::Rr73) => {
                    self.state = TxState::Rr73;
                    self.tx_count = 0;
                    self.since_tx = 0;
                    self.transmit(&format!("{} {} RR73", self.my_call, self.target))
                }
                _ => self.maybe_retry_msg(format!("{} {} {}", self.my_call, self.target, self.my_grid)),
            },
            TxState::Report => match reply.map(|d| d.kind) {
                Some(MsgKind::Rr73) => {
                    self.state = TxState::Rr73;
                    self.tx_count = 0;
                    self.since_tx = 0;
                    self.transmit(&format!("{} {} RR73", self.my_call, self.target))
                }
                Some(MsgKind::SeventyThree) => {
                    // They think it is done; do not send anything more.
                    self.state = TxState::Done;
                    self.done_sent_73 = false;
                    Action::Complete
                }
                _ => {
                    let r = self.target_snr.unwrap_or(0);
                    self.maybe_retry_msg(format!("{} {} R{:+03}", self.my_call, self.target, r))
                }
            },
            TxState::Rr73 => match reply.map(|d| d.kind) {
                Some(MsgKind::SeventyThree) => {
                    self.state = TxState::Done;
                    self.tx_count = 0;
                    self.since_tx = 0;
                    self.done_sent_73 = true;
                    self.transmit(&format!("{} {} 73", self.my_call, self.target))
                }
                // Missed-step recovery: they resent a report/RR73,
                // so they missed our RR73. Resend it, stay put.
                Some(MsgKind::Grid) | Some(MsgKind::Report(_)) | Some(MsgKind::Rr73) => {
                    // Reply slot already elapsed, so this resend goes
                    // out in the N+2 slot; only the retry budget gates it.
                    if self.tx_count >= MAX_TX_PER_STATE {
                        return self.abort(AbortReason::NoReply);
                    }
                    self.transmit(&format!("{} {} RR73", self.my_call, self.target))
                }
                _ => self.maybe_retry_msg(format!("{} {} RR73", self.my_call, self.target)),
            },
            TxState::Done => {
                // Missed-step recovery (spec §2): if we sent 73 and
                // they resend a report/RR73, they missed it; resend
                // 73 within the retry budget and stay in Done. A
                // late 73, or a QSO they ended first, is ignored.
                if self.done_sent_73 {
                    if matches!(reply.map(|d| d.kind), Some(MsgKind::Grid) | Some(MsgKind::Report(_)) | Some(MsgKind::Rr73)) {
                        if self.tx_count >= MAX_TX_PER_STATE {
                            self.state = TxState::Idle;
                            return Action::Complete;
                        }
                        return self.transmit(&format!("{} {} 73", self.my_call, self.target));
                    }
                }
                self.state = TxState::Idle;
                Action::Complete
            }
            TxState::Idle | TxState::Aborted => Action::Wait,
        }
    }

    /// Retry current state's message only after the one-slot gap
    /// (since_tx >= 2: TX slot, reply slot, then retry). After
    /// MAX_TX_PER_STATE transmissions with no advance, abort.
    fn maybe_retry_msg(&mut self, msg: String) -> Action {
        if self.since_tx < 2 {
            return Action::Wait;
        }
        if self.tx_count >= MAX_TX_PER_STATE {
            return self.abort(AbortReason::NoReply);
        }
        self.transmit(&msg)
    }
}

/// One completed RX slot: (callsign, offset Hz) pairs.
pub type SlotOffsets = Vec<(String, u32)>;

/// Choose a quiet TX offset from the last 3 completed RX slots
/// (oldest first). Never uses the target's own offset, never
/// within 50 Hz of any decode in those slots, never within 100 Hz
/// of a decode in the most recent slot. Prefers OFFSET_PREFERRED_HZ.
pub fn pick_offset(last3: &[SlotOffsets], target: &str) -> Option<u32> {
    let mut candidates: Vec<u32> = (OFFSET_MIN_HZ..=OFFSET_MAX_HZ)
        .step_by(OFFSET_STEP_HZ as usize)
        .filter(|&o| {
            let mut ok = true;
            for (si, slot) in last3.iter().enumerate() {
                for (_call, off) in slot {
                    // Any decode (including the target's) excludes +-50 Hz.
                    // The target parameter is kept for API clarity only.
                    let _ = target;
                    if (o as i64 - *off as i64).unsigned_abs() <= 50 {
                        ok = false;
                    }
                    if si + 1 == last3.len() && (o as i64 - *off as i64).unsigned_abs() <= 100 {
                        ok = false;
                    }
                }
            }
            ok
        })
        .collect();
    if candidates.is_empty() { return None; }
    candidates.sort_by_key(|o| (o.abs_diff(OFFSET_PREFERRED_HZ), *o));
    candidates.first().copied()
}

/// Rolling hourly attempt budget. An attempt is entering CALL;
/// retries are part of the same attempt.
#[derive(Debug, Clone)]
pub struct AttemptBudget {
    cap: usize,
    times: VecDeque<u64>,
}

impl AttemptBudget {
    pub fn new(cap: usize) -> Self { Self { cap, times: VecDeque::new() } }
    pub fn try_record(&mut self, now: u64) -> bool {
        while self.times.front().is_some_and(|&t| now.saturating_sub(t) >= 3600) {
            self.times.pop_front();
        }
        if self.times.len() >= self.cap { return false; }
        self.times.push_back(now);
        true
    }
    pub fn remaining(&self) -> usize { self.cap.saturating_sub(self.times.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inc(sender: &str, kind: MsgKind, snr: Option<i8>) -> Incoming {
        Incoming::clean(sender, true, kind, snr)
    }
    fn empty() -> Vec<Incoming> { Vec::new() }

    #[test]
    fn happy_path() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        assert_eq!(m.start("W9XYZ", Some(-12)), Action::Transmit("K2AKA W9XYZ FN31".into()));
        // reply slot: target sends grid, report is our SNR (-12)
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::Grid, Some(-12))]), Action::Transmit("K2AKA W9XYZ R-12".into()));
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::Rr73, None)]), Action::Transmit("K2AKA W9XYZ RR73".into()));
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::SeventyThree, None)]), Action::Transmit("K2AKA W9XYZ 73".into()));
        assert_eq!(m.on_slot(&empty()), Action::Complete);
    }

    #[test]
    fn report_accepted_in_call_and_uses_latest_snr() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-9));
        // They answer with a bare report instead of a grid.
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::Report(-9), Some(-7))]), Action::Transmit("K2AKA W9XYZ R-07".into()));
    }

    #[test]
    fn no_reply_retries_with_gap_then_aborts() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        assert!(matches!(m.start("W9XYZ", Some(-10)), Action::Transmit(_)));
        assert_eq!(m.on_slot(&empty()), Action::Wait);      // reply window
        assert_eq!(m.on_slot(&empty()), Action::Transmit("K2AKA W9XYZ FN31".into())); // retry 1
        assert_eq!(m.on_slot(&empty()), Action::Wait);
        assert_eq!(m.on_slot(&empty()), Action::Transmit("K2AKA W9XYZ FN31".into())); // retry 2
        assert_eq!(m.on_slot(&empty()), Action::Wait);
        assert_eq!(m.on_slot(&empty()), Action::Abort(AbortReason::NoReply));
        assert_eq!(m.state(), TxState::Aborted);
    }

    #[test]
    fn unaddressed_and_other_stations_ignored() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        let mut d = Incoming::clean("W9XYZ", false, MsgKind::Grid, Some(-10));
        d.addressed_to_us = false;
        assert_eq!(m.on_slot(&[d]), Action::Wait);
        assert_eq!(m.on_slot(&[inc("N0CALL", MsgKind::Grid, Some(-5))]), Action::Transmit("K2AKA W9XYZ FN31".into()));
    }

    #[test]
    fn garbled_reply_ignored() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        assert_eq!(m.on_slot(&[Incoming::garbled("W9XYZ")]), Action::Wait);
    }

    #[test]
    fn early_73_aborts() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::SeventyThree, None)]), Action::Abort(AbortReason::Early73));
    }

    #[test]
    fn their_73_in_report_completes_without_more_tx() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        m.on_slot(&[inc("W9XYZ", MsgKind::Grid, Some(-10))]);
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::SeventyThree, None)]), Action::Complete);
    }

    #[test]
    fn missed_step_in_rr73_resends_rr73() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        m.on_slot(&[inc("W9XYZ", MsgKind::Grid, Some(-10))]);
        m.on_slot(&[inc("W9XYZ", MsgKind::Rr73, None)]);
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::Report(-10), None)]), Action::Transmit("K2AKA W9XYZ RR73".into()));
        assert_eq!(m.state(), TxState::Rr73);
    }

    #[test]
    fn stop_tx_aborts_and_idle_start_guard() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        assert_eq!(m.stop_tx(), Action::Wait);
        m.start("W9XYZ", Some(-10));
        assert_eq!(m.start("N0CALL", Some(-5)), Action::Wait); // one QSO at a time
        assert_eq!(m.stop_tx(), Action::Abort(AbortReason::StopTx));
    }

    #[test]
    fn pick_offset_avoids_busy_and_target_and_prefers_2000() {
        assert_eq!(pick_offset(&[], "W9XYZ"), Some(2000));
        let slots: Vec<SlotOffsets> = vec![vec![("W9XYZ".into(), 1000), ("N0CALL".into(), 2000)]];
        let o = pick_offset(&slots, "W9XYZ").unwrap();
        assert!(o.abs_diff(1000) > 50 && o.abs_diff(2000) > 100, "{o}");
        // Everything busy within 50 Hz everywhere -> None
        let full: SlotOffsets = (OFFSET_MIN_HZ..=OFFSET_MAX_HZ).step_by(6).map(|o| ("X".into(), o)).collect();
        assert_eq!(pick_offset(&[full], "W9XYZ"), None);
    }

    #[test]
    fn rr73_in_call_advances_instead_of_retrying_grid() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::Rr73, None)]), Action::Transmit("K2AKA W9XYZ RR73".into()));
        assert_eq!(m.state(), TxState::Rr73);
    }

    #[test]
    fn done_resends_73_on_missed_step_then_resets_to_idle() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        m.on_slot(&[inc("W9XYZ", MsgKind::Grid, Some(-10))]);
        m.on_slot(&[inc("W9XYZ", MsgKind::Rr73, None)]);
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::SeventyThree, None)]), Action::Transmit("K2AKA W9XYZ 73".into()));
        // They missed our 73 and resent RR73: resend, stay Done.
        assert_eq!(m.on_slot(&[inc("W9XYZ", MsgKind::Rr73, None)]), Action::Transmit("K2AKA W9XYZ 73".into()));
        assert_eq!(m.state(), TxState::Done);
        assert_eq!(m.on_slot(&empty()), Action::Complete);
        assert_eq!(m.state(), TxState::Idle);
    }

    #[test]
    fn reset_allows_a_new_attempt_after_abort() {
        let mut m = TxMachine::new("K2AKA", "FN31");
        m.start("W9XYZ", Some(-10));
        assert_eq!(m.stop_tx(), Action::Abort(AbortReason::StopTx));
        assert_eq!(m.start("N0CAL", Some(-5)), Action::Wait);
        m.reset();
        assert_eq!(m.start("N0CAL", Some(-5)), Action::Transmit("K2AKA N0CAL FN31".into()));
    }

    #[test]
    fn budget_rolls_after_an_hour() {
        let mut b = AttemptBudget::new(2);
        assert!(b.try_record(1000));
        assert!(b.try_record(1010));
        assert!(!b.try_record(1020));
        assert!(b.try_record(1000 + 3600));
    }
}
