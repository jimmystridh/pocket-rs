# Contributing

Thanks for helping. You don't need a Pocket: almost everything is tested against a
simulated one.

## What helps most

1. **Reports from other firmware.** Run `pocket status` and `pocket explore --json` and
   open an issue with the output. `pocket wifi-transfer --force` on firmware other than
   1.7 and 1.8, and whether the files arrived, is especially useful.
2. **Protocol corrections.** Capture with PacketLogger (macOS) or a full Android HCI
   snoop log and say where reality differs from [docs/protocol.md](docs/protocol.md).
3. **Upstream fixes.** [pocket-libre](https://github.com/shahcolate/pocket-libre) moves
   on; porting its device-side fixes keeps this useful. See
   [Resyncing with upstream](#resyncing-with-upstream).

## Development setup

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on first use. On
Linux btleplug needs the D-Bus headers: `sudo apt-get install libdbus-1-dev pkg-config`
(Debian, Ubuntu) or `sudo dnf install dbus-devel pkgconf` (Fedora).

```console
$ git clone https://github.com/jimmystridh/pocket-rs
$ cd pocket-rs
$ cargo test --workspace --all-features
```

## Checks

CI runs these on Linux, macOS and Windows; run them before you open a pull request:

```console
$ cargo fmt --all --check
$ cargo clippy --workspace --all-targets --all-features -- -D warnings
$ cargo test --workspace --all-features
$ RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
$ cargo xtask docs --check          # docs/cli.md and the man pages are current
$ cargo xtask porting-check         # every upstream test has a PORTING.md row
```

A separate CI job builds both crates with the oldest supported Rust, the workspace's
`rust-version`. If you use a newer language or library feature, raise it there and say
so in the changelog.

## Tests

- **Library unit tests** sit next to the code: a `mod tests` at the end of the module,
  or for large ones a `tests.rs` beside it (`session/tests.rs` for `session.rs`). Parsers of device input also have property
  tests (proptest) checking they never panic or produce an unsafe path.
- **The simulator**, `sim::SimulatedPocket` (feature `simulator`), is an in-memory Pocket
  that speaks the protocol, keeps recordings, and can be told to misbehave through
  `Faults`: dropped and stalled links, truncated listings, silent logins, ignored
  deletes, firmware 1.8.9's duplicated fragments, slow or failed connects, missing WiFi
  end markers. It also simulates the WiFi side (the host's
  network and the transfer socket). Use it for anything that talks to the device.
- **CLI tests** in `crates/pocket-voice-recorder-cli/src/tests/` run the real `pocket`
  in-process: arguments in; stdout, stderr, exit code, prompts asked, the device's state
  and the files on disk out. Each gets a temporary home and config. See `tests/mod.rs`
  for `Env` and `Run`.
- **Time.** Tests run on tokio's paused clock (`#[tokio::test(start_paused = true)]`), so
  timeouts, retries and waits are instant and deterministic. Prefer it to real sleeps.
- **Hardware tests** are `#[ignore]`d and only talk to a real device when `POCKET_HW=1`.
  Put `POCKET_ADDRESS` and `POCKET_SESSION_KEY` in `hw.env` (git-ignored), then:

  ```console
  $ set -a; . ./hw.env; set +a
  $ POCKET_HW=1 cargo test -p pocket-voice-recorder --test hardware -- --ignored --test-threads 1
  ```

  They only read from the device. Nothing in the suite deletes, pairs or switches WiFi
  on real hardware.

When you fix a bug, add a test that fails before the fix. If the bug is a device quirk,
teach the simulator the quirk first.

## Code style

- `rustfmt` and `clippy::pedantic` (see `[workspace.lints]`); `unsafe` is forbidden.
- The library never prints; it reports through callbacks and `tracing`. Every public
  item is documented (`missing_docs` is denied).
- Prefer names and types that explain themselves to comments; comment why, not what.
- Errors say what went wrong and, where there is one, what to do about it.

## Pull requests

- Keep the diff to one concern.
- Conventional commit subjects: `fix(wifi): restore the network after a timeout`.
- Add a line to [CHANGELOG.md](CHANGELOG.md) under "Unreleased" for anything a user would
  notice.
- If you change a command or flag, run `cargo xtask docs` and commit the regenerated
  `docs/cli.md` and `docs/man/`.
- If you change behaviour that upstream has, either match upstream or add a row to
  [PORTING.md](PORTING.md#divergences) saying why not.

## Resyncing with upstream

This is a port of [pocket-libre](https://github.com/shahcolate/pocket-libre), pinned at
the commit in [`upstream.toml`](upstream.toml). Its `[scope]` lists which upstream paths
matter here (`in`) and which are deliberately ignored (`out`), and `[map]` says where
each in-scope file landed. [PORTING.md](PORTING.md) records each divergence and maps every
in-scope upstream test to the Rust tests that cover it.

1. **See what changed.**

   ```console
   $ cargo xtask upstream
   ```

   It fetches upstream into `.upstream-cache/` (git-ignored) and lists each commit since
   the pin. Commits marked `*` touch in-scope files; each file is shown with where it
   landed here. Paths in neither scope list are reported as `UNKNOWN`: add them to `in`
   or `out` in `upstream.toml`.

2. **Read the in-scope diffs.**

   ```console
   $ cargo xtask upstream --diff
   ```

3. **Port each relevant change.** For each upstream commit:
   - Port the fix or feature, with tests. Where upstream added a test, port it (or say
     why not) and add its row to the Tests table in PORTING.md.
   - If the change touches behaviour listed under Divergences, decide whether the
     divergence still holds and update its row.
   - If upstream's PROTOCOL.md changed, apply the same change to `docs/protocol.md`
     outside our marked blocks.
   - Changes to transcription, the web UI and the rest of the `out` list need nothing.

4. **Check the test map.**

   ```console
   $ cargo xtask porting-check
   ```

   It fails, listing them, when an upstream test at the pinned commit has no row in
   PORTING.md. Run it after the bump too, since the pin decides which tests it reads.

5. **Move the pin** once everything up to a commit is ported:

   ```console
   $ cargo xtask upstream --bump              # to upstream's head
   $ cargo xtask upstream --bump <commit>     # or to a reviewed commit
   ```

   Update the "Last reviewed" line at the top of PORTING.md, run `porting-check` and the
   full checks, and commit the port and the bump together, for example
   `feat: sync with upstream 1a2b3c4`, listing the upstream commits in the body.

Use `--offline` with `upstream` or `porting-check` to work from the cached clone without
fetching.

## Releasing

1. Move "Unreleased" in CHANGELOG.md to a version and date; set `version` in the
   workspace `Cargo.toml` (and in the library dependency there).
2. Run every check above, and `cargo xtask secrets`, which searches the tree and history
   for this machine's session key and device address.
3. Tag `vX.Y.Z`, then publish the library first:
   `cargo publish -p pocket-voice-recorder`, then
   `cargo publish -p pocket-voice-recorder-cli`.
