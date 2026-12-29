# ft8d transmit / QSO state machine — design spec (no code yet)

Status: design only. No transmit code is built until this spec is
approved. POTACAT remains the logging program of record; ft8d TX, if
built, must not replace it. Default state is receive-only.

Confirmed by the operator (2026-12-29): callsign `K2AKA`, grid `FN31`
(6-char FN31AL; FT8 messages use 4-char `FN31`). Power: leave the radio
setting as-is; the operator normally runs 60% power, about 50-60 W.
TX audio: the radio's USB audio codec, the same `hw:3,0` device the
monitor already captures from for RX (verified: card 3, CODEC, device 0
is both capture and playback). Maximum 20 QSO attempts per hour.
ft8d should only pursue new stations (new callsign / grid / country
against the ADIF worked set) and must not keep re-trying stations it
has already worked or recently failed.

## 1. Safety gates (all must pass before any RF)

1. Explicit operator confirmation, in two parts: (a) a session
   enable via a new CLI command (e.g. `tx-enable`) recording the
   approved band/frequency, mode, filter width, and the power
   setting read from the radio at that moment, expiring after
   1 hour; and (b) a per-QSO target selection (see §6) — ft8d never
   starts a QSO on its own without one. Power is not a number ft8d
   sets: it reads the radio's current setting at TX time and records
   it; if the operator wants a change, they change it on the radio.
   If the power read at TX time differs from the session-enable
   read, the QSO aborts and a new enable is required. No TX from
   defaults alone. The power-read command must be verified
   read-only against rigctld before any TX code is written (the
   Hamlib level query for RF power is not yet confirmed; `M`/`W`
   quirks show unverified commands can desync the stream).
2. A `dry_run` mode (default `true`) that runs the full state machine,
   logs every would-be transmission, and sends nothing. All testing
   starts here.
3. Kill switch: `control.json` `cmd: stop_tx` / CLI `stop-tx` ends any
   active QSO attempt at the next slot boundary (see §11; within
   15 s, never mid-transmission) and returns the radio to RX.
   Stopping the service also stops TX (single owner of rigctld).
   Live TX needs two separate confirmations, both expiring after
   1 hour: `tx-enable` (band/frequency/mode/filter/power read) and
   `tx-arm` (dry_run off). `tx-enable` alone never transmits.
4. TX only on FT8 frequencies in the `ft8-core` band table, within
   the band's operating window, and only in the TX slot (see §3).
5. PTT and audio release are verified after every TX slot (see §3);
   a PTT that fails to release aborts TX for the session until the
   operator acknowledges. TX is never retried automatically after a
   PTT/audio error.
6. The confirmation record and a per-QSO audit log of every message
   sent (slot, freq, offset, text, power read from radio) are kept.
   If anything about the audit disagrees with what was expected, the
   QSO aborts.

## 2. Protocol state machine (one QSO at a time)

States, in order. Every state is entered on a slot boundary and has a
timeout; on timeout, retry (§4) or abort (§5).

| State | We send | Advance on | Notes |
|---|---|---|---|
| IDLE | (RX only) | operator selects a target CQ / caller | Monitor continues on other bands |
| CALL | `K2AKA <TARGET> FN31` | target replies with a report to us | Pick one target only (§6). CQ is out of scope for v1: respond-only. |
| REPORT | `K2AKA <TARGET> R<report>` (e.g. `R -09`) | target sends `RR73` or `73` | `report` is **our measurement** of the target: the jt9 SNR of our last clean decode of them, clamped to -30..+30. Never echo the report they sent us, never invent one. Exact FT8 report semantics MUST be verified against a recorded WSJT-X exchange before encoding this state (see §3) |
| RR73 | `K2AKA <TARGET> RR73` | target sends `73` | Only after their report |
| DONE | `K2AKA <TARGET> 73` | next slot | Log candidate (§7), release |
| ABORT | (RX) | — | Log abort reason (§5) |

Rules at every step:
- Never send a report, RR73, or 73 in response to a message not
  addressed to `K2AKA` (or `KE2IPN`, the operator's other callsign,
  if the operator switches).
- Never answer two stations in the same slot.
- Never send the same message in two consecutive slots. A retry
  waits one slot (transmit in slot N, expected reply in N+1, retry
  no earlier than N+2). This gives the target time to decode and
  halves the collision rate with other callers.
