# Changelog

All notable changes to both crates. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crates follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Library (`pocket-voice-recorder`)

- Fixed: `LiveAudio` no longer passes on audio that arrives after the device reports
  the recording stopped. Through the agent, that is another client's download, and a
  slow `pocket record listen` could append its first block to the recording.
- Fixed, in the agent:
  - It lets go or quits at once in every state: during a refresh that waits for a
    download, while connecting, and during a lease.
  - Each recording is reported saved as it is, not after the whole sync, which could end
    before that.
  - A refused session key is reported once, and a changed address or key is picked up
    (`AgentConfig::credentials`).
  - A recording paused when the connection comes back shows as paused.
  - The live copy keeps the last packets of a recording.
  - Three heartbeats without an answer count as a lost link, and heartbeats no longer
    pile up behind a download.
  - A low battery is not reported again on every connection, and `DeviceInfo::seen_at` is
    when the connection ended.
- Fixed, over the agent's socket: a client is told when the device disconnects, a command
  fails when the agent goes away, one whose client left is not carried out, and a client
  that stops reading is let go.
- Fixed: a recording's name is checked before a live copy is written under it, so a
  spoofed device cannot overwrite files elsewhere.
- Fixed: a WiFi transfer announced as empty, or as less than half of what the duration
  implies, fails instead of being saved as verified.
- Fixed: the answer to one client of a shared connection could be taken for another's.
- `Pocket::recordings` asks again for a listing that stops short, and warns if that does
  too.
- Fixed: a connection attempt that timed out could still succeed later and hold the
  device.
- Fixed: `repair` never leaves a half-written `.orig` behind.
- The WiFi password is no longer in the debug and trace logs.
- Fixed: long Bluetooth downloads that never finished on macOS and Windows. btleplug held
  only 16 notifications for a reader that fell behind and dropped the rest without a
  word, so a recording of a few hours came up short on every attempt; live copies could
  lack a piece too. btleplug 0.13.7 holds 256 and logs a warning if it drops any.
- `download::fetch` logs why it did not keep an attempt.
- New: `AgentHandle::download_over_wifi` downloads what waits over the device's WiFi,
  with the agent stepping aside; `Work::JoiningWifi` and `Work::DownloadingOverWifi`
  show it.
- A WiFi transfer that stops part way is tried once more on a fresh access point instead
  of failing at once, and the error says how many bytes went missing if the device had
  finished. New: `WifiError::Incomplete`.
- Fixed: on macOS a Bluetooth write could wait forever though the connection was up, and
  the agent then did nothing more until it was restarted. A command that does not go out
  within 10 s now fails, and the agent connects again.
- `AgentStatus::on_device` is known before the agent downloads, not only after, and
  follows each recording saved.
- New: `LinkStatus::Unavailable` and `WatchEvent::Unavailable` for Bluetooth being off,
  `Link::take_turn`, `Hub::credentials`.
- **Breaking:** `Hub::address` is gone; use `Hub::credentials`.

### Command line (`pocket-voice-recorder-cli`)

- Fixed: `pocket` no longer hangs when the Pocket or the agent it works through goes away.
- Fixed: an environment variable that is not Unicode no longer stops it from starting.
- `pocket watch` says when Bluetooth is off.
- Warns when Bluetooth notifications were dropped.

### Menu bar app (`pocket-voice-recorder-tray`, macOS)

- **Open at login**: adds the app to the Login Items in System Settings (macOS 13 or
  later).
- **Download over WiFi** gets what waits on the Pocket at about 0.8 MB/s, with this Mac
  offline meanwhile. A notification offers it for an hour of audio or more; it never
  happens unasked. Quitting during it puts this Mac's WiFi back first.
- An app icon.
- Asks before it deletes a recording from the Pocket, and says if it was not downloaded.
- Says when Bluetooth is off, and follows a new `pocket pair` without a restart.
- The connection item offers **Reconnect** while the Pocket is out of reach, not
  **Disconnect**.

## [0.2.0] - 2026-12-08

