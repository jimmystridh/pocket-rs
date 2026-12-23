# Architecture

How the crates fit together, for anyone changing them. What the device does on the
wire is in [protocol.md](protocol.md); why things are the way they are is in
[decisions.md](decisions.md).

```text
pocket (CLI)          commands/*  ── Ctx (config, lock, connect, Route) ── Ui, Prompter, Platform
Pocket Tray (macOS)   app ── agent::Agent, AgentHandle ── menu, icon, notify
                          │
pocket-voice-recorder     ▼
  agent            Agent ── hub::Hub (one link, VirtualLinks) ── socket (Unix clients)
  workflows        download::fetch  sync  cleanup  watch  pair  wifi::WifiSession  repair
                          │            │       │                     │
  state                   │          store::Store (folder + sidecars)  wifi::host::HostWifi
                          ▼                                          wifi::receive (TCP)
  session          Connection ──(session key)──▶ Pocket  ── BleTransfer, Listing,
                                                           events, live_audio, recording control
                          │
  protocol         Command (APP&…)   Message (MCU&…)   uuids, audio and WiFi constants
                          │
  seam             Transport ─▶ Link        GattTransport ─▶ GattLink   (gatt diagnostics)
                    ├─ ble::BleTransport (btleplug)
                    └─ sim::SimulatedPocket (feature "simulator")
```

## The library, bottom up

**`protocol`** is the wire format as types and nothing else: `Command` renders the
`APP&…` text the app writes, `Message` parses the `MCU&…` replies, and `uuids` holds the
GATT layout. Parsing never panics on any input (property-tested); anything unknown
becomes `Message::Other`.

**`link`** is the seam to the radio. A `Transport` scans and opens `Link`s; a link writes
commands, switches the audio subscription, and delivers everything the device sends as
`LinkEvent`s on one channel, in order. Two implementations: `ble::BleTransport` on
btleplug, and `sim::SimulatedPocket`, a device in memory. All protocol logic is written
against the traits, so it is all tested against the simulator. `gatt` has a second,
lower seam (`GattTransport`, `GattLink`) for the diagnostics that need raw
characteristics: `explore`, `sniff`, `probe`.

**`session`** is one connection, as a typestate. `Connection::open` gives a connection
that can only send the session key; `login` returns a `Pocket` once the device answers
`MCU&SK&OK`. Commands that need the key exist only on `Pocket`, so code can't forget to
authenticate. The session keeps every reply with its arrival time, and each command
waits for its reply from a `Mark` taken before it was sent, so a reply that arrives
early is never missed and a late one from an earlier command is never mistaken for it.
`Listing` assembles the paged `MCU&F`/`MCU&LIST` replies and knows when a listing is
complete. `recording` adds what the phone app does with a recording: start, pause,
resume and stop it, `events` (each `DeviceEvent` the device reports, read from the same
reply log), and `live_audio`, the audio notifications that no download is consuming. `BleTransfer` receives a recording's audio notifications, removes firmware
1.8.9's duplicated block tails (`BlockDeduper`) and reports progress.

**Workflows** hold upstream's safety rules, each over fresh connections:

- `download::fetch` downloads one recording with retries, a new connection per attempt,
  and says whether exactly the announced size arrived ("verified"). A refused key ends it
  at once.
- `store::Store` is the recordings folder. `save_recording` writes `<date>/<name>.mp3`
  (`<name>.mp3` with `Layout::Flat`)
  through a synced `.part` file and an atomic rename, with a sidecar
  `<name>.mp3.json` (`Sidecar`: size, duration, SHA-256, time, transport).
  `has_complete_copy` is the rule deletion trusts: verified, size and hash still match, and the duration
  matches what the device lists now.
- `sync` downloads whatever the store doesn't have; `cleanup` finds what has a complete
  copy, deletes it and lists again to confirm; `watch` loops `sync` whenever the device
  advertises; `pair` pairs a reset device with a new key.
- `wifi::WifiSession` raises the access point over Bluetooth, moves the host onto it
  through a `HostWifi` backend (NetworkManager, netsh, networksetup, manual), and pulls
  files over TCP (`wifi::receive`). `new`, `begin` and `close` are separate so the caller
  can stop a start part way (Ctrl-C) and still undo exactly what ran; `close` always
  restores the host's network.
- `repair` fixes files saved by tools that kept firmware 1.8.9's duplicates.
- `lock::DeviceLock` is an advisory file lock, so two processes never fight over the one
  connection the device allows.

