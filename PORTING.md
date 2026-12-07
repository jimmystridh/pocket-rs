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