- Decode uncertainty: if a decode is garbled or partial (`<...>`
  fields), do not guess. Wait for a clean decode or retry/abort.
  A reply whose report field is not a plausible SNR (-30..+30) is
  treated as undecodable.
- A station that sends `73` ends the QSO; do not send anything more.
- Recovery from a missed step: if, in RR73 or DONE, the target
  sends a report or `RR73` again (they missed our `RR73`/`73`),
  resend the message for the state we are waiting in (`RR73` in
  RR73, `73` in DONE) and stay in that state. Do not abort and do
  not step backwards. The retry budget in §4 applies to these
  resends too.
- A late `73` arriving after DONE (next slot, same target) is
  ignored; it does not reopen the QSO.
- If the target disappears (no reply after retries), abort cleanly;
  do not chase them across bands or slots.
- Grid/report values come only from decodes of that station. If we
  never decoded their grid, we send our own grid and await their
  report; we never fabricate theirs. A 6-character grid received
  from the target is truncated to 4 characters for display and
  novelty purposes, matching the monitor's existing behaviour.
- If an incoming message addressed to us contains a report (e.g.
  they reply with `K2AKA <CALL> -09` instead of a grid message),
  accept it as the report for the current state and advance
  accordingly; do not wait for a grid-only message that may never
  come.
- A message addressed to us with a `<...>` placeholder for the
  target callsign is still a reply to us (we know the target from
  context) if the state matches; a `<...>` placeholder in the
  report field is undecodable and counts as no reply.
- Echoes and duplicates: if a decode appears twice (duplicate slot
  boundary, decode of the same audio), treat it as one message.
  State advances on the first occurrence only.
- Callsigns are normalised (upper-case, trailing `/` suffix handling:
  a portable suffix such as `K2AKA/P` is a different station for
  novelty purposes but the same operator; ft8d must not treat its
  own portable variant as a target).
- Early `73`: a `73` received in CALL or REPORT (before we sent
  RR73) is treated as the station believing the exchange is done.
  Verify against WSJT-X traces whether the correct response is
  `RR73` (advance to RR73) or abort; until verified, abort with
  reason `early_73` rather than guessing. (§4's "advance" only
  applies to the expected next step, e.g. `RR73`/`73` in REPORT.)
- Only *standard* FT8 messages are encodable: callsigns of 3-6
  characters, 4-character grid, report -30..+30, `R`/`RR73`/`73`.
  A target whose callsign is not packable (e.g. `K2AKA/P`, long
  or special-character callsigns) is not auto-called; abort with
  reason `unencodable` if selected. This overrides §2's portable
  handling for TX: portable variants are novelty-distinct but
  never transmitted to.
- A station that replies with a message addressed to someone else
  (they heard a different caller) is not our reply; ignore it and
  continue waiting or retry per §4.

## 3. Slot timing and the RX/TX conflict

- FT8 slots are 15 s on UTC boundaries, same as the monitor cycle.
- A TX decision for a slot must be made and the transmission queued
  before the slot's start (audio begins at the boundary, as with RX).
- TX occupies the whole slot. The monitor must not start a conflicting
  RX capture on the same radio/audio path for that slot: the daemon
  switches from RX to TX mode for that one slot, captures nothing,
  and resumes RX on the next slot. Decode of the previous slot
  finishes before the next slot starts (verified: ~2 s), so the
  schedule is feasible, but TX encode + audio start must be measured
  before enabling live TX.
- Frequency/mode/filter are re-asserted with `M PKTUSB 2700` and `F`
  on every tune, as in RX. The rig frequency stays at the band's
  base frequency; the TX offset is an *audio* offset only (see §9).
  PTT state is verified before each TX slot and released after it.
  The Hamlib PTT commands (set/query) must be verified read-only
  against rigctld before TX code is written, for the same reason as
  the power read in §1.
- Encoder scope (pure Rust, `ft8-core`): standard FT8 message
  packing (77-bit payload, CRC-12, LDPC(174,87) + Costas
  arrays, GMSK at 1200 baud, 79 symbols), generated directly at
  48 kHz mono S16_LE, 10.5 s (504,000 samples) held in memory
  and written to a temp WAV under `work/` for `aplay`. No
  resampling step and no `sox` on the TX path. Golden vectors:
  encode known messages and compare against frames decoded by
  `jt9` from the same audio (round-trip), before any live TX.