**`agent`** keeps one connection open, as the phone app does. `hub::Hub` owns the real
link and hands out `VirtualLink`s through `HubTransport`, which is a `Transport` like any
other, so `fetch`, `download_each` and `cleanup` run over the shared connection
unchanged. The hub answers the session key itself (the device sees it once), replays
`MCU&RT` to a client that joins during a recording, and makes writes take turns: a
client holds the device from its first write until it disconnects. `Agent::run` finds
and connects (holding the `DeviceLock` only while it works the device), follows events,
writes the live copy (`live::LiveCopy`), syncs after each recording, and reconnects with
`Retry`'s back-off; `AgentHandle` reads its `AgentStatus`, subscribes to `AgentEvent`s
and steers it. On Unix, `socket::serve` shares it with other processes over a Unix
socket, framed as a link (connect, writes, replies, audio) plus requests; on the other
side `SocketTransport` is again a `Transport`.

`AgentHandle::download_over_wifi` (`over_wifi`) runs a `wifi::WifiSession` in the agent's
place: it takes a lease, connects through the real transport, downloads what the store
lacks, and always puts the host's WiFi back before the agent connects again and syncs what
is left over Bluetooth. It takes the machine offline, so the agent never starts it itself.

A turn can last as long as a download, so the agent's loop never waits for the device:
what it asks runs in tasks, and it can be told to let go or quit in any state. A session
takes its turn (`Link::take_turn`) before it marks where its replies begin, so an answer
to another client is never taken for its own.

Workflows report through event callbacks (`FetchEvent`, `SyncEvent`, …) and log through
`tracing`; nothing in the library prints. Errors are one `Error` enum with variants a
caller can act on (`KeyRejected`, `DeviceNotFound`, `Locked`, `NoReply`, …).

## The command line

`main.rs` is thin: it sets up tracing, the terminal `Ui` and prompts, a tokio runtime and
`RealPlatform`, and calls `pocket_voice_recorder_cli::run`. Everything else is in the
library part of the crate, so tests call `run` in-process.

- `cli.rs` is the clap definition; `cargo xtask docs` renders it to `docs/cli.md` and the
  man pages.
- `config.rs` resolves settings (flag, then environment, then file, then default) and
  edits the file with `toml_edit` so comments survive. It writes atomically with mode
  600.
- `platform.rs` is the CLI's seam: `Platform` hands out the transport, the host WiFi
  backend, the TCP dialer, the `System` (running programs, routing) and the Ctrl-C
  future. `RealPlatform` is the machine; tests use the simulator.
- `ui.rs` writes results to stdout (or JSON with `--json`) and everything else to stderr,
  with progress bars only on a terminal. `prompt.rs` asks questions through a
  `Prompter`; tests script the answers.
- `commands/` has one module per group of commands. Each takes a `Ctx` (settings, the
  store, the lock, connecting) and returns an `Exit`.
- `route.rs` picks the way to the device: when an agent answers on its socket, `Ctx`
  connects through it (`Route::Agent`) and takes no lock; otherwise it uses the
  platform's Bluetooth (`Route::Direct`). Commands that need the radio itself call
  `Ctx::step_aside`, which holds a lease that keeps the agent away until they exit.
- `hook.rs` runs `--exec` after each saved recording, one at a time in a background
  task.

Every command that runs for a while selects on `Platform::interrupted()`, cleans up
(restoring WiFi, removing `.part` files, releasing the lock) and exits 130.

## The menu bar app

`crates/pocket-voice-recorder-tray` (`pocket-tray`, macOS) reads the CLI's
configuration through `pocket_voice_recorder_cli::configured`, then runs the library's
`Agent` on a tokio runtime and serves its socket, so `pocket` commands go through it.
A task posts each `AgentStatus` to the main queue (every second while recording, for
the time beside the icon), where `app::Ui` redraws the `tray-icon` menu and the device
drawn by `icon::render`: a template image when idle or out of reach, coloured (with the
card drawn to suit the menu bar's appearance) while recording or paused. Menu clicks run
on the runtime through `AgentHandle::pocket` and the hub's transport. `notify` posts
notifications through UserNotifications; its delegate is the only unsafe code in the
workspace. The menu text, the history (read from sidecars) and the icon are
platform-independent and tested; the agent itself is tested in the library against the
simulator.

## Tests

- Library: unit and property tests beside the code, and workflow tests against the
  simulator, whose `Faults` reproduce known firmware behaviour (dropped links, stalls,
  truncated listings, duplicated block tails, ignored WiFi commands, missing end
  markers).
- CLI: in-process runs of `pocket` with a temporary home, a simulated device and
  scripted prompts, checking output, exit code, the device and the files.
- Everything runs on tokio's paused clock, so the many protocol timeouts cost nothing.
- Hardware tests are ignored unless `POCKET_HW=1`.

[PORTING.md](../PORTING.md) maps each upstream test to the tests that cover it.
