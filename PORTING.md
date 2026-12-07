# Porting notes

This crate ports the device-facing parts of
[pocket-libre](https://github.com/shahcolate/pocket-libre) at the commit pinned in
[`upstream.toml`](upstream.toml). This file records where each upstream piece went, which
upstream tests have a Rust counterpart, and every deliberate difference in behaviour.

`cargo xtask porting-check` fails when an upstream test at the pinned commit is missing
from the [Tests](#tests) table, so the table is complete by construction.

## Divergences

Behaviour that differs from upstream on purpose. Each row says why.

| Area | Upstream | Here | Why |
|------|----------|------|-----|
| Retried download | A refused session key is retried like any failure. | A refused key ends the download at once (`Error::KeyRejected`). | The device never changes its mind about a key; retrying only costs three connections and six seconds. |
| Download records | One `.downloads.json` per date folder, `{size, duration_s}` or `{verified: false}`. | A sidecar per file, `<name>.mp3.json`: `{version, verified, size, duration_s, sha256, downloaded_at, transport}`. | No shared file for concurrent writers to race on, and room for a checksum. |
| Complete copy | Verified record, same size, same listed duration. | The same, plus the file's SHA-256 must match the sidecar. | A copy changed in place to the same size (a bad repair, a sync tool) no longer justifies deleting the device's original. |
| Device lock | None; two processes can fight over the one connection. | `DeviceLock`, an advisory file lock taken by every command that talks to the device. | A `watch` service and a manual run no longer interrupt each other's transfers. |
| Durability | The `.part` file is renamed into place. | The `.part` file and the sidecar are synced before their renames, and the folder after. | A power cut right after "Saved" cannot leave an empty file that its record calls complete. |
| Repair at the end of a file | A duplicate that is the last thing in the file (audio ending exactly on a 4096-byte block) is left, and counted as an unrepaired break. | It is removed. | Found by a property test; upstream's `_runs_past` needs a frame after the cut, and there is none at the end of the file. |
| Repair and its record | The recorded size moves to the new size if it matched the old one. | Size and SHA-256 move only if both matched the old file. | A copy changed since its download keeps a record that no longer matches it, so it never justifies a deletion. |
| macOS WiFi | `manual` only: the user joins the device's network by hand. | `networksetup` joins it, and `restore` removes it from the preferred networks and power-cycles WiFi so macOS rejoins its usual network. `manual` remains. | Since macOS 14.4 the current network's name is hidden from programs without location access, so it cannot be rejoined by name; a power-cycle lets macOS pick its preferred network itself. |
| WiFi download records | The path is marked unverified, the transfer streams to a `.part` file, and the size is recorded after. | The transfer is read into memory and saved through the same path as Bluetooth downloads, with a sidecar marked `transport: wifi`. | One write path for both transports; a recording is at most a few tens of MB. |
| Watch and a refused key | A refused key is a failed sync; the loop goes on retrying it every interval. | `watch` stops with `Error::KeyRejected`. | Waiting never makes the device accept a key, and a silent loop hides the problem. |
| Watch and other processes | None. | With a lock path, each sync holds the device lock; a round that finds it taken is skipped. | A manual `download-all` is not interrupted by the background watch. |
| Single download | `download` writes `<timestamp>.mp3` to the current folder, with no record and no listed duration to check against; `wifi-transfer --date` does the same. | Both look the recording up first and save into `<output dir>/<date>/` with a sidecar (or to `-o`, also with a sidecar). | The copy is checked against the listed duration, shows as downloaded in `list`, and can justify `delete --downloaded`. |
| Config | `~/.pocket-libre/config.toml`, with API and model settings. | `$XDG_CONFIG_HOME/pocket-voice-recorder/config.toml` (`%APPDATA%` on Windows), device, output and WiFi settings only, edited in place so comments survive. | The port is independent of upstream's install and has no transcription settings. |
| `config` command | `config --set key=value`. | `config show`, `path`, `get`, `set KEY VALUE`, `unset`; secrets shown by their last four characters. | Subcommands read better and validate the value before writing it. |
| Results | Rich text only. | `--json` on every command prints one JSON document on stdout (`watch`: one per line); notes and progress go to stderr. | Scripts and services can use the results. |
| After each download | `--process` transcribes and summarizes. | `--exec COMMAND` runs a shell command with `POCKET_FILE` and friends set; its failure is reported, never fatal. | Transcription is out of scope; a hook leaves it to the user's tools. |
| Exit codes | 1 on failure; Ctrl-C ends with Python's traceback or 130 in `wifi-transfer`. | 0, 1 on failure, 2 on a usage error, 130 on Ctrl-C, in every command. | One rule for scripts. |
| Ctrl-C while joining WiFi | Cleanup runs from the context manager's exit. | `WifiSession::new` and `begin` let the caller stop a start part way and still `close` it, which undoes whatever part ran (the temporary network profile is marked for removal before it is created). | Dropping a Rust future cannot run async cleanup, so the CLI selects on Ctrl-C itself and always closes the session. |
| `probe` default | Every writable characteristic gets sixteen raw payloads (`00`, `01`, …, `AT\r\n`), unauthenticated. | `APP&BAT` to the command characteristic after the session key, which the device answers; `--sweep` runs upstream's sweep, `--no-auth` skips the key, `--data` takes text or `0x` hex. | Unauthenticated, the command characteristic answers nothing, so upstream's default can only ever report silence there; the sweep is kept for undecoded firmware. |
| `sniff` | Subscribes to every characteristic that notifies, FFD2 included, and always writes the busiest stream to `sniff_dump.mp3` or `.raw` in the current folder. | Skips FFD2 unless `--uart`, and saves the busiest stream only with `--dump PATH`. Ctrl-C stops early and still prints the summary. | Subscribing to FFD2 drops the connection on firmware 1.8 (docs/protocol.md), and a diagnostic should not leave files behind unasked. |
| `explore` | Upstream's tree, then "Raw UUIDs" again as a flat list. | The tree only (with `--json` for a flat, machine-readable form); a one-byte Battery Level is shown as a percentage. | The JSON output serves copy-and-paste better than a second listing. |
