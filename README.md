# pocket-voice-recorder

Talk to a [Pocket](https://heypocket.com) AI voice recorder without the vendor app or its
cloud. Pair it, read its status, start, pause and stop recordings and listen to them as
they are made, download them over Bluetooth LE or the device's WiFi, and delete from the
device only what is safely on your disk. An agent (or the macOS menu bar app) keeps the
Pocket connected the way its phone app does.

This is a Rust port of the device-facing parts of
[pocket-libre](https://github.com/shahcolate/pocket-libre). It has two crates:

| Crate | What it is |
|-------|------------|
| [`pocket-voice-recorder`](crates/pocket-voice-recorder) | The library: the protocol, a typed session, downloads, the recordings folder, safe deletion, WiFi transfer. |
| [`pocket-voice-recorder-cli`](crates/pocket-voice-recorder-cli) | `pocket`, a command line built on it. |

Transcription, summaries and the web UI are out of scope; see [What is not here](#what-is-not-here).

```console
$ cargo install pocket-voice-recorder-cli
$ pocket setup
$ pocket download-all
```

## Contents

- [Requirements](#requirements)
- [Firmware compatibility](#firmware-compatibility)
- [Install](#install)
- [Setup](#setup)
  - [Pairing without the vendor app](#pairing-without-the-vendor-app)
  - [Getting your session key](#getting-your-session-key)
- [Use](#use)
  - [Freeing up space on the device](#freeing-up-space-on-the-device)
  - [After each download: `--exec`](#after-each-download---exec)
  - [For scripts: `--json` and exit codes](#for-scripts---json-and-exit-codes)
  - [Recording from here](#recording-from-here)
  - [Staying connected: the agent](#staying-connected-the-agent)
- [All commands](#all-commands)
- [Configuration](#configuration)
- [WiFi transfer](#wifi-transfer)
- [Menu bar app (macOS)](#menu-bar-app-macos)
- [Troubleshooting](#troubleshooting)
- [The library](#the-library)
- [What is not here](#what-is-not-here)
- [Tracking upstream](#tracking-upstream)
- [Legal](#legal)
- [License](#license)

## Requirements

- A Pocket recorder (`PKT01`; see [firmware compatibility](#firmware-compatibility)).
- Bluetooth LE: macOS (CoreBluetooth), Linux (BlueZ, through D-Bus) or Windows 10 and
  later (WinRT).
- The device's 16-character session key. `pocket pair` makes one for a freshly reset
  device; otherwise see [Getting your session key](#getting-your-session-key).
- To build: Rust 1.89 or newer. On Linux, the D-Bus headers (`libdbus-1-dev` and
  `pkg-config` on Debian and Ubuntu, `dbus-devel` on Fedora).

## Firmware compatibility

Check yours with `pocket status`. These results come from upstream's testing:

| | 1.3.3 | 1.7 | 1.8 |
|---|---|---|---|
| Scan, connect, authenticate | Works | Works | Works |
| Status, storage, file listing | Works | Works | Works |
| Bluetooth download (`download`, `download-all`, `watch`) | Works | Works | Works |
| WiFi access point handshake | Works | Works | Works |
| WiFi transfer (`wifi-transfer`) | Untested | Works (WiFi firmware V9) | Works (WiFi firmware V9) |

Bluetooth downloads run at tens of KB/s on 1.7 and 1.8 and 3 to 4 KB/s on 1.3.3.
`wifi-transfer` runs at about 1 MB/s. It refuses firmware other than 1.7 and 1.8 unless
you pass `--force`, and then restarts the access point for every file, which works on
both known versions.

Other firmware is untested. If you have some, the output of `pocket status` and
`pocket explore` in an issue would help.

## Install

From crates.io:

```console
$ cargo install pocket-voice-recorder-cli
```

From a checkout:

```console
$ git clone https://github.com/jimmystridh/pocket-rs
$ cd pocket-rs
$ cargo install --path crates/pocket-voice-recorder-cli
```

Either installs `pocket`. Shell completions: `pocket completions bash` (or `zsh`, `fish`,
`elvish`, `powershell`) prints a script for your shell. Man pages are in
[`docs/man`](docs/man).

## Setup

```console
$ pocket setup
```

It scans for your device, asks for its session key and where recordings should go, saves
all of that to the [config file](#configuration) (owner-only, mode 600), and connects
once to check the key. After that no command needs `--address` or `--key`.

On macOS the Bluetooth address is a per-machine UUID, not the device's MAC, and the
terminal you run `pocket` from needs Bluetooth permission (System Settings → Privacy &
Security → Bluetooth).

### Pairing without the vendor app

After a hardware reset the device takes the first session key it is sent and refuses
every other one from then on. `pocket pair` uses that to pair it with a new random key,
so you need neither the vendor app nor a packet capture:

1. Hardware-reset the Pocket: triple-click the side button (the LED blinks red), then
   press and hold it until the red blinking stops. The LED then pulses blue.
2. Make sure no phone is connected to it, then run:

```console
$ pocket pair
```

It finds the Pocket, saves the new key to the config **before** sending it (so a crash
half way can't lose a key the device has accepted), pairs, and checks the key works. A
config it replaces is kept next to it as `config.toml.<date-time>.bak`. `--new-key`
pairs with a key of your choice instead.

The vendor app can't connect to a device paired this way until the device is reset and
paired in the app again, which in turn locks out this key.

### Getting your session key

To keep using the vendor app alongside `pocket`, use the key the app pairs with. The
app sends it after pairing, so you capture it once:

- **Android, easiest.** The vendor app logs an analytics event containing `distinct_id`,
  a 28-character account ID whose **first 16 characters are the session key**:

  ```console
  $ adb logcat | grep -i distinct_id
  ```

- **Android, packet capture.** Enable *Bluetooth HCI snoop log* in Developer Options, set
  it to **Full**, restart Bluetooth, connect with the vendor app, then open
  `btsnoop_hci.log` in Wireshark and look for `APP&SK&`. The snoop log in an ordinary bug
  report truncates every packet to 15 bytes and is not enough.
- **macOS and iOS.** Capture with
  [PacketLogger](https://developer.apple.com/bluetooth/) (in Additional Tools for Xcode)
  while the vendor app connects, and search the trace for `APP&SK&`.

`pocket sniff` can't find it: it only sees what the device sends on its own connection,
and the key is something the app writes.

> The session key is per account, not per device, and its first 8 characters are the
> device's WiFi password. See [SECURITY.md](SECURITY.md).

## Use

```console
$ pocket status                    # battery, firmware, storage, state, the recording under way
$ pocket list                      # recordings, and which have a local copy
$ pocket download-all              # everything not downloaded yet (alias: sync)
$ pocket download --date 2026-12-01 --timestamp 20261201093000
$ pocket watch                     # stay running, download whenever the device is near
$ pocket wifi-transfer             # the same as download-all, at about 1 MB/s
```

Recordings go to `~/Pocket Recordings/<date>/<timestamp>.mp3` (or straight into the
folder, `<timestamp>.mp3`, with `output.layout = "flat"`): 16 kHz mono MP3, about
32 kbit/s. Each gets a sidecar, `<timestamp>.mp3.json`, holding the size the device
announced, its listed duration, a SHA-256, when and over which transport it came. A
download is **verified** when exactly the announced size arrived. Files are written to a
`.part` name, synced, then renamed, so a cut transfer never leaves a short file under
the final name; Bluetooth downloads that come back short are retried on a fresh
connection.

Only one program can hold the device's Bluetooth connection, so every device command
takes a lock first. A second `pocket` doesn't wait: it says which process holds the
device and exits 1. `watch` skips a round while another command has the device. While an
[agent](#staying-connected-the-agent) runs, commands go through it instead and never
need the lock.

### Freeing up space on the device

```console
$ pocket delete --downloaded
```

deletes from the device every recording with a **complete** local copy and keeps
everything else. Deleting can't be undone, so complete is strict: the copy is verified,
its size and SHA-256 still match its sidecar, and the device still lists the recording
with the same duration. It lists what it will delete and asks first (`--yes` skips the
question), and lists again afterwards to confirm each deletion.

`download-all`, `sync` and `wifi-transfer` take `--delete-after` to do the same once
they finish.

If another tool takes recordings out of the folder (a transcription inbox that archives
what it has processed, say), leave the sidecars: a verified `.mp3.json` whose `.mp3` has
gone counts as downloaded, so the recording is not fetched again, and `list` shows it as
`handed off`. It is never deleted from the device on the sidecar's word alone; run the
sync with `--delete-after` so each recording is deleted while its copy is still there. To delete one recording:
`pocket delete --date 2026-12-01 --timestamp 20261201093000`.

### After each download: `--exec`

`download`, `download-all`, `watch` and `wifi-transfer` take `--exec COMMAND`, a shell
command run after each saved recording. This is where transcription plugs back in:

```console
$ pocket watch --exec 'whisper-cli -m ~/models/base.en.bin -f "$POCKET_FILE"'
```

Its environment:

| Variable | Value |
|----------|-------|
| `POCKET_FILE` | The saved MP3's path |
| `POCKET_DATE` | The device's date folder, `YYYY-MM-DD` |
| `POCKET_TIMESTAMP` | The recording's name, `YYYYMMDDHHMMSS` |
| `POCKET_DURATION_S` | The duration the device listed, in seconds |
| `POCKET_SHA256` | The file's SHA-256 |
| `POCKET_VERIFIED` | `1` if exactly the announced size arrived, else `0` |
| `POCKET_TRANSPORT` | `ble` or `wifi` |

Hooks run one at a time in the background while downloads go on. Their output goes to
stderr. A failing hook is reported as a warning; it never stops the downloads or changes
the exit code.

### For scripts: `--json` and exit codes

Every command takes `--json` and then prints one JSON document on stdout (`watch` prints
one per line, as things happen). Notes, warnings and progress always go to stderr.

| Exit code | Meaning |
|-----------|---------|
| 0 | Success |
| 1 | Failure, including any recording that could not be saved or deleted (a failing `--exec` hook is only a warning) |
| 2 | Usage error |
| 130 | Interrupted with Ctrl-C (after cleaning up) |

`-v` logs what happens and `-vv` the protocol itself, both to stderr. `POCKET_LOG` takes
a [`tracing` filter](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html)
instead, such as `POCKET_LOG=pocket_voice_recorder=trace`.

### Recording from here

The Pocket can be driven like its phone app does it. A recording is made in the mode the
side switch is in: conversation (named `YYYYMMDDHHmmss`) or call (`PH` + `YYMMDDHHmmss`).

```console
$ pocket record start              # Recording 20261208003703 (conversation mode).
$ pocket record pause
$ pocket record resume
$ pocket record stop
$ pocket record listen -o now.mp3  # the recording as it is made, until it stops
$ pocket events                    # what the device reports: started, paused, the switch
```

While it records, the device streams the recording to a connected client, byte for byte
the file it becomes, pauses included. `record listen` writes that stream to stdout or a
file, waiting for a recording to start if none is under way; with an agent running,
`--from-start` begins with what the agent has already heard. Downloads wait until the
recording stops: the stream and a download share one characteristic.

### Staying connected: the agent

`pocket agent run` keeps the Pocket connected as the phone app does, and so does the menu
bar app, which runs the same agent. It:

- follows what the device reports, and asks for the battery every 30 seconds;
- writes each recording as it streams to a live copy in
  `$XDG_STATE_HOME/pocket-voice-recorder/live/`, for whatever wants it before the
  recording ends;
- downloads the recording when it stops, and removes the live copy once the download is
  verified (a live copy whose download failed is kept);
- syncs whatever else is new when the device connects, and with `--delete-after` deletes
  what has a verified copy;
- sets the device clock when it has drifted by more than a minute;
- reconnects when the device comes back: at once, then every 5 seconds for a minute,
  every 30 seconds for ten, then every 2 minutes (every 5 seconds while a recording was
  under way), and also when it stops answering;
- reads the address and session key again before each try, so a new `pocket pair` or
  `pocket setup` takes effect without a restart.

While it runs, other `pocket` commands reach the device through its socket
(`agent.sock` beside the device lock), so `pocket status` or `pocket record stop` work
alongside it. Commands that need the radio itself (`scan`, `pair`, `wifi-transfer`, the
diagnostics) ask it to step aside for as long as they run. `pocket agent status` shows
what it knows, `pocket agent sync` downloads now, and `pocket agent release` lets go of
the device so the phone app can connect, until `pocket agent reconnect`.

## All commands

| Command | What it does |
|---------|--------------|
| `setup` | Find the device, ask for its session key and output folder, save them. |
| `config` | `show` (secrets shown by their last four characters), `path`, `get`, `set`, `unset`. |
| `scan` | Look for Bluetooth devices nearby; Pockets are marked. |
| `pair` | Pair a freshly reset Pocket with a new session key. |
| `status` | Battery, firmware, storage, state, the side switch and the recording under way. `--sync-time` also sets the clock. |
| `record` | `start`, `pause`, `resume`, `stop` a recording; `listen` to it as it is made. |
| `events` | Follow what the device reports until interrupted. |
| `agent` | `run` the agent here; ask a running one for its `status`, to `sync`, `release` the device or `reconnect`. |
| `time sync` | Set the device clock to this machine's. |
| `usb [on\|off]` | Show or switch USB mass storage mode. |
| `list` | The recordings on the device, and the state of each local copy. |
| `download` | One recording over Bluetooth. |
| `download-all`, `sync` | Every recording not downloaded yet, over Bluetooth. |
| `delete` | One recording, or with `--downloaded` every one with a complete local copy. |
| `watch` | Download new recordings whenever the device is around, until stopped. |
| `wifi-transfer` | Download over the device's WiFi at about 1 MB/s. |
| `wifi-discover` | Sweep the device's access point for listening ports (a diagnostic). |
| `repair` | Remove firmware 1.8.9's duplicated fragments from recordings saved by other tools. |
| `doctor` | Check the setup and say what to fix. `--connect` also authenticates. |
| `explore` | List the device's GATT services and characteristics. |
| `sniff` | Print every notification the device sends for a while. |
| `probe` | Write to a characteristic and print what comes back. |
| `completions` | Print a shell completion script. |

Every flag of every command is in [docs/cli.md](docs/cli.md), generated from the CLI
itself, and in `pocket <command> --help`.

## Configuration

The config file is `$XDG_CONFIG_HOME/pocket-voice-recorder/config.toml`, which is
`~/.config/pocket-voice-recorder/config.toml` when `XDG_CONFIG_HOME` is unset (on macOS
too) and `%APPDATA%\pocket-voice-recorder\config.toml` on Windows. `--config` or
`POCKET_CONFIG` names another file; `pocket config path` prints the one in use.

```toml
[device]
address = "12345678-90AB-CDEF-1234-567890ABCDEF"   # a UUID on macOS, a MAC elsewhere
session_key = "ABCDEFGH12345678"

[output]
directory = "~/Pocket Recordings"

[wifi]
backend = "auto"      # auto, networkmanager, netsh, networksetup or manual
iface = "wlan0"       # optional; the first WiFi interface otherwise
```

Each value comes from the first of: its flag, its environment variable, the file, the
default.

| Key | Flag | Environment | Default |
|-----|------|-------------|---------|
| `device.address` | `--address` | `POCKET_ADDRESS` | none: `setup` or `pair` |
| `device.session_key` | `--key` | `POCKET_SESSION_KEY` | none |
| `output.directory` | `--output-dir` | `POCKET_OUTPUT_DIR` | `~/Pocket Recordings` |
| `output.layout` | | `POCKET_OUTPUT_LAYOUT` | `dated`: a folder per date; `flat`: none |
| `wifi.backend` | `--wifi` | | `auto` |
| `wifi.iface` | `--iface` | | the first WiFi interface |

`pocket config set` checks a value before writing it and keeps the file's comments and
layout. The file is written atomically, readable by its owner only. Prefer it or the
environment to `--key`: a key on the command line shows in the process list.

The device lock lives in `$XDG_STATE_HOME/pocket-voice-recorder/device.lock`
(`~/.local/state/...`, or `%LOCALAPPDATA%` on Windows); who holds it is noted beside it
in `device.lock.holder`.

## WiFi transfer

On firmware 1.7 and 1.8 the device can raise a WiFi access point and serve recordings
over it at about 1 MB/s. An hour of audio (about 14 MB) takes 15 to 20 seconds instead
of many minutes.

```console
$ pocket wifi-transfer                         # every recording not downloaded yet
$ pocket wifi-transfer --since 2026-12-01      # only recent ones
$ pocket wifi-transfer --date 2026-12-01 --timestamp 20261201093000
```

What it does:

1. Connects over Bluetooth and authenticates. It checks the firmware (1.7 or 1.8) and the
   battery (above 10%).
2. Raises the device's access point and moves **this machine's WiFi** onto it. The
   network is hidden and WPA2-protected; its password is the first 8 characters of the
   session key.
3. Requests each recording as a Bluetooth transfer and switches it to WiFi, as the
   vendor app does, then saves it. The device serves two files per access point session
   on 1.8 and one on 1.7, so the access point is restarted in between (about 15 seconds
   each time).
4. Lowers the access point and puts this machine back on its usual network, also after
   errors and Ctrl-C.

How this machine joins (`--wifi`, or `wifi.backend` in the config):

| Backend | Platform | How |
|---------|----------|-----|
| `networkmanager` | Linux | A temporary `nmcli` profile, `pocket-voice-recorder`, that doesn't take the default route. |
| `netsh` | Windows | A temporary WLAN profile, `pocket-voice-recorder`. |
| `networksetup` | macOS | Joins the network, then removes it from the preferred networks and turns WiFi off and on so macOS rejoins its usual network. |
| `manual` | All | Prints the network's name and password and waits while you join it. |

`auto` picks the first one for your platform.

Caveats:

- **While it runs, this machine has no internet over WiFi.** With Ethernet you keep
  internet over the cable.
- **The temporary profile holds the access point's password while it exists.** It is
  removed when the command ends. A hard kill (`kill -9`, a power cut) can leave it
  behind: remove it with `nmcli connection delete pocket-voice-recorder` or
  `netsh wlan delete profile name=pocket-voice-recorder`.
- **Close the vendor app first.** The device takes one Bluetooth connection at a time.

How the transfer works on the wire is in
[docs/protocol.md](docs/protocol.md#wifi-transfer-fast--decoded-on-firmware-18).

## Menu bar app (macOS)

`Pocket Tray` sits in the menu bar as a small drawing of the Pocket, filled from the
bottom to its battery level, and runs the [agent](#staying-connected-the-agent): it
stays connected and follows the device the way its phone app does. While the Pocket
records, the drawing's LED glows a dark red with the time beside it; paused, the LED
turns amber and the time stops; out of reach, the drawing fades.

![The Pocket Tray menu, open on a connected Pocket](docs/images/tray-menu.png)

Click it for:

- what the Pocket is doing: the recording under way with its name and live copy, or
  whether it is connected or Bluetooth is off; battery, free space, the side switch, USB storage, firmware;
- **Start**, **Pause**, **Resume** and **Stop recording**;
- what it is doing, or how the last sync went; **Sync now**;
- **Download over WiFi**, which gets everything not downloaded yet [over the Pocket's
  WiFi](#wifi-transfer), in about 2 minutes for a 5-hour recording that takes Bluetooth
  27. This Mac is offline meanwhile, so the app only does it when asked;
- **Recent recordings**: the last ten downloads (click one to show it in Finder);
- **Recordings on the Pocket**: each one to download (again) or delete (it asks first);
- **Set the Pocket's clock now**, **USB storage**, and **Delete from the Pocket after
  download** (the same rule as `delete --downloaded`);
- **Open recordings folder**, and **Disconnect, so the phone app can connect**, or
  **Reconnect** while it isn't connected;
- **Open at login**, which adds it to System Settings › General › Login Items (macOS 13
  or later).

It notifies when a recording is saved (click to show it in Finder), when an hour of audio
or more waits on the Pocket (click to download it over WiFi; Bluetooth gets it
otherwise), when something goes wrong, and when the battery falls below 15% and 5%.

It uses the `pocket` configuration (run `pocket setup` first). While it runs, `pocket`
commands go through it, so the two never fight over the device. Build and install it,
open it, then tick **Open at login** in its menu:

```console
$ cargo xtask tray-app --install ~/Applications
$ open ~/Applications/"Pocket Tray.app"
```

macOS asks for Bluetooth access, for notifications, and for the recordings folder if it
is in Documents; a rebuilt app may ask again. Its choices and the device as last seen
are kept in `$XDG_STATE_HOME/pocket-voice-recorder/tray.json`.

## Troubleshooting

Run `pocket doctor --connect` first. It checks the config, the folder, the WiFi tool, the
Bluetooth adapter, that the device is advertising and that the key works, and says what
to fix. It never prints the session key.

**`pocket scan` finds nothing.** The device must be on and not connected to anything
else: it accepts one Bluetooth connection, so force-quit the vendor app. On macOS, give
your terminal Bluetooth permission. On Linux, `bluetoothd` must be running and your user
usually needs to be in the `bluetooth` group.

**Authentication fails.** The key is per account. A key captured from one phone works
for every device on that account, but it changes if you sign in as someone else, and
a device paired with `pocket pair` refuses the app's key (and the other way around).
Keys are 16 letters and digits.

**The device stopped responding over Bluetooth after a WiFi command.** Seen on firmware
1.8 ([pocket-libre#4](https://github.com/shahcolate/pocket-libre/issues/4)). Power-cycle
it: hold the power button until it switches off, then turn it back on. Recordings are
safe on its internal storage.

**The device isn't found right after a WiFi transfer.** Give it up to a minute; right
after a session it sometimes drops new connections.

**`wifi-transfer` can't join the network.** The access point is hidden, so it never
shows in a WiFi scan; that is expected. On Linux, check that NetworkManager manages
your WiFi interface (`nmcli device`) or pick one with `--iface`. As a fallback,
`--wifi manual` lets you join it yourself (on macOS: **Other Network…** in the WiFi
menu).

**Pairing a reset Pocket fails on Linux.** Older BlueZ needs `Experimental = true` under
`[General]` in `/etc/bluetooth/main.conf`, then a restart of `bluetoothd`.

**A download came back short.** The device sometimes drops a transfer; `download` retries
on a fresh connection. If it keeps happening, move closer and close the vendor app.

**Recordings tick about once a second (firmware 1.8.9).** Tools that saved Bluetooth
downloads without removing firmware 1.8.9's duplicated fragments (pocket-libre before
[#42](https://github.com/shahcolate/pocket-libre/issues/42)) left one in every 4 KB.
`pocket repair ~/"Pocket Libre"` fixes them in place, keeps each original as
`<name>.mp3.orig`, and leaves healthy files alone; `--dry-run` shows what it would do.
Downloads made by `pocket` never have them.

## The library

```rust,no_run
use pocket_voice_recorder::{Pocket, SessionKey, ble::BleTransport};

#[tokio::main]
async fn main() -> pocket_voice_recorder::Result<()> {
    let transport = BleTransport::new().await?;
    let key: SessionKey = "ABCDEFGH12345678".parse()?;
    let pocket = Pocket::connect(&transport, "12345678-90AB-CDEF-1234-567890ABCDEF", &key).await?;
    println!("battery: {}%", pocket.battery().await?);
    for recording in pocket.recordings().await? {
        println!("{recording}");
    }
    pocket.close().await;
    Ok(())
}
```

It is async on tokio and never prints: long operations report through callbacks, and it
logs through `tracing`. Feature `ble` (on by default) is the real radio through btleplug;
feature `simulator` adds an in-memory Pocket for your own tests. The
[API docs](https://docs.rs/pocket-voice-recorder) and [examples](crates/pocket-voice-recorder/examples)
show the rest, and [docs/architecture.md](docs/architecture.md) how it fits together.

## What is not here

Upstream also transcribes with Whisper, labels speakers, summarizes with language models,
searches transcripts and serves a web UI. None of that is ported: this project stops
once an MP3 is on disk, and `--exec` hands it to whatever you use next. Upstream's
`capture` (which predates the decoded protocol) and `convert` (raw PCM to WAV) are
dropped too. [docs/decisions.md](docs/decisions.md) has the reasoning.

Where the port behaves differently from upstream on purpose, for example sidecars instead
of `.downloads.json` and a checksum in the "complete copy" rule,
[PORTING.md](PORTING.md#divergences) lists it with the reason.

## Tracking upstream

[`upstream.toml`](upstream.toml) pins the upstream commit this was reviewed against.
`cargo xtask upstream` lists what changed upstream since, sorted into in and out of
scope, and [CONTRIBUTING.md](CONTRIBUTING.md#resyncing-with-upstream) walks through a
resync. [PORTING.md](PORTING.md) maps every in-scope upstream test to its Rust
counterpart, and CI fails if one is missing.

## Legal

This project reverse-engineers a Bluetooth protocol for personal interoperability. It
circumvents no DRM because there is none: the audio is unencrypted MP3. It is not
affiliated with or endorsed by the maker of the Pocket. You own your device and your
recordings.

## License

MIT, as upstream. See [LICENSE](LICENSE).