- TX audio is 10.5 s, starting on the slot boundary, not 15 s.
  PTT is keyed 0.5 s before the boundary (verified by measurement,
  not assumed) and released immediately after the audio ends.
  `aplay` runs on `hw:3,0` at 48 kHz (the device's native rate) and
  is waited on with a 12 s timeout: if it does not exit, kill it,
  force PTT off, and abort TX for the session. The single-threaded
  loop cannot watchdog a hung `aplay` otherwise.
- After a TX slot the loop must idle until the next boundary
  (audio ends ~4.5 s before it) before starting `arecord`; the
  capture must start on that boundary as in RX. No capture runs
  during a TX slot.
- Slot timing uses wall-clock epoch for the boundary and a
  monotonic clock for elapsed waits. If the wall clock jumps by
  more than 1 s between loop iterations (NTP step), abort any
  active QSO with reason `clock_jump` and stay in RX until the
  next clean boundary.
- The encoder is a hard prerequisite: `jt9` decodes only. FT8
  encoding (LDPC + Costas + GMSK) must be implemented in pure Rust
  in `ft8-core` (decision in §13) and unit-tested against known
  vectors before any live TX. No external encoder process.
- Late start: the 4 s late-capture allowance used for RX does not
  apply to TX. If encode + PTT + `aplay` start is not ready within
  1 s of the boundary, skip the slot (counted as a missed attempt,
  not a transmission). A partially transmitted slot is an abort
  with reason `tx_late`.
- The TX decision for a slot is made from the *previous* slot's
  decode results, during decode of that slot, and frozen before
  the boundary. Decodes that arrive after the freeze affect the
  next decision only (see §9).
- Audio underrun / device busy (e.g. a capture still open): abort
  the slot, never retry into a busy device. The USB codec is
  full-duplex capable in principle, but ft8d treats it as one path:
  TX and RX never overlap.
- Power is read from the radio before each TX slot and recorded;
  if the read fails, do not transmit.

## 4. Retries and the attempt budget

- Up to 2 retries per state (3 transmissions total), each on a later
  slot. The frequency/offset for a retry is re-chosen by §9, not
  blindly repeated.
- If a reply arrives but is a different step, handle it per §2:
  `RR73`/`73` in REPORT advances normally; an early `73` in CALL
  or REPORT aborts with `early_73` until the correct response is
  verified against a recorded exchange. Never retry the previous
  message in response to a different-step reply.
- After the retry budget is exhausted, abort and record the reason
  (no response). Back off: do not re-call the same station for at
  least 10 minutes, and never re-call a station that was worked
  (see §10). A station that failed twice is also not re-called
  within the same hour even after the 10-minute backoff, unless it
  calls us first.
- No retry while a higher-priority caller is waiting (§6), and no
  retry that would exceed the hourly attempt cap (§10).
- Maximum QSO duration: 12 slots (3 minutes) from first CALL to
  DONE/ABORT, regardless of per-state retries. Exceeding it aborts
  with reason `too_long`. A QSO that is making progress (a reply
  in the expected state) resets no counter, but the 12-slot cap
  still applies: ft8d is a monitor first, and a QSO must not pin
  the radio indefinitely.
- A retry is not sent in the immediately following slot if the
  target was decoded in that slot calling someone else on the same
  frequency: that means the channel is busy, not that they missed us.

## 5. Aborts

Abort (RX only, log reason) when: stop requested; radio/PTT error;
decode of the target stops entirely; the target calls a different
station; the target's report is unusable after retries; a new
confirmed target supersedes (operator action only); the target is
heard on a different band (they have moved; do not follow); the
band's UTC window ends during the QSO; the QSO exceeds 12 slots
(§4); the power read changes from the session-enable value (§1). Aborted QSOs are
logged as incomplete, never as worked. An abort releases the radio
to RX and frees the target queue slot.

## 6. Multiple callers calling us

- Only new stations are queued (new callsign / grid / country
  against the worked set, §10). A worked station that calls us is
  not queued by default; the operator may select it explicitly.
- Operator selection is a new CLI command (e.g. `call <CALL>`)
  writing a control-file request. The daemon validates it against
  novelty, suppression (§10), the hourly cap, and the session
  enable (§1) before the first CALL; an invalid selection is
  rejected with an event, not silently ignored. The callsign must
  have been decoded in the last 3 slots on the current band, so
  ft8d never calls a station it has lost track of.
- "Respond-only" covers both directions: answering a CQ (target
  sends `CQ <CALL> <GRID>`) and answering a call directed at us
  (`K2AKA <CALL> <GRID>`). Both enter the same queue and ranking;
  a CQ answer and a direct call are the same CALL state.
- At the CALL decision, a queued caller must still have been
  decoded in the last 3 slots on the current band, exactly as
  for an operator selection (§6); a caller heard only 2 slots
  ago and not since is dropped, not chased.
- Rank callers by: (1) operator-selected target, (2) new country/grid
  (novelty from the ADIF worked set), (3) interesting prefix,
  (4) strongest SNR, (5) longest waiting.
- Answer exactly one per slot. Unanswered callers stay queued; each
  caller gets at most 2 unanswered slots before being dropped from
  the queue (they may re-call later).
- If we are mid-QSO with station A and B calls us, finish A first
  (A has priority); B is queued, not answered, and not counted as
  missed if B re-calls.
- Control commands (`pause`, `tune`, `stop`) arriving during an
  active QSO are deferred until DONE/ABORT, except `stop_tx` and
  `stop` (§11). A `tune` during a QSO never retunes mid-QSO.
- Never start a second QSO while one is active.
- If two callers are heard in the same slot and neither is the
  operator-selected target, pick by the ranking above and record
  the other as dropped (not a failure of the station).
- A caller that calls us twice in consecutive slots is still one
  queue entry; its waiting time updates, it does not get two slots.
- A caller that is answered and then calls us again in the same
  QSO (e.g. they missed our reply) stays in the same QSO's queue
  entry; it is not a new caller and does not reset retry counts.

## 7. Logging and storage

New SQLite tables (schema sketch, exact DDL at build time):
`tx_attempts(id, started_utc, target, band, freq_hz, outcome,
reason, n_slots)`; `tx_suppression(call, kind, until_utc,
reason)`; `tx_audit(id, utc_start, target, offset, text, power,
busy_snapshot)` (one row per TX slot); `cycles` gains a `kind`
column (`rx`/`tx`) so TX slots are excluded from band scoring
and the decodes chart (§12). The in-memory hourly attempt deque
and suppression checks are rebuilt from these tables at startup.

- On DONE, write a candidate QSO record (calls, grids, reports,
  frequency, mode, power read from the radio, timestamps) to a local
  ADIF file for operator review. Do not write directly into POTACAT's
  log.
- Candidate ADIF fields: `CALL`, `GRIDSQUARE` (target, 4 chars),
  `MY_GRIDSQUARE` (`FN31`), `FREQ`/`BAND` (base freq, MHz),
  `MODE` (FT8), `TX_PWR` (power read at TX time), `RST_SENT` /
  `RST_RCVD` (reports), `APP_FT8D:1` marker, `QSO_DATE`/`TIME_ON` /
  `TIME_OFF`. One candidate file (e.g. `tx-candidates.adi`),
  appended, never overwritten.
- Operator confirms/imports into POTACAT as they do now. Until then,
  the QSO is "pending", not "worked", for novelty purposes.
- Aborts are recorded separately, with reason.

## 8. Testing plan (dry-run first)

1. Unit tests for the state machine in `ft8-core` (pure): scripted
   decode sequences covering happy path, no-reply ×2 → abort,
   caller arbitration, `73` early, unaddressed messages, garbled
   decodes, stop mid-QSO.
2. Dry-run against recorded jt9 output and a simulated decode feed;
   assert the exact sequence of would-be transmissions, slot by slot.
3. Hardware test with PTT/audio verified but TX muted, confirming
   timing and PTT release.
4. First live QSO only after explicit per-QSO confirmation (§1),
   on a low band, watching the dashboard/CLI the whole time.
5. No automatic CQ calling in v1. Respond-only first.
6. Before live TX: verify the exact `R`-report semantics and the
   early-`73` response against a recorded WSJT-X exchange, and
   measure PTT keying delay and TX audio level against ALC once,
   fixing both constants in config. Do not guess either from
   memory.
7. CLI visibility before live TX: `ft8d tx-status` (session
   enable/arm state, attempts left this hour, active/queued
   targets, suppression count) and `ft8d tx-log` (audit rows).
   The web UI stays read-only; no POST endpoints are added.

## 9. Choosing an open TX frequency (do not clobber)

The monitor records every decode's frequency offset as reported
by `jt9` (stored in `decodes.offset`). TX frequency selection must
use that data, not a fixed offset and not the target's frequency.
CALIBRATION GAP: the units/origin of the `jt9` offset (Hz from the
audio passband centre vs. from the band base frequency) are not
yet confirmed against a known station. Before TX code is built,
verify the offset of a known decode against the dashboard/radio,
and define every offset in §9 in the same units as `decodes.offset`.
The rig frequency stays at the band base frequency in all cases;
only the audio offset changes. Until calibration is done, §9's
numbers are placeholders in `jt9` offset units, not absolute Hz
from the base frequency:

- Candidate offsets are the standard FT8 TX sub-band, roughly
  500-2500 Hz above the base frequency (the usual 500-1500 Hz CQ
  region plus the 1500-2500 Hz calling region). The exact range
  per band follows the band plan in `ft8-core`.
- An offset is *busy* if any station was decoded at that offset
  (within ±50 Hz) in the last 3 slots, or if the target station
  itself was decoded there in the last 3 slots (they are probably
  still transmitting there; calling on top of them is how pile-ups
  get created).
- Prefer an offset that has been quiet for at least 3 slots and is
  at least 100 offset-units away from any decode in the last slot.
  Among quiet offsets, prefer the middle of the calling region
  over the edges. Quantise candidate offsets to 6 Hz steps (the
  FT8 tone spacing) so ft8d never picks an offset that cannot be
  encoded exactly; nearest quiet 6 Hz grid point wins.
- A decode exactly at a candidate offset in the *previous* slot
  (not the last 3) does not make it busy, but if the same station
  is seen at that offset twice within the last 3 slots, treat it
  as a persistent user and exclude it even if the most recent
  slot is quiet.
- Never transmit on an offset where a station that is actively
  working someone else was last heard. The busy set is rebuilt
  from the last 3 slots every TX decision; it is never cached
  across a tune.
- If no quiet offset exists, wait a slot and re-evaluate. Waiting
  is always better than transmitting on top of someone.
- The target's own TX frequency is never used: the reply goes to
  them on our chosen quiet offset, and FT8 stations look for
  replies in the calling region, not on their own CQ frequency.
- The chosen offset is recorded in the audit log with the busy-set
  snapshot that justified it, so a bad choice can be diagnosed.
- Races: two decodes of the same station at different offsets in
  one slot (duplicate decode, multipath) count as busy at both.
  A decode arriving *after* the TX decision for a slot is too late
  to change that slot's offset; it only affects the next decision.
  This is safe because the decision uses the previous 3 completed
  slots, never the in-progress one.
- Band change: if the QSO state machine is active and the rotation
  would move to another band, TX stays on the QSO's band/frequency
  until DONE or ABORT. The monitor pauses rotation for the duration
  of the QSO.

## 10. Attempt budget and novelty gating

- Maximum 20 QSO attempts per rolling hour (an attempt = entering
  CALL for a station). The counter includes aborted attempts.
- Only new stations are pursued: new callsign, new grid, or new
  country against the periodic ADIF worked set. A station already
  in the worked set is never called by ft8d (the operator may still
  work them manually).
- Stations ft8d has worked (DONE) or failed (abort after retries)
  are recorded in a suppression list: worked stations are never
  re-called; failed stations are not re-called for at least an hour
  (see §4). The suppression list survives restarts (SQLite).
- The hourly cap is checked before every CALL; if the cap is hit,
  ft8d stays in RX and reports why on the dashboard/events.
- Novelty is re-evaluated at the moment of the CALL decision using
  the most recent ADIF import, not the import at QSO start.
- If the operator manually works a station in POTACAT/WSJT-X while
  ft8d is mid-QSO, the next periodic import marks them worked; a
  QSO already in flight is allowed to finish (it may still be
  logged as a duplicate for the operator to review), but no new
  attempt starts for them.

## 11. Concurrency and race conditions

- Single-threaded state machine: all state transitions happen in the
  daemon's main loop between slots. No background thread may send
  RF, change state, or write the audit log. This removes the whole
  class of split-brain races.
- The daemon owns rigctld exclusively. The CLI and web UI are
  read-only except for `stop_tx`, which writes a flag file the main
  loop checks before every slot. A stale flag from a previous
  session is cleared at startup.
- A TX slot and an RX capture never overlap (§3). The main loop
  picks one mode per slot and commits to it before the boundary.
- State is persisted after every transition. If the daemon dies
  mid-QSO, it restarts in RX/IDLE and logs the interrupted QSO as
  aborted (`daemon_restart`), never resuming a half-finished QSO.
- Duplicate decodes (same station, same slot, two offsets) are
  deduplicated by (call, slot) for state purposes (§2).
- A decode for the target arriving in the slot *after* our TX slot
  is the first reply opportunity; decodes from the TX slot itself
  do not exist because we were transmitting.
- If a `stop_tx` arrives mid-slot, it takes effect at the next
  boundary: the current transmission finishes (a half-slot is
  worse than a full one) and no further TX occurs. This corrects
  §1's "immediately": the kill switch is effective within one
  slot (15 s), which is the fastest safe granularity, and the
  CLI reports that behaviour. The control file is polled between
  slots only, so there is no mid-slot race to fix.
- A control file written twice before the poll (e.g. `pause` then
  `resume`) is read once, last write wins (atomic rename), and the
  intermediate state is never seen. The daemon must not accumulate
  multiple pending commands.
- Two targets are never active. If a second operator-selected
  target arrives while one is active, it is queued, not started.

## 12. Performance and size constraints (small, fast Rust)

TX must not grow the tool or slow the monitor:

- No new dependencies. The FT8 encoder, state machine, and offset
  selection live in `ft8-core` (pure, no I/O); `ft8d` only spawns
  `aplay` and talks to rigctld. No WSJT-X, no GUI, no Python, no
  audio library.
- No database queries in the per-slot hot path. The busy-offset set
  is an in-memory ring buffer of the last 3 completed RX slots
  (offsets only, capped at ~200 entries). Novelty checks use the
  in-memory worked set refreshed by the existing periodic ADIF
  import. The attempt cap is an in-memory deque of attempt
  timestamps, pruned to the last hour. All three are rebuilt from
  SQLite only at startup.
- The state machine is pure and allocation-light: fixed state,
  bounded retry counters, no `serde_json` per transition. Audit
  records are appended once per TX slot, not per decode.
- Encoding one FT8 message and resampling it must take well under
  the ~11 s inter-slot budget left after decode (~2 s); target
  <200 ms, measured in testing. If a resampler step is needed,
  prefer a tiny in-process linear resample over spawning `sox`
  per slot (process spawn + pipe was acceptable for RX, but TX
  has a hard start-time deadline).
- TX slots are excluded from band scoring: a TX slot is not a
  zero-decode RX cycle. `store_cycle` (or its TX equivalent) must
  mark TX slots so `band_state`/EWMA and the dashboard's decodes
  chart do not treat them as dead air. This is a correctness
  requirement, not a cosmetic one.
- The daemon stays single-threaded (see §11). `aplay` is a child
  process waited on with a timeout (see §3), never a thread.

## 13. Decisions (defaults accepted 2026-12-29)

- Preferred FT8 offset range: §9's 500-2500 Hz (calling region
  plus CQ region), calibrated to `decodes.offset` units first.
- TX audio level: measured once against ALC, then fixed as a
  constant; no automatic gain control.
- Encoder: pure Rust in `ft8-core` (no new process, no new
  dependency).
- No CQ calling in v1 (answer/respond only); retries count as
  part of the same attempt for the 20/hour cap.

Remaining before any live TX: offset-unit calibration, PTT and
power-read command verification, `R`-report / early-`73`
semantics from a recorded exchange, and the one-time ALC
measurement. These are build gates, not open design questions.
