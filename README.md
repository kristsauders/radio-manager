# radio-manager

FT8 monitor and radio management tool for a Yaesu IC-7300, written in Rust.
Currently it rotates through the major FT8 bands, decodes with `jt9`, stores
decodes in SQLite, and serves a read-only dashboard. Transmitting is
dry-run only for now; see `docs/TX-SPEC.md`.

## Requirements

- Linux with an IC-7300 connected over USB (CAT + audio codec)
- `rigctld` (Hamlib), `arecord`, `sox`, `jt9` (WSJT-X)
- Rust toolchain to build

## Build and run

```sh
cargo build --release
./target/release/ft8d daemon     # monitor
./target/release/ft8d web 8080   # read-only dashboard
./target/release/ft8d status
```

Systemd user units are in `deploy/systemd/`. Configuration is by
environment variables (`FT8D_*`); see `crates/ft8-core/src/config.rs` and
`docs/DESIGN.md`.

## Layout

- `crates/ft8-core` — pure logic: bands, decoding, prefixes, FT8 encoder,
  transmit state machine (no I/O)
- `crates/ft8d` — daemon, CLI, SQLite store, read-only web server
- `web/index.html` — embedded dashboard (no external assets)
- `docs/` — design notes and the TX spec

## Status

RX and dashboard are running live. TX is dry-run only: it records what it
would send, never keys the radio. No PTT or audio-output code exists yet.
