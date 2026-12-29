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

1. Explicit operator confirmation of frequency, mode (FT8 / PKTUSB),
   filter width, and power, captured as a single confirmation record
   (timestamp, operator, freq, power). Power is not a number ft8d
   sets: it reads the radio's current setting at TX time and records
   it; if the operator wants a change, they change it on the radio.
   The gate is that a human approved this frequency/power combination
   for this session. No TX from defaults alone.
2. A `dry_run` mode (default `true`) that runs the full state machine,
   logs every would-be transmission, and sends nothing. All testing
   starts here.
3. Kill switch: `control.json` `cmd: stop_tx` / CLI `stop-tx` ends any
   active QSO attempt immediately and returns the radio to RX.
   Stopping the service also stops TX (single owner of rigctld).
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
| REPORT | `K2AKA <TARGET> R<report>` (e.g. `R -09`) | target sends `RR73` or `73` | Report from our last clean decode of target; never invent one |
| RR73 | `K2AKA <TARGET> RR73` | target sends `73` | Only after their report |
| DONE | `K2AKA <TARGET> 73` | next slot | Log candidate (§7), release |
| ABORT | (RX) | — | Log abort reason (§5) |

Rules at every step:
- Never send a report, RR73, or 73 in response to a message not
  addressed to `K2AKA` (or `KE2IPN`, the operator's other callsign,
  if the operator switches).
- Never answer two stations in the same slot.
- Never send the same message twice in consecutive slots without a
  reason (retry rules, §4).
- Decode uncertainty: if a decode is garbled or partial (`<...>`
  fields), do not guess. Wait for a clean decode or retry/abort.
  A reply whose report field is not a plausible SNR (-30..+30) is
  treated as undecodable.
- A station that sends `73` ends the QSO; do not send anything more.
- If the target disappears (no reply after retries), abort cleanly;
  do not chase them across bands or slots.
- Grid/report values come only from decodes of that station. If we
  never decoded their grid, we send our own grid and await their
  report; we never fabricate theirs.
- Echoes and duplicates: if a decode appears twice (duplicate slot
  boundary, decode of the same audio), treat it as one message.
  State advances on the first occurrence only.
- Callsigns are normalised (upper-case, trailing `/` suffix handling:
  a portable suffix such as `K2AKA/P` is a different station for
  novelty purposes but the same operator; ft8d must not treat its
  own portable variant as a target).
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
  on every tune, as in RX. PTT state is verified before each TX slot
  and released after it.
- Late start: if the TX slot is missed by more than 2 s (tune, encode
  or PTT failure), skip the slot and count it as a missed attempt,
  not a transmission. A partially transmitted slot is an abort with
  reason `tx_late`.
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
- If a reply arrives but is a different step (e.g. they send `73`
  early), treat it as protocol state, not failure: advance, do not
  retry the previous message.
- After the retry budget is exhausted, abort and record the reason
  (no response). Back off: do not re-call the same station for at
  least 10 minutes, and never re-call a station that was worked
  (see §10). A station that failed twice is also not re-called
  within the same hour even after the 10-minute backoff, unless it
  calls us first.
- No retry while a higher-priority caller is waiting (§6), and no
  retry that would exceed the hourly attempt cap (§10).
- A retry is not sent in the immediately following slot if the
  target was decoded in that slot calling someone else on the same
  frequency: that means the channel is busy, not that they missed us.

## 5. Aborts

Abort (RX only, log reason) when: stop requested; radio/PTT error;
decode of the target stops entirely; the target calls a different
station; the target's report is unusable after retries; a new
confirmed target supersedes (operator action only). Aborted QSOs are
logged as incomplete, never as worked. An abort releases the radio
to RX and frees the target queue slot.

## 6. Multiple callers calling us

- Rank callers by: (1) operator-selected target, (2) new country/grid
  (novelty from the ADIF worked set), (3) interesting prefix,
  (4) strongest SNR, (5) longest waiting.
- Answer exactly one per slot. Unanswered callers stay queued; each
  caller gets at most 2 unanswered slots before being dropped from
  the queue (they may re-call later).
- If we are mid-QSO with station A and B calls us, finish A first
  (A has priority); B is queued, not answered, and not counted as
  missed if B re-calls.
- Never start a second QSO while one is active.
- If two callers are heard in the same slot and neither is the
  operator-selected target, pick by the ranking above and record
  the other as dropped (not a failure of the station).
- A caller that calls us twice in consecutive slots is still one
  queue entry; its waiting time updates, it does not get two slots.

## 7. Logging

- On DONE, write a candidate QSO record (calls, grids, reports,
  frequency, mode, power read from the radio, timestamps) to a local
  ADIF file for operator review. Do not write directly into POTACAT's
  log.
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

## 9. Choosing an open TX frequency (do not clobber)

The monitor records every decode's frequency offset (waterfall
position, Hz from the FT8 base frequency). TX frequency selection
must use that data, not a fixed offset and not the target's
frequency:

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
  at least 100 Hz away from any decode in the last slot. Among
  quiet offsets, prefer the middle of the calling region
  (~1500-1800 Hz) over the edges.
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
  worse than a full one) and no further TX occurs. This exception
  is documented here so it is not mistaken for a bug.
- Two targets are never active. If a second operator-selected
  target arrives while one is active, it is queued, not started.

## 12. Open questions

- What is the operator's preferred FT8 sub-band offset range per
  band (e.g. 500-1500 Hz CQ region only)?
- Should ft8d ever call CQ on its own, or only answer? (Spec assumes
  answer-only for v1.)
- Should the 20/hour cap count only CALL entries, or also retries?
  (Spec counts CALL entries; retries are part of the same attempt.)
