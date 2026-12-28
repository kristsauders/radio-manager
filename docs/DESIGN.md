# ft8d design

FT8 monitor for the IC-7300. Direct CAT (rigctld) + USB audio (arecord)
+ jt9. No GUI, no WSJT-X, no GQRX. Receive-only: it never transmits
and never changes radio settings beyond frequency (mode is set once
at startup, see below).

## Layout

- `crates/ft8-core` - pure logic only: band plan and UTC windows,
  rotation policy (EWMA scoring, dwell, cooldown), jt9 output parsing,
  station/prefix heuristics, config. No I/O, so it is unit-tested
  without hardware.
- `crates/ft8d` - wiring only: persistent rigctld TCP client, capture
  pipeline, SQLite store, daemon loop, CLI.
- `deploy/systemd/` - user service unit. `web/` - dashboard (later).

## Cycle

Every 15 s UTC period: tune, settle 1 s, capture 15 s at 48 kHz mono
(`hw:3,0`), resample to 12 kHz with sox, decode with
`nice -n 10 jt9 -8 -M` (~2 s), store decodes in SQLite, update band
scores. The next capture aims for the boundary right after the
previous one, allowing up to 4 s late (tune+settle+decode usually
finishes ~2 s after the previous capture ends); picking the next
future boundary would skip every other period.

## Radio quirks (measured 2026-12-28)

- `rigctld -m 3073 -r /dev/ttyUSB0 -s 115200 -t 4532 -T 127.0.0.1`.
- `F <freq>` answers `RPRT 0` in ~50 ms.
- `M PKTUSB` never gets a reply and desyncs the stream (the following
  `f` returns `RPRT -1`). It is therefore sent once at startup,
  fire-and-forget; the IC-7300 keeps PKTUSB across frequency changes.
  Only a failed `F` is fatal.
- The Python prototype in `~/ft8-monitor/` hit the same quirks and
  tolerated them by ignoring the mode reply; ft8d keeps the intent
  but removes the per-tune hang.

## Rotation

Bands 80/40/30/20/17/15/12/10/6 m at FT8 frequencies, gated by UTC
windows. A band is visited for a minimum dwell, extended while
decodes are strong (EWMA), abandoned after repeated 0-1 decode
cycles, and cooled down when dead. Manual `tune` overrides once.

## Data

- SQLite (`ft8d.db`): `cycles`, `decodes`, `seen`, `band_state`,
  `events`.
- `state.json` / `control.json`: atomic tmp+rename files. The CLI
  (`status|latest|events|bands|pause|resume|tune <freq_hz>`) reads
  state and writes control files; the daemon polls them.

## Why Rust, not Rattle

Rattle (Anthropic) was considered for its compile-time behaviour
proofs and tiny binaries. It is a research preview: not maintained,
not accepting contributions, not security audited, upstream advises
against production use, x86-64 Linux only, no glibc, no installer or
prebuilt binary (full bootstrap takes hours). Rust gives the same
small, fast, single-binary result with a maintained toolchain and
audited crates, so the Python prototype was ported to Rust instead.

## Future

Dashboard (propagation / new-station flags), other packet modes,
transmitting (only with explicit frequency, mode and power
confirmation), QSO logging, map and charts. ft8-core stays pure so
new modes add parsers and band tables, not plumbing.
