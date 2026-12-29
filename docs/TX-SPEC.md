# ft8d transmit / QSO state machine — design spec (no code yet)

Status: design only. No transmit code is built until this spec is
approved. POTACAT remains the logging program of record; ft8d TX, if
built, must not replace it. Default state is receive-only.

## 1. Safety gates (all must pass before any RF)

1. Explicit operator confirmation of frequency, mode (FT8 / PKTUSB),
   filter width, and power, captured as a single confirmation record
   (timestamp, operator, freq, power). No TX from defaults alone.
2. A `dry_run` mode (default `true`) that runs the full state machine,
   logs every would-be transmission, and sends nothing. All testing
   starts here.
3. Kill switch: `control.json` `cmd: stop_tx` / CLI `stop-tx` ends any
   active QSO attempt immediately and returns the radio to RX.
   Stopping the service also stops TX (single owner of rigctld).
4. Power is capped at the confirmed value; no automatic power changes.
   The IC-7300's USB audio path and PTT must be verified end-to-end in
   dry-run/log mode before a real transmission.
5. TX only on FT8 frequencies in `ft8-core` band table, within the
   band's operating window, and only in the TX slot (see §3).

## 2. Protocol state machine (one QSO at a time)

States, in order. Every state is entered on a slot boundary and has a
timeout; on timeout, retry (§4) or abort (§5).

| State | We send | Advance on | Notes |
|---|---|---|---|
| IDLE | (RX only) | operator selects a target CQ / caller | Monitor continues on other bands |
| CQ_CALL | `CQ <MY> <GRID>` (only if operator chooses to call CQ) | a station calls us | CQ is optional; default is responding to CQs |
| CALL | `<MY> <TARGET> <GRID>` | target replies with a report to us | Pick one target only (§6) |
| REPORT | `<MY> <TARGET> <report>` (e.g. `R -09`) | target sends `RR73` or `73` | Report from our last decode of target; never invent one |
| RR73 | `<MY> <TARGET> RR73` | target sends `73` | Only after their report |
| DONE | `<MY> <TARGET> 73` | next slot | Log candidate (§7), release |
| ABORT | (RX) | — | Log abort reason (§5) |

Rules at every step:
- Never send a report, RR73, or 73 in response to a message not
  addressed to us (`<MY>`).
- Never answer two stations in the same slot.
- Never send the same message twice in consecutive slots without a
  reason (retry rules, §4).
- Decode uncertainty: if the decode for a step is garbled/ambiguous
  (bad checksum is filtered by jt9 already; partial `<...>` fields),
  do not guess. Wait for a clean decode or retry/abort.
- A station that sends `73` ends the QSO; do not send anything more.
- If the target disappears (no reply after retries), abort cleanly;
  do not chase them across bands or slots.
- Grid/report values come only from decodes of that station; if we
  never decoded their grid, use the FT8 convention of sending our
  grid and awaiting their report, never fabricate theirs.

## 3. Slot timing

- FT8 slots are 15 s on UTC boundaries, same as the monitor cycle.
- A TX decision for a slot must be made and the transmission queued
  before the slot's start (audio begins at the boundary, as with RX).
- TX occupies the slot; the monitor must not start a conflicting RX
  capture on the same radio/audio path for that slot. Decode of the
  previous slot finishes before the next slot starts (verified:
  ~2 s), so the schedule is feasible, but TX encode + audio start
  must be measured before enabling live TX.
- Frequency/mode/filter are re-asserted with `M PKTUSB 2700` and `F`
  on every tune, as in RX. PTT state is verified before each TX slot
  and released after it.

## 4. Retries

- Up to 2 retries per state (3 transmissions total), each on a later
  slot, alternating the usual FT8 practice of keeping the same
  frequency/offset unless the station is clearly elsewhere.
- If a reply arrives but is a different step (e.g. they send `73`
  early), treat it as protocol state, not failure: advance, do not
  retry the previous message.
- After the retry budget is exhausted, abort and record the reason
  (no response). Back off: do not re-call the same station for at
  least 10 minutes.
- No retry while a higher-priority caller is waiting (§6).

## 5. Aborts

Abort (RX only, log reason) when: stop requested; radio/PTT error;
decode of the target stops entirely; the target calls a different
station; the target's report is unusable after retries; a new
confirmed target supersedes (operator action only). Aborted QSOs are
logged as incomplete, never as worked.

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

## 7. Logging

- On DONE, write a candidate QSO record (calls, grids, reports,
  frequency, mode, power, timestamps) to a local ADIF file for
  operator review. Do not write directly into POTACAT's log.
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
3. Hardware test with PTT/audio verified but power at minimum into
   a dummy load or with TX muted, confirming timing and PTT release.
4. First live QSO only after explicit per-QSO confirmation (§1),
   on a low band, watching the dashboard/CLI the whole time.
5. No automatic CQ calling in v1. Respond-only first.

## 9. Open questions for the operator

- Which callsign/grid/power to confirm for first TX? (K2AKA / FN31AL
  / power TBD.)
- TX audio path: reuse the USB codec output, or a separate interface?
- Should ft8d ever call CQ on its own, or only answer?
- Maximum simultaneous QSO attempts per hour?