Recording control and an always-connected agent, from the protocol findings in
[shahcolate/pocket-libre#51](https://github.com/shahcolate/pocket-libre/pull/51) and
the vendor app traces behind it.

### Library (`pocket-voice-recorder`)

- `Pocket::start_recording`, `pause_recording`, `resume_recording`, `stop_recording`
  and `mode` (the side switch: `Mode::Conversation`, `Mode::Call`).
- `Pocket::events`: what the device reports (`DeviceEvent`), including a recording
  already under way when the connection came up (`MCU&RT`).
- `Pocket::live_audio`: a recording as it streams, byte for byte the file it becomes.
- `agent`: keeps the device connected, shares the connection with other clients
  (in-process through `HubTransport`, and on Unix through a socket with
  `SocketTransport`), writes live copies, downloads each recording as it stops,
  reconnects with back-off, sets a drifted clock, and reports `AgentStatus` and
  `AgentEvent`.
- **Breaking:** `DeviceState` is `#[non_exhaustive]` and gains `Paused`; downloads and
  WiFi transfers return `Error::WrongState` while a recording is under way; new
  `Command` and `Message` variants.

### Command line (`pocket-voice-recorder-cli`)

- `pocket record start|pause|resume|stop|listen`, `pocket events`, and
  `pocket agent run|status|sync|release|reconnect`.
- `status` shows the side switch and the recording under way.
- While an agent runs, commands go through it; those that need the radio ask it to
  step aside.

### Menu bar app (`pocket-voice-recorder-tray`, macOS)

- Runs the agent instead of checking every 15 minutes (`POCKET_TRAY_INTERVAL` is gone):
  a red LED and the time while recording, amber when paused, faded out of reach.
- Start, pause, resume and stop recordings; download or delete each recording on the
  Pocket; set its clock; switch USB storage; disconnect for the phone app.
- Notifications for saved recordings, problems and a low battery.

## [0.1.0] - 2026-12-07

First release: a port of the device-facing parts of
[pocket-libre](https://github.com/shahcolate/pocket-libre) at
`2d2094e6f50d11d3be8ec59ca802e38f4fefe9aa`.

### Library (`pocket-voice-recorder`)

- The `APP&`/`MCU&` protocol as types, and a typed session: `Connection`, then `Pocket`
  once the session key is accepted.
- Status, clock, USB mode, listing, Bluetooth download with firmware 1.8.9's duplicate
  fragments removed, and confirmed deletion.
- Downloads retried on fresh connections; a refused key ends them at once.
- `Store`: the recordings folder with a sidecar per file (size, duration, SHA-256,
  transport), written atomically and synced; a folder per date, or flat (`Layout`).
- `sync` (download what is missing), `cleanup` (delete only what has a complete copy),
  `watch` (sync whenever the device is around) and `pair` (pair a reset device).
- WiFi transfer: the access point handshake, the TCP stream, and joining the device's
  network through NetworkManager, netsh, macOS `networksetup` or by hand, with the
  machine's network restored afterwards.
- `repair` for files saved by tools that kept firmware 1.8.9's duplicate fragments.
- GATT diagnostics: `explore`, `sniff`, `probe`.
- An advisory device lock, so two processes never share the one connection.
- Feature `ble` (btleplug) and feature `simulator`, an in-memory Pocket with scripted
  firmware quirks for tests.

### Command line (`pocket-voice-recorder-cli`)

- `pocket`: setup, config, scan, pair, status, time, usb, list, download, download-all
  (alias sync), delete, watch, wifi-transfer, wifi-discover, repair, doctor, explore,
  sniff, probe, completions.
- `--json` on every command, `--exec` after each saved recording, and exit codes 0, 1,
  2 and 130.
- Config at `$XDG_CONFIG_HOME/pocket-voice-recorder/config.toml`, with flag, environment
  and file precedence; `output.layout = "flat"` saves recordings without date folders.

### Menu bar app (`pocket-voice-recorder-tray`, macOS)

- `Pocket Tray`: the Pocket drawn in the menu bar, filled to its battery level; downloads new recordings every 15
  minutes, optionally deletes what has a verified copy, and lists battery, free space,
  firmware and recent recordings. Built with `cargo xtask tray-app`. Not published.

Differences from upstream are listed in [PORTING.md](PORTING.md#divergences).

[Unreleased]: https://github.com/jimmystridh/pocket-rs/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/jimmystridh/pocket-rs/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/jimmystridh/pocket-rs/releases/tag/v0.1.0
