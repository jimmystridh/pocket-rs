# Design decisions

The decisions this port was built on, settled before the first line of code. Each says
what was chosen and why. Later changes add a dated entry instead of rewriting old ones.

## Scope (2026-12-07)

Port the parts of [pocket-libre](https://github.com/shahcolate/pocket-libre) that talk to
the Pocket or manage its recordings. Leave out everything after "an MP3 is on disk".

- **Ported:** pairing, setup, config, scan, status, USB mode, listing, BLE download
  (single and all), WiFi transfer, WiFi port discovery, safe deletion, watch, repair of
  firmware 1.8.9 downloads, doctor (its device and folder checks), and the BLE diagnostics
  explore, sniff and probe.
- **Not ported:** the web UI, transcription (Whisper), speaker labelling, summaries and
  every other language-model feature, and transcript search.
- `sync` without transcription does what `download-all` does, so it is kept as an alias.
  Upstream's `capture` predates the decoded protocol and `convert` turns raw PCM into WAV,
  which has nothing to do with the Pocket. Both are dropped.

## Two crates (2026-12-07)

A Cargo workspace with `pocket-voice-recorder` (the library) and
`pocket-voice-recorder-cli` (the `pocket` binary). The repository is
`jimmystridh/pocket-rs`, MIT licensed, and both crates are published on crates.io.

## Independent of upstream's files (2026-12-07)

Our config and our download records are our own, so neither tool can damage the other's
state.

- Config: `$XDG_CONFIG_HOME/pocket-voice-recorder/config.toml` (`~/.config/…` when unset,
  on macOS too; `%APPDATA%` on Windows). `--config` and `POCKET_CONFIG` override it.
  Values come from a flag, then an environment variable, then the file. The file is owner
  only (mode 600) because the session key is in it, and its first 8 characters are the
  device's WiFi password.
- Recordings: `~/Pocket Recordings/<date>/<timestamp>.mp3` by default.
- Every download gets a sidecar, `<timestamp>.mp3.json`, holding its size, the duration
  the device listed, a SHA-256, when it was downloaded and over which transport. Upstream
  keeps one `.downloads.json` per date folder and updates it with a read-modify-write,
  which can lose a record when two processes save to the same date. One file per
  recording, written atomically, has no such race.

## Library design (2026-12-07)

- Async on tokio, built on btleplug (CoreBluetooth, BlueZ, WinRT).
- The device sits behind a `Link` trait and a `Transport` that makes links, so all the
  protocol logic is tested against an in-memory simulated Pocket (feature `simulator`).
- A typestate session: `Connection` (connected) → `Pocket` (authenticated). Commands that
  need a key cannot be called without one.
- Two layers. The low one is the session with typed protocol operations. The high one is
  the `Store` (the recordings folder and its sidecars) and the workflows that hold
  upstream's safety rules: retrying downloads on a fresh connection, the "verified" rule
  (the announced size arrived exactly), deleting only recordings whose local copy matches
  what the device lists now, and confirming each deletion by listing again.
- The library never prints. Workflows report through event callbacks; diagnostics go to
  `tracing`.

## Platforms (2026-12-07)

macOS, Linux and Windows. For WiFi transfer the machine joins the device's hidden access
point automatically: NetworkManager on Linux, netsh on Windows (both ported), and, beyond
upstream, `networksetup` on macOS. `manual` (you join by hand) works everywhere.

## Fixing what looks wrong (2026-12-07)

Where upstream behaviour looks wrong or inconsistent, the port fixes it and records a
"Diverged" row in PORTING.md with the reason, so a resync knows it was deliberate.

## Additions (2026-12-07)

- `--exec <command>` runs after each saved recording (download-all, sync, watch,
  wifi-transfer) with `POCKET_FILE`, `POCKET_DATE`, `POCKET_TIMESTAMP`,
  `POCKET_DURATION_S` and `POCKET_SHA256` in its environment. This is where transcription
  plugs back in. Its failures are reported, not fatal.
- `--json` on read and transfer commands, for scripts.
- A lock file stops two `pocket` processes from fighting over the one BLE connection the
  device allows.

## Tracking upstream (2026-12-07)

`upstream.toml` pins the upstream commit everything was reviewed against, and lists which
upstream paths are in and out of scope and where each in-scope file landed. PORTING.md maps
functions and every in-scope upstream test to their Rust counterparts, or says why there
is none. `cargo xtask upstream` lists what changed since the pin, compared with upstream's
default branch (its remote HEAD, whatever it is called), and `--bump` moves the pin after
review. `cargo xtask porting-check` fails when an upstream test has no row.
Upstream's PROTOCOL.md is copied to `docs/protocol.md` and tracked like code; our
additions there are in marked blocks.

## Toolchain (2026-12-07)

Stable Rust, edition 2024, no nightly features. Development is pinned to 1.100.0 in
`rust-toolchain.toml`; `rust-version` is the oldest toolchain the code and dependencies
build with, and CI checks it.

## Testing (2026-12-07)

Unit tests for every parser. Property tests check that input from the device never causes
a panic or an unsafe path. The simulator scripts known firmware quirks and runs on tokio's
paused clock, so timeouts are deterministic and instant. A simulated transfer socket
covers WiFi. Tests against a real device are `#[ignore]`d and run with `POCKET_HW=1`.
