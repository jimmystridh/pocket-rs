# Porting notes

This crate ports the device-facing parts of
[pocket-libre](https://github.com/shahcolate/pocket-libre) at the commit pinned in
[`upstream.toml`](upstream.toml). This file records where each upstream piece went, which
upstream tests have a Rust counterpart, and every deliberate difference in behaviour.

Last reviewed against upstream `2d2094e` (2026-12-07).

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
| WiFi transfer that stops part way | The file fails; only a connection dropped before any data is tried again. | It is tried once more on a fresh access point, as the next file would be, and the error says how much went missing if the device sent its end marker. | Seen on firmware 1.8: 493 bytes of a 14.9 MB file never arrived. Another try takes a minute; Bluetooth takes many. |
| Watch and a refused key | A refused key is a failed sync; the loop goes on retrying it every interval. | `watch` stops with `Error::KeyRejected`. | Waiting never makes the device accept a key, and a silent loop hides the problem. |
| Watch and other processes | None. | With a lock path, each sync holds the device lock; a round that finds it taken is skipped. | A manual `download-all` is not interrupted by the background watch. |
| Single download | `download` writes `<timestamp>.mp3` to the current folder, with no record and no listed duration to check against; `wifi-transfer --date` does the same. | Both look the recording up first and save into `<output dir>/<date>/` with a sidecar (or to `-o`, also with a sidecar). | The copy is checked against the listed duration, shows as downloaded in `list`, and can justify `delete --downloaded`. |
| Handed-off copies | A recording whose file is gone is downloaded again, sidecar or not. | A verified sidecar whose file is gone counts as downloaded: it is not fetched again, and still never justifies deleting from the device. An unverified one is fetched again. | A tool that takes recordings out of the folder (a transcription inbox that archives what it processed) would otherwise get every recording again at each sync. |
| Folder layout | Always `<output dir>/<date>/<timestamp>.mp3`. | The same by default; `output.layout = "flat"` (or `POCKET_OUTPUT_LAYOUT=flat`) saves `<output dir>/<timestamp>.mp3`. | A folder another tool watches (a transcription inbox, say) often does not look into subfolders, and the names carry the date already. |
| Config | `~/.pocket-libre/config.toml`, with API and model settings. | `$XDG_CONFIG_HOME/pocket-voice-recorder/config.toml` (`%APPDATA%` on Windows), device, output and WiFi settings only, edited in place so comments survive. | The port is independent of upstream's install and has no transcription settings. |
| `config` command | `config --set key=value`. | `config show`, `path`, `get`, `set KEY VALUE`, `unset`; secrets shown by their last four characters. | Subcommands read better and validate the value before writing it. |
| Results | Rich text only. | `--json` on every command prints one JSON document on stdout (`watch`: one per line); notes and progress go to stderr. | Scripts and services can use the results. |
| After each download | `--process` transcribes and summarizes. | `--exec COMMAND` runs a shell command with `POCKET_FILE` and friends set; its failure is reported, never fatal. | Transcription is out of scope; a hook leaves it to the user's tools. |
| Exit codes | 1 on failure; Ctrl-C ends with Python's traceback or 130 in `wifi-transfer`. | 0, 1 on failure, 2 on a usage error, 130 on Ctrl-C, in every command. | One rule for scripts. |
| Ctrl-C while joining WiFi | Cleanup runs from the context manager's exit. | `WifiSession::new` and `begin` let the caller stop a start part way and still `close` it, which undoes whatever part ran (the temporary network profile is marked for removal before it is created). | Dropping a Rust future cannot run async cleanup, so the CLI selects on Ctrl-C itself and always closes the session. |
| `probe` default | Every writable characteristic gets sixteen raw payloads (`00`, `01`, …, `AT\r\n`), unauthenticated. | `APP&BAT` to the command characteristic after the session key, which the device answers; `--sweep` runs upstream's sweep, `--no-auth` skips the key, `--data` takes text or `0x` hex. | Unauthenticated, the command characteristic answers nothing, so upstream's default can only ever report silence there; the sweep is kept for undecoded firmware. |
| `sniff` | Subscribes to every characteristic that notifies, FFD2 included, and always writes the busiest stream to `sniff_dump.mp3` or `.raw` in the current folder. | Skips FFD2 unless `--uart`, and saves the busiest stream only with `--dump PATH`. Ctrl-C stops early and still prints the summary. | Subscribing to FFD2 drops the connection on firmware 1.8 (docs/protocol.md), and a diagnostic should not leave files behind unasked. |
| `status` and the clock | `status` also sets the device clock to this machine's, every time. | `status` only reads; `status --sync-time` or `time sync` sets the clock. Pairing still sets it, as upstream. | A command that reports state should not change it, and scripts poll `status`. The clock names new recordings, so `pair` sets it once the key is accepted. |
| `explore` | Upstream's tree, then "Raw UUIDs" again as a flat list. | The tree only (with `--json` for a flat, machine-readable form); a one-byte Battery Level is shown as a percentage. | The JSON output serves copy-and-paste better than a second listing. |

## Beyond upstream

Features with no upstream code to port, built on protocol findings that upstream has
documented or been offered.

| Area | Source | Here |
|------|--------|------|
| Recording control | [shahcolate/pocket-libre#51](https://github.com/shahcolate/pocket-libre/pull/51) (unmerged): `APP&STA`, `PAU`, `RESU`, `STO`, `STE` 2 for paused, `MCU&RT` on reconnect, `REC&SECEN` and the `PH` names of call mode. | `Pocket::start_recording`, `pause_recording`, `resume_recording`, `stop_recording`, `mode`, `events`; `pocket record start\|pause\|resume\|stop`, `pocket events`; `status` shows the switch and the recording under way. |
| Live audio | #51 and the findings added to it (docs/protocol.md, "Live audio, more closely"): the stream is the file, shares `001120A1` with downloads, resumes from the reconnect. | `Pocket::live_audio`; `pocket record listen`. Downloads and WiFi transfers are refused while a recording is under way (`Error::WrongState`). |
| Staying connected | The vendor app's behaviour in the #51 traces: one connection kept open, `APP&BAT` every 30 s. | The `agent` module: one connection shared with other clients through `HubTransport` and, on Unix, a socket; live copies; a download as each recording stops; reconnection with back-off; the clock set only when it drifted. `pocket agent`, and the menu bar app, which embeds it. |

## Tests

Every test in upstream's in-scope test files at the pinned commit, and the Rust tests that
cover the same behaviour. `lib:` paths are in `pocket-voice-recorder`, `cli:` paths in
`pocket-voice-recorder-cli`. "Not ported" says why a test has no counterpart; a note on a
mapped row says where the Rust tests differ in what they check.

### test_cli.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_cli.py::test_usb_auth_failure_exits_nonzero` | `cli: tests::device::usb_with_a_refused_key_fails` | |
| `test_cli.py::test_usb_on_uses_state_from_set_reply` | `cli: tests::device::usb_on_and_off_switch_it`<br>`lib: session::tests::usb_mode_is_read_and_switched` | |
| `test_cli.py::test_usb_set_falls_back_to_get_when_reply_has_no_state` | `cli: tests::device::usb_asks_again_when_the_switch_reply_has_no_state` |  |
| `test_cli.py::test_usb_set_reports_mismatch` | `cli: tests::device::usb_that_does_not_switch_fails` |  |
| `test_cli.py::test_usb_status_only_queries` | `cli: tests::device::usb_status_only_queries` | |
| `test_cli.py::test_usb_status_unknown_exits_nonzero` | `cli: tests::device::usb_without_an_answer_fails` |  |

### test_commands.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_commands.py::test_prefer_le_bearer_ignores_asyncio_timeout` | `lib: ble::tests::a_program_that_never_exits_is_given_up_on`<br>`lib: ble::tests::each_address_is_asked_about_once`<br>`lib: ble::tests::a_missing_program_is_not_an_error` | The bounded run and the once-per-address rule are tested apart; the call itself only runs on Linux |
| `test_commands.py::test_parse_response_extracts_matching_prefix` | `lib: protocol::message::tests::device_info_replies` | Typed `Message::parse` replaces prefix filtering |
| `test_commands.py::test_parse_response_ignores_other_prefixes` | `lib: protocol::message::tests::device_info_replies`<br>`lib: protocol::message::tests::malformed_values_are_kept_as_other` | Each reply parses to its own variant; garbage is `Other` |
| `test_commands.py::test_parse_response_empty_when_no_match` | `lib: protocol::message::tests::device_info_replies` | A `BAT` reply parses as `Battery`, never as `Space` |
| `test_commands.py::test_parse_response_keeps_embedded_separators` | `lib: protocol::message::tests::device_info_replies`<br>`lib: protocol::message::tests::parse_keeps_embedded_separators` | |
| `test_commands.py::test_get_storage_reads_free_and_total_mb` | `lib: protocol::message::tests::device_info_replies`<br>`lib: protocol::message::tests::malformed_values_are_kept_as_other`<br>`lib: types::tests::storage_reports_use`<br>`lib: session::tests::status_reads_every_field` | |
| `test_commands.py::test_recording_filename` | `lib: types::tests::recording_file_name` | |
| `test_commands.py::test_recording_str_includes_duration` | `lib: types::tests::recording_display_includes_duration_and_estimated_size` | |
| `test_commands.py::test_recording_str_handles_zero_duration` | `lib: types::tests::recording_handles_zero_duration` | |
| `test_commands.py::test_accepts_normal_identifiers` | `lib: types::tests::accepts_normal_identifiers` | |
| `test_commands.py::test_rejects_unsafe_identifiers` | `lib: types::tests::rejects_unsafe_identifiers` | |
| `test_commands.py::test_list_files_parses_valid_rows` | `lib: listing::tests::list_files_parses_valid_rows` | |
| `test_commands.py::test_list_all_recordings_is_in_date_order` | `lib: session::tests::list_all_recordings_is_in_time_order`<br>`lib: types::tests::recordings_sort_by_their_time_whatever_the_name_form` | |
| `test_commands.py::test_recordings_sort_by_their_time_whatever_the_name_form` | `lib: types::tests::recordings_sort_by_their_time_whatever_the_name_form` | |
| `test_commands.py::test_list_all_recordings_puts_ph_names_in_time_order` | `lib: session::tests::list_all_recordings_is_in_time_order` | |
| `test_commands.py::test_list_files_keeps_ph_prefixed_names` | `lib: listing::tests::list_files_keeps_ph_prefixed_names` | |
| `test_commands.py::test_list_files_drops_traversal_names` | `lib: listing::tests::list_files_drops_traversal_names_but_counts_them` | |
| `test_commands.py::test_list_files_tolerates_non_numeric_duration` | `lib: listing::tests::list_files_tolerates_non_numeric_duration`<br>`lib: protocol::message::tests::listing_lines` | |
| `test_commands.py::test_list_dirs_drops_traversal_names` | `lib: listing::tests::dates_drop_traversal_names_and_repeats`<br>`lib: session::tests::list_dates_drops_traversal_names` | |
| `test_commands.py::test_authenticate_requires_a_key` | `lib: types::tests::session_key_validation_and_secrecy` | An empty key cannot become a `SessionKey` |
| `test_commands.py::test_set_time_sends_utc` | `lib: protocol::command::tests::set_time_sends_utc`<br>`lib: session::tests::set_time_sends_utc` | `jiff::Timestamp` has no local zone to leak |
| `test_commands.py::test_set_time_converts_a_given_time_to_utc` | `lib: protocol::command::tests::set_time_sends_utc`<br>`lib: session::tests::set_time_sends_utc` | No naive times in the port |
| `test_commands.py::test_wifi_trigger_and_enable_are_separable` | — | Not ported: no trigger/enable helpers; the port raises the AP `WIFIO`→`WIFI` and sends `U&WIFI` only after a file request (`wifi/session.rs`) |
| `test_commands.py::test_wifi_start_still_bundles_both_steps` | — | Not ported: no `wifi_start` helper; `U&WIFI` is never sent without a transfer open (`Command::SwitchToWifi`) |
| `test_commands.py::test_set_usb_sends_flag` | `lib: protocol::command::tests::commands_encode_as_captured`<br>`lib: session::tests::usb_mode_is_read_and_switched` | |
| `test_commands.py::test_get_usb_sends_get_command` | `lib: protocol::command::tests::commands_encode_as_captured`<br>`lib: session::tests::usb_mode_is_read_and_switched` | |
| `test_commands.py::test_get_usb_parses_state` | `lib: protocol::message::tests::device_info_replies`<br>`lib: protocol::message::tests::malformed_values_are_kept_as_other`<br>`lib: session::tests::usb_mode_is_read_and_switched` | No-reply case: see `test_usb_status_unknown_exits_nonzero` gap |
| `test_commands.py::test_recording_duration_estimates_size_at_32kbps` | `lib: types::tests::recording_duration_estimates_size_at_32kbps` | |
| `test_commands.py::test_recording_str_reports_duration_not_kilobytes` | `lib: types::tests::recording_display_includes_duration_and_estimated_size` | |
| `test_commands.py::test_recording_handles_zero_duration` | `lib: types::tests::recording_handles_zero_duration` | |

### test_config.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_config.py::test_cli_value_wins_over_everything` | `cli: config::tests::flags_beat_the_environment_which_beats_the_file` | Address and session key, not the Anthropic key |
| `test_config.py::test_env_wins_over_config_file` | `cli: config::tests::flags_beat_the_environment_which_beats_the_file` | |
| `test_config.py::test_config_file_wins_over_default` | `cli: config::tests::flags_beat_the_environment_which_beats_the_file` | |
| `test_config.py::test_empty_string_is_treated_as_unset` | `cli: config::tests::empty_values_count_as_unset` |  |
| `test_config.py::test_falls_back_to_defaults_when_absent` | `cli: config::tests::the_output_folder_defaults_under_home_and_expands_tilde` | Output folder default; `whisper_model` is out of scope |
| `test_config.py::test_missing_session_key_returns_empty` | `cli: config::tests::missing_values_say_how_to_set_them` | An error naming `pocket pair` replaces the empty string |
| `test_config.py::test_output_dir_expands_user` | `cli: config::tests::the_output_folder_defaults_under_home_and_expands_tilde` | |
| `test_config.py::test_save_load_roundtrip` | `cli: tests::config::set_get_and_unset`<br>`cli: config::tests::edits_keep_comments_and_the_file_is_private` | |
| `test_config.py::test_load_missing_file_returns_empty` | `cli: config::tests::the_output_folder_defaults_under_home_and_expands_tilde` | |
| `test_config.py::test_windows_path_survives_roundtrip` | `cli: config::tests::a_windows_path_survives_a_round_trip` |  |
| `test_config.py::test_control_characters_survive_roundtrip` | `cli: config::tests::control_characters_survive_a_round_trip` |  |
| `test_config.py::test_value_cannot_inject_toml_sections` | `cli: config::tests::a_value_cannot_add_sections` |  |
| `test_config.py::test_bool_and_int_types_preserved` | `cli: tests::config::edits_keep_comments_and_other_settings` | Port settings are all strings; an integer elsewhere in the file survives an edit |
| `test_config.py::test_config_file_is_owner_only` | `cli: tests::config::the_file_is_owner_only`<br>`cli: config::tests::edits_keep_comments_and_the_file_is_private` | |

### test_delete.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_delete.py::test_delete_sends_command_and_checks_listing` | `lib: session::tests::delete_sends_command_and_checks_listing` | |
| `test_delete.py::test_delete_of_the_last_recording_of_a_date` | `lib: session::tests::delete_of_the_last_recording_of_a_date` | |
| `test_delete.py::test_delete_reports_a_recording_that_stayed` | `lib: session::tests::delete_reports_a_recording_that_stayed` | |
| `test_delete.py::test_delete_without_a_complete_listing_is_unconfirmed` | `lib: session::tests::delete_without_a_complete_listing_is_unconfirmed`<br>`lib: listing::tests::a_listing_without_its_count_is_incomplete`<br>`lib: listing::tests::a_dropped_entry_makes_the_listing_incomplete` | Cut-short case end to end; no-answer and count-short cases at the listing level |
| `test_delete.py::test_a_late_listing_is_asked_for_again` | `lib: session::tests::a_late_listing_is_asked_for_again_after_a_pause` | Checks `list_complete`, which `delete_and_list` confirms with |
| `test_delete.py::test_copy_with_its_recorded_size_and_duration` | `lib: store::tests::a_verified_copy_of_the_listed_recording_is_complete` | |
| `test_delete.py::test_copy_one_byte_short_of_its_record` | `lib: store::tests::a_copy_of_another_size_is_not_complete` | |
| `test_delete.py::test_copy_without_a_record_never_counts` | `lib: store::tests::a_file_without_a_sidecar_counts_as_downloaded_but_never_complete` | |
| `test_delete.py::test_recording_that_grew_after_its_download_is_kept` | `lib: store::tests::a_recording_that_grew_since_is_not_complete` | |
| `test_delete.py::test_reused_name_is_kept` | `lib: store::tests::a_recording_that_grew_since_is_not_complete` | Same check: the listed duration differs from the sidecar's |
| `test_delete.py::test_recording_without_a_listed_duration_is_kept` | `lib: store::tests::an_unlisted_duration_is_never_complete` | |
| `test_delete.py::test_recorded_copy_that_is_gone` | `lib: store::tests::a_recorded_copy_that_is_gone_is_handed_off_but_never_complete` | Never complete, as upstream; not downloaded again (see Divergences: handed-off copies). |
| `test_delete.py::test_empty_copy` | `lib: store::tests::an_empty_copy_is_never_complete` |  |
| `test_delete.py::test_unreadable_record` | `lib: store::tests::a_corrupt_sidecar_counts_as_no_record` | |
| `test_delete.py::test_record_from_an_earlier_format_never_counts` | — | Not ported: upstream's legacy `.downloads.json` `{name: size}` format; sidecars have no earlier format (Divergences: Download records) |
| `test_delete.py::test_save_recording_records_size_and_duration_and_keeps_other_records` | `lib: store::tests::saves_under_the_date_with_a_sidecar`<br>`lib: store::tests::a_verified_copy_of_the_listed_recording_is_complete`<br>`lib: store::tests::a_verified_copy_does_not` | "Keeps other records" is moot with per-file sidecars |
| `test_delete.py::test_unverified_data_is_marked_and_downloaded_again` | `lib: store::tests::an_unverified_copy_is_downloaded_again`<br>`lib: store::tests::an_unverified_copy_is_never_complete` | |
| `test_delete.py::test_unverified_data_replaces_an_older_record` | `lib: store::tests::an_unverified_download_replaces_an_older_verified_record` |  |
| `test_delete.py::test_a_failed_write_leaves_a_mark_and_no_partial_file` | `lib: store::tests::a_failed_write_leaves_an_unverified_mark_and_no_part_file` | |
| `test_delete.py::test_a_copy_without_any_record_is_not_downloaded_again` | `lib: store::tests::a_file_without_a_sidecar_counts_as_downloaded_but_never_complete`<br>`lib: store::tests::a_missing_file_needs_downloading` | |
| `test_delete.py::test_mark_unverified_before_writing` | — | Not ported: no separate pre-write mark; `save_recording` writes the unverified sidecar itself (Divergences: WiFi download records) |
| `test_delete.py::test_concurrent_records_do_not_share_a_temporary_file` | — | Not ported: no shared `.downloads.json` to race on; one sidecar per file (Divergences: Download records) |
| `test_delete.py::test_the_record_is_readable_like_the_recordings` | `lib: store::tests::the_sidecar_is_as_readable_as_the_recording` |  |
| `test_delete.py::test_download_is_verified_only_against_the_announced_size` | `lib: download::tests::a_complete_announced_transfer_is_verified`<br>`lib: download::tests::more_than_announced_is_kept_but_not_verified`<br>`lib: download::tests::an_announced_retry_beats_an_unannounced_attempt`<br>`lib: download::tests::an_unannounced_transfer_comes_back_unverified_after_every_attempt`<br>`lib: download::tests::leading_bytes_count_towards_the_announced_size_and_are_trimmed` |  |
| `test_delete.py::test_listing_is_asked_for_again_after_a_pause` | `lib: session::tests::a_late_listing_is_asked_for_again_after_a_pause` | |
| `test_delete.py::test_an_unsafe_name_does_not_make_its_date_undeletable` | `lib: listing::tests::list_files_drops_traversal_names_but_counts_them` | |
| `test_delete.py::test_a_dropped_entry_makes_the_listing_incomplete` | `lib: listing::tests::a_dropped_entry_makes_the_listing_incomplete` | |
| `test_delete.py::test_delete_downloaded_keeps_everything_without_a_matching_record` | `cli: tests::delete::delete_downloaded_keeps_everything_without_a_verified_copy`<br>`lib: cleanup::tests::finds_only_recordings_with_a_complete_copy` | |
| `test_delete.py::test_delete_downloaded_asks_first` | `cli: tests::delete::delete_downloaded_asks_first` |  |
| `test_delete.py::test_unconfirmed_delete_is_reported_and_fails_the_run` | `lib: cleanup::tests::an_unconfirmed_delete_is_reported_as_such`<br>`cli: tests::delete::a_downloaded_pass_that_cannot_confirm_counts_nothing_as_deleted`<br>`cli: tests::delete::a_delete_that_cannot_be_confirmed_fails_the_run` |  |
| `test_delete.py::test_delete_one` | `cli: tests::delete::delete_one_after_asking` | |
| `test_delete.py::test_delete_one_that_is_not_there` | `cli: tests::delete::delete_one_that_is_not_there`<br>`lib: cleanup::tests::a_recording_not_on_the_device_is_reported` | |
| `test_delete.py::test_delete_rejects_bad_arguments` | `cli: tests::delete::delete_rejects_bad_arguments` | An unsafe `--date` exits 1 here, not 2 |
| `test_delete.py::test_download_all_delete_after` | `cli: tests::download::download_all_delete_after_keeps_what_failed`<br>`cli: tests::download::download_all_with_delete_after_clears_what_was_saved` | |
| `test_delete.py::test_wifi_transfer_delete_after_is_for_a_batch` | `cli: tests::wifi::delete_after_is_for_a_batch` | |
| `test_delete.py::test_download_does_not_record_into_the_current_directory` | — | Not ported: `download` saves into the store with a sidecar instead of the current folder (Divergences: Single download) |
| `test_delete.py::test_delete_pass_that_cannot_connect_says_what_to_do` | `cli: tests::delete::a_delete_pass_that_cannot_connect_says_what_to_do` | |
| `test_delete.py::test_delete_downloaded_keeps_a_recording_that_grew` | `cli: tests::delete::delete_downloaded_keeps_a_recording_that_grew` | |
| `test_delete.py::test_a_recording_that_changes_after_the_check_is_kept` | `lib: cleanup::tests::a_recording_that_changed_is_kept` | Library level; the CLI's "now lists" warning and exit 1 are not asserted |
| `test_delete.py::test_deleting_several_on_one_date_lists_it_once_per_deletion` | `lib: cleanup::tests::deletes_several_on_one_date` | |

### test_doctor.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_doctor.py::test_config_missing_unreadable_and_open` | `cli: tests::doctor::missing_settings_fail`<br>`cli: tests::doctor::a_config_that_does_not_parse`<br>`cli: tests::doctor::a_config_others_can_read`<br>`cli: tests::doctor::a_good_setup_passes` | |
| `test_doctor.py::test_device` | `cli: tests::doctor::missing_settings_fail`<br>`cli: tests::doctor::a_good_setup_passes`<br>`cli: tests::doctor::a_device_without_a_key_fails_and_a_short_key_warns` |  |
| `test_doctor.py::test_output_folder_reports_what_needs_attention` | `cli: tests::doctor::the_recordings_folder_reports_what_needs_attention`<br>`cli: tests::doctor::recordings_with_the_1_8_9_duplicates_point_at_repair` |  |
| `test_doctor.py::test_output_folder_not_there_yet` | `cli: tests::doctor::the_recordings_folder_not_there_yet` | |
| `test_doctor.py::test_transcription` | — | Not ported: transcription out of scope; doctor checks only device-related things |
| `test_doctor.py::test_diarization` | — | Not ported: speaker diarization (pyannote) out of scope |
| `test_doctor.py::test_no_model_says_how_to_add_one` | — | Not ported: LLM out of scope |
| `test_doctor.py::test_anthropic_key_shape` | — | Not ported: LLM out of scope |
| `test_doctor.py::test_local_server_is_asked_for_its_models` | — | Not ported: LLM out of scope |
| `test_doctor.py::test_local_server_wrong_path_and_down` | — | Not ported: LLM out of scope |
| `test_doctor.py::test_scan_finds_the_configured_device` | `cli: tests::doctor::a_good_setup_passes` | |
| `test_doctor.py::test_scan_flags_a_weak_signal_and_other_pockets` | `cli: tests::doctor::the_scan_flags_other_pockets`<br>`cli: tests::doctor::a_weak_signal_is_a_warning` |  |
| `test_doctor.py::test_scan_without_a_pocket_and_scan_failure` | `cli: tests::doctor::the_scan_without_a_pocket`<br>`cli: tests::doctor::a_failed_scan_fails` |  |
| `test_doctor.py::test_adapter_check_reads_bluetoothctl` | `cli: commands::doctor::tests::the_adapter_check_reads_bluetoothctl` | The parsing is tested on every platform; that the check is Linux-only is a `cfg!` |
| `test_doctor.py::test_connect` | `cli: tests::doctor::a_good_setup_passes`<br>`cli: tests::doctor::connect_reports_a_refused_key`<br>`cli: tests::doctor::connect_reports_storage_and_a_low_battery`<br>`cli: tests::doctor::connect_reports_a_device_it_cannot_reach`<br>`cli: tests::doctor::connect_is_skipped_without_a_device` |  |
| `test_doctor.py::test_firmware_note` | `cli: tests::doctor::a_good_setup_passes`<br>`cli: tests::doctor::untested_firmware_is_a_warning`<br>`lib: types::tests::firmware_lines` | 1.3.3 → Info only through the `BleOnly` classification |
| `test_doctor.py::test_command_exits_1_only_on_a_problem` | `cli: tests::doctor::missing_settings_fail`<br>`cli: tests::doctor::a_good_setup_passes`<br>`cli: tests::doctor::warnings_alone_exit_0` |  |
| `test_doctor.py::test_a_config_that_doesnt_parse` | `cli: tests::doctor::a_config_that_does_not_parse`<br>`cli: tests::config::a_broken_config_is_reported`<br>`cli: config::tests::a_broken_file_says_how_to_recover` | |

### test_download.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_download.py::test_download_ble_survives_disconnect` | `lib: session::tests::download_ble_survives_disconnect` | |
| `test_download.py::test_download_ble_records_expected_size_on_success` | `lib: session::tests::download_ble_returns_the_file_and_its_announced_size` | |
| `test_download.py::test_duplicated_block_tail_is_dropped` | `lib: ble_download::tests::duplicated_block_tail_is_dropped`<br>`lib: session::tests::download_ble_drops_the_firmware_1_8_9_duplicates_and_still_verifies` | |
| `test_download.py::test_nothing_dropped_without_duplicates` | `lib: ble_download::tests::nothing_dropped_without_duplicates` | Both upstream parameters (audio, silence) in one test. |
| `test_download.py::test_silent_duplicates_are_dropped` | `lib: ble_download::tests::silent_duplicates_are_dropped` | |
| `test_download.py::test_size_check_counts_the_dropped_duplicates` | `lib: download::tests::the_size_check_counts_the_dropped_duplicates` | |
| `test_download.py::test_retry_after_disconnect` | `lib: download::tests::retries_after_a_disconnect`<br>`lib: download::tests::a_dropped_link_is_rejected` | |
| `test_download.py::test_retry_when_short_of_announced_size` | `lib: download::tests::retries_a_stalled_transfer`<br>`lib: download::tests::a_stall_short_of_the_announced_size_is_rejected` | |
| `test_download.py::test_gives_up_with_nothing_rather_than_partial` | `lib: download::tests::gives_up_with_nothing_rather_than_partial`<br>`cli: tests::download::a_download_that_keeps_failing_saves_nothing` | Port returns `Error::DownloadFailed` instead of empty bytes. |
| `test_download.py::test_download_all_never_writes_a_failed_download` | `cli: tests::download::download_all_never_writes_a_failed_download_and_goes_on`<br>`lib: sync::tests::never_writes_a_failed_download_and_goes_on` | |
| `test_download.py::test_download_all_counts_only_what_it_downloaded` | `cli: tests::download::download_all_counts_only_what_it_downloaded` |  |
| `test_download.py::test_download_all_counts_a_failed_write_and_goes_on` | `lib: sync::tests::a_failed_write_is_counted_and_the_run_goes_on`<br>`lib: store::tests::a_failed_write_leaves_an_unverified_mark_and_no_part_file` | CLI summary line and exit 1 not asserted. |
| `test_download.py::test_download_all_says_once_when_everything_is_downloaded` | `cli: tests::download::download_all_fetches_everything_once` | Second run in that test. |
| `test_download.py::test_download_all_on_an_empty_device` | `cli: tests::download::download_all_on_an_empty_device` | |
| `test_download.py::test_download_all_when_since_matches_nothing` | `cli: tests::download::download_all_when_since_matches_nothing` | |

### test_pair.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_pair.py::test_login_tells_a_refusal_from_no_answer` | `lib: session::tests::login_tells_a_refusal_from_no_answer`<br>`lib: session::tests::a_reset_device_takes_the_first_key_then_drops_the_link`<br>`lib: pair::tests::a_device_with_a_key_refuses_and_is_left_alone` | No answer / OK+WIFIO / ERR cases spread over three tests. |
| `test_pair.py::test_authenticate_is_true_only_for_ok` | `lib: session::tests::authenticate_is_true_only_for_ok` | |
| `test_pair.py::test_generated_keys_are_16_letters_and_digits` | `lib: types::tests::generated_keys_are_16_letters_and_digits` | Asserts keys differ, not all 50 distinct or upper case. |
| `test_pair.py::test_pairs_a_reset_device_with_a_new_key_and_saves_it` | `cli: tests::pair::pairs_a_reset_device_with_a_new_key_and_saves_it`<br>`lib: pair::tests::pairs_a_reset_device_and_sets_its_clock` | Key never appearing in the output is not asserted. |
| `test_pair.py::test_uses_a_given_key` | `cli: tests::pair::uses_a_given_key` | Flag is `--new-key`. |
| `test_pair.py::test_rejects_a_malformed_key_before_connecting` | `cli: tests::pair::rejects_a_malformed_key_before_connecting` | Only "short" tried; port exits 1, not 2. |
| `test_pair.py::test_a_device_that_already_has_a_key_is_left_alone` | `cli: tests::pair::a_device_that_already_has_a_key_is_left_alone`<br>`lib: pair::tests::a_device_with_a_key_refuses_and_is_left_alone` | |
| `test_pair.py::test_no_answer_keeps_the_new_key` | `cli: tests::pair::no_answer_keeps_the_new_key`<br>`lib: pair::tests::no_answer_may_have_set_the_key` | |
| `test_pair.py::test_the_key_is_saved_before_it_is_sent` | `cli: tests::pair::the_key_is_saved_before_it_is_sent` |  |
| `test_pair.py::test_replacing_a_configured_device_asks_first` | `cli: tests::pair::replacing_a_configured_device_asks_first` | Covers the "no" answer; the "yes" path keeping other settings is not asserted. |
| `test_pair.py::test_no_pocket_in_range` | `cli: tests::pair::no_pocket_in_range` | |
| `test_pair.py::test_several_pockets_in_range_need_an_address` | `cli: tests::pair::several_pockets_in_range_need_an_address` |  |
| `test_pair.py::test_a_failed_check_after_pairing_still_reports_the_pairing` | `lib: pair::tests::a_failed_check_still_reports_the_pairing` | CLI "Paired … check with `pocket status`" message not asserted. |
| `test_pair.py::test_a_failed_connection_restores_the_config` | `cli: tests::pair::a_failed_connection_restores_the_config`<br>`lib: pair::tests::a_failed_connection_fails_before_the_key_is_sent` | |
| `test_pair.py::test_a_connection_timeout_says_it_timed_out` | — | Not ported: Python-specific (a `TimeoutError` with an empty message, #38); port errors always carry text (BLE connect timeout in `ble/mod.rs`, hardware only). |
| `test_pair.py::test_a_refusal_followed_by_a_failed_disconnect_restores_the_config` | `cli: tests::pair::a_device_that_already_has_a_key_is_left_alone` | Sim drops the link after SK&ERR; `Core::close` ignores disconnect errors, so close cannot fail. |
| `test_pair.py::test_the_previous_config_is_backed_up_when_the_new_key_stays` | `cli: tests::pair::the_previous_config_is_backed_up_when_the_new_key_stays` | Rust uses a successful pairing rather than a silent device. |
| `test_pair.py::test_each_run_keeps_its_own_backup` | `cli: tests::pair::each_run_keeps_its_own_backup` | |
| `test_pair.py::test_a_successful_pairing_names_the_backup` | `cli: tests::pair::the_previous_config_is_backed_up_when_the_new_key_stays` | |
| `test_pair.py::test_a_refused_reconnect_is_a_failed_pairing` | `cli: tests::pair::a_refused_reconnect_is_a_failed_pairing`<br>`lib: pair::tests::a_refused_reconnect_is_a_failed_pairing` | Connection count (no retry) not asserted. |
| `test_pair.py::test_a_configured_address_without_a_key_asks_first` | `cli: tests::pair::a_configured_address_without_a_key_asks_first` | Rust answers yes and checks the question; upstream answers no. |
| `test_pair.py::test_a_refused_reconnect_with_a_failed_disconnect_is_still_a_failed_pairing` | `cli: tests::pair::a_refused_reconnect_is_a_failed_pairing` | Sim drops the link after SK&ERR; `Core::close` ignores disconnect errors, so close cannot fail. |
| `test_pair.py::test_the_backup_is_owner_only_from_the_start` | `cli: tests::pair::the_previous_config_is_backed_up_when_the_new_key_stays` | Backup created with mode 0600 (`config::create_private`), no separate chmod to fail. |
| `test_pair.py::test_ctrl_c_before_the_key_is_sent_restores_the_config` | `cli: tests::pair::ctrl_c_before_the_key_is_sent_restores_the_config` | |

### test_repair.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_repair.py::test_frame_length` | `lib: repair::tests::frame_lengths` | |
| `test_repair.py::test_duplicates_are_removed_through_silence_too` | `lib: repair::tests::duplicates_are_removed_through_silence_too` | |
| `test_repair.py::test_a_healthy_file_is_left_alone` | `lib: repair::tests::a_healthy_file_is_left_alone` | |
| `test_repair.py::test_bytes_before_the_first_frame_are_kept` | `lib: repair::tests::bytes_before_the_first_frame_are_kept` | |
| `test_repair.py::test_not_mp3_is_left_alone` | `lib: repair::tests::not_mp3_is_left_alone` | |
| `test_repair.py::test_a_break_that_isnt_a_duplicate_is_left` | `lib: repair::tests::a_break_that_is_not_a_duplicate_is_left` | |
| `test_repair.py::test_repair_file_keeps_the_original_and_moves_the_recorded_size` | `lib: repair::tests::repair_keeps_the_original_and_moves_the_sidecar` | Sidecar also gets the new SHA-256 (Divergences: Repair and its record) |
| `test_repair.py::test_repair_file_leaves_an_unverified_record_alone` | `lib: repair::tests::an_unverified_sidecar_stays_unverified` | |
| `test_repair.py::test_dry_run_writes_nothing` | `lib: repair::tests::a_dry_run_writes_nothing` | |
| `test_repair.py::test_repair_command_walks_folders` | `cli: tests::repair::repairs_files_and_folders` | |

### test_watch.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_watch.py::test_backoff_starts_at_base` | `lib: watch::tests::backoff_doubles_up_to_the_ceiling` | |
| `test_watch.py::test_backoff_doubles` | `lib: watch::tests::backoff_doubles_up_to_the_ceiling` | |
| `test_watch.py::test_backoff_is_capped` | `lib: watch::tests::backoff_doubles_up_to_the_ceiling` | |
| `test_watch.py::test_backoff_never_exceeds_ceiling` | `lib: watch::tests::backoff_doubles_up_to_the_ceiling` | |
| `test_watch.py::test_syncs_when_device_present` | `lib: watch::tests::backs_off_while_away_and_syncs_once_found` | |
| `test_watch.py::test_does_not_sync_when_absent` | `lib: watch::tests::backs_off_while_away_and_syncs_once_found` | Absent checks log no sync before the device appears |
| `test_watch.py::test_backs_off_while_absent` | `lib: watch::tests::backs_off_while_away_and_syncs_once_found` | |
| `test_watch.py::test_backoff_resets_after_a_find` | `lib: watch::tests::the_backoff_starts_over_after_the_device_was_found` |  |
| `test_watch.py::test_sync_failure_does_not_stop_the_loop` | `lib: watch::tests::a_failed_sync_is_counted_and_the_watch_goes_on` | |
| `test_watch.py::test_counts_scans_across_mixed_results` | `lib: watch::tests::backs_off_while_away_and_syncs_once_found` | |

### test_wifi.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_wifi.py::test_reachable_port_detected` | `lib: wifi::discover::tests::finds_a_listening_port`<br>`cli: tests::wifi::discover_finds_a_listening_port` | No separate reachability probe; the sweep finds the listener |
| `test_wifi.py::test_closed_port_not_reachable` | `lib: wifi::discover::tests::a_closed_port_is_a_clean_negative` |  |
| `test_wifi.py::test_default_host_is_the_device_gateway` | `cli: tests::wifi::discover_refuses_to_sweep_off_the_device_network` | The default `--host` 192.168.200.1 appears in the refusal; `TRANSFER_HOST` itself is not asserted |
| `test_wifi.py::test_candidate_hosts_exclude_common_home_gateways` | — | Not ported: no candidate-host list; `wifi-discover` sweeps only `--host` (default 192.168.200.1) |
| `test_wifi.py::test_scan_finds_a_listening_port` | `lib: wifi::discover::tests::finds_a_listening_port`<br>`cli: tests::wifi::discover_finds_a_listening_port` | |
| `test_wifi.py::test_scan_reports_nothing_when_closed` | `lib: wifi::discover::tests::a_closed_port_is_a_clean_negative` |  |
| `test_wifi.py::test_scan_returns_sorted_ports` | `lib: wifi::discover::tests::open_ports_come_back_ascending` |  |
| `test_wifi.py::test_on_ap_subnet_true_inside_the_device_range` | `lib: wifi::discover::tests::subnets_compare_by_their_first_three_octets`<br>`lib: wifi::discover::tests::loopback_is_on_its_own_subnet` | |
| `test_wifi.py::test_on_ap_subnet_false_on_a_home_lan` | `lib: wifi::discover::tests::subnets_compare_by_their_first_three_octets`<br>`cli: tests::wifi::discover_refuses_to_sweep_off_the_device_network` | |
| `test_wifi.py::test_on_ap_subnet_false_with_no_route` | `cli: tests::wifi::discover_refuses_to_sweep_off_the_device_network` | Its second half: no address, "no route" |
| `test_wifi.py::test_ap_subnet_prefix_matches_default_host` | — | Not ported: no prefix constant; the /24 is derived from `--host` (`same_subnet24`) |
| `test_wifi.py::test_diagnose_refuses_to_sweep_off_subnet` | `cli: tests::wifi::discover_refuses_to_sweep_off_the_device_network` | |
| `test_wifi.py::test_diagnose_sweeps_when_forced` | `cli: tests::wifi::discover_sweeps_off_the_network_when_forced` |  |
| `test_wifi.py::test_diagnose_sweeps_when_on_subnet` | `cli: tests::wifi::discover_finds_a_listening_port` | |
| `test_wifi.py::test_diagnose_reports_empty_sweep_without_claiming_failure` | `cli: tests::wifi::discover_reports_an_empty_sweep_without_claiming_failure` |  |
| `test_wifi.py::test_diagnose_guard_follows_the_host_argument` | `cli: tests::wifi::discover_finds_a_listening_port` | Sweeps `--host 127.0.0.1`, off the default subnet, without `--force` |
| `test_wifi.py::test_subnet_prefix_derives_the_slash_24` | `lib: wifi::discover::tests::subnets_compare_by_their_first_three_octets` | |
| `test_wifi.py::test_subnet_prefix_rejects_malformed_hosts` | — | Not ported: `--host` is an `Ipv4Addr`; clap rejects a malformed one before any subnet check |
| `test_wifi.py::test_malformed_host_is_never_treated_as_joined` | — | Not ported: a hostname cannot be passed as `--host` (`Ipv4Addr`) |
| `test_wifi.py::test_fd_exhaustion_raises_rather_than_reporting_closed` | `lib: wifi::discover::tests::exhaustion_is_told_from_a_closed_port` | Classifier only: errno 24 counts as exhaustion |
| `test_wifi.py::test_scan_marks_itself_unreliable_on_fd_exhaustion` | `lib: wifi::discover::tests::exhaustion_is_told_from_a_closed_port` | Partly: running out of descriptors is told from a refusal, and an unreliable sweep fails `wifi-discover` (`commands/wifi.rs`). Exhausting descriptors in a test needs `setrlimit`, which is `unsafe` (forbidden here) or a child process |
| `test_wifi.py::test_ordinary_refusal_still_reads_as_closed` | `lib: wifi::discover::tests::exhaustion_is_told_from_a_closed_port`<br>`lib: wifi::discover::tests::a_closed_port_is_a_clean_negative` | |
| `test_wifi.py::test_worker_count_stays_inside_the_descriptor_budget` | — | Not ported: a fixed 64 concurrent attempts (`ScanOptions::default`), not derived from RLIMIT_NOFILE |

### test_wifi_transfer.py

| Upstream test | Rust | Notes |
|---|---|---|
| `test_wifi_transfer.py::test_three_files_restart_the_ap_after_two` | `lib: wifi::session::tests::three_files_restart_the_access_point_after_two` | |
| `test_wifi_transfer.py::test_switch_follows_the_file_request` | `lib: wifi::session::tests::the_switch_follows_the_file_request_on_an_open_connection` | |
| `test_wifi_transfer.py::test_failure_still_lowers_the_ap_and_restores_wifi` | `lib: wifi::session::tests::a_failure_still_lowers_the_access_point_and_restores_wifi`<br>`lib: wifi::session::tests::a_transfer_error_with_the_link_up_moves_on` | Fails by a mid-file reset instead of silence; the second test checks nothing is written |
| `test_wifi_transfer.py::test_missing_marker_is_reported_but_keeps_the_file` | `lib: wifi::session::tests::a_missing_marker_keeps_the_file`<br>`lib: wifi::receive::tests::a_missing_marker_does_not_fail_the_file` | |
| `test_wifi_transfer.py::test_refused_connection_restarts_the_ap_for_the_next_file` | `lib: wifi::session::tests::a_refused_connection_restarts_the_access_point_for_the_next_file` | |
| `test_wifi_transfer.py::test_firmware_1_7_restarts_the_ap_for_every_file` | `lib: wifi::session::tests::firmware_1_7_restarts_the_access_point_for_every_file` | |
| `test_wifi_transfer.py::test_reset_before_any_data_retries_the_file_on_a_fresh_ap` | `lib: wifi::session::tests::a_reset_before_any_data_retries_the_file_on_a_fresh_access_point` | |
| `test_wifi_transfer.py::test_dropped_before_any_data_retries_the_file` | `lib: wifi::session::tests::a_reset_before_any_data_retries_the_file_on_a_fresh_access_point`<br>`lib: wifi::session::tests::a_close_before_any_data_retries_the_file`<br>`lib: wifi::receive::tests::a_close_before_any_data_is_a_dropped_connection` | Both parameters: reset and clean close |
| `test_wifi_transfer.py::test_reset_mid_file_fails_the_file_without_a_retry` | `lib: wifi::session::tests::a_reset_mid_file_retries_the_file_on_a_fresh_access_point`<br>`lib: wifi::session::tests::a_file_that_stops_part_way_twice_fails` | Differs: it is retried once (Divergences: WiFi transfer that stops part way) |
| `test_wifi_transfer.py::test_a_retry_that_is_also_dropped_raises` | `lib: wifi::session::tests::a_retry_that_is_also_dropped_fails` | |
| `test_wifi_transfer.py::test_no_data_is_not_retried` | `lib: wifi::session::tests::a_switch_that_sends_nothing_is_not_retried` |  |
| `test_wifi_transfer.py::test_a_local_write_failure_is_not_retried` | `lib: wifi::session::tests::a_file_that_cannot_be_written_is_not_fetched_again` |  |
| `test_wifi_transfer.py::test_restart_tries_again_when_the_device_ignores_wifio` | `lib: wifi::session::tests::a_restart_tries_again_when_the_device_ignores_wifio` | Partial: one `leave` per restart is not asserted |
| `test_wifi_transfer.py::test_first_raise_tries_again_when_the_device_ignores_wifio` | `lib: wifi::session::tests::the_first_raise_tries_again_when_the_device_ignores_wifio` | Partial: no `leave` on the first raise is not asserted |
| `test_wifi_transfer.py::test_restart_gives_up_after_its_tries` | `lib: wifi::session::tests::an_access_point_that_never_comes_back_stops_the_batch`<br>`lib: wifi::session::tests::starting_gives_up_after_its_tries_and_puts_everything_back` | |
| `test_wifi_transfer.py::test_files_per_ap_session_by_firmware` | `lib: types::tests::firmware_lines`<br>`lib: wifi::session::tests::files_per_session_follows_the_firmware` | The "1.80" case is not asserted |
| `test_wifi_transfer.py::test_lost_ble_link_stops_the_batch_and_still_summarises` | `lib: wifi::session::tests::a_lost_link_stops_the_batch`<br>`cli: tests::wifi::a_lost_link_stops_the_batch_still_summarises_and_deletes_nothing` |  |
| `test_wifi_transfer.py::test_an_access_point_that_never_comes_back_stops_the_batch` | `lib: wifi::session::tests::an_access_point_that_never_comes_back_stops_the_batch` | |
| `test_wifi_transfer.py::test_delete_after_is_skipped_once_the_ble_link_is_lost` | `cli: tests::wifi::a_lost_link_stops_the_batch_still_summarises_and_deletes_nothing` |  |
| `test_wifi_transfer.py::test_delete_after_does_not_wait_when_nothing_was_downloaded` | `cli: tests::wifi::delete_after_with_nothing_to_download_does_not_wait_or_touch_the_wifi` |  |
| `test_wifi_transfer.py::test_delete_after_runs_after_a_clean_transfer` | `cli: tests::wifi::delete_after_clears_the_batch` | |
| `test_wifi_transfer.py::test_transfer_error_with_the_link_up_moves_on` | `lib: wifi::session::tests::a_transfer_error_with_the_link_up_moves_on` | |
| `test_wifi_transfer.py::test_files_per_session_follows_the_firmware` | `lib: wifi::session::tests::files_per_session_follows_the_firmware` | The CLI passes `WifiOptions::for_firmware`; checked at library level |
| `test_wifi_transfer.py::test_already_downloaded_recordings_are_counted_in_one_line` | `cli: tests::wifi::already_downloaded_recordings_are_counted_in_one_line` |  |
| `test_wifi_transfer.py::test_everything_downloaded_says_so_once` | `cli: tests::wifi::nothing_to_do_never_touches_the_wifi` | |
| `test_wifi_transfer.py::test_since_that_matches_nothing_says_so` | `cli: tests::wifi::since_that_matches_nothing_says_so` |  |
| `test_wifi_transfer.py::test_an_empty_device_says_so` | `cli: tests::wifi::an_empty_device_says_so` |  |
| `test_wifi_transfer.py::test_existing_single_recording_claims_nothing_about_the_device` | `cli: tests::wifi::an_existing_single_file_is_left_alone` |  |
| `test_wifi_transfer.py::test_untested_firmware_needs_force_and_gets_one_file_per_session` | `cli: tests::wifi::untested_firmware_needs_force`<br>`lib: wifi::session::tests::preflight_wants_known_firmware_and_some_battery`<br>`lib: types::tests::firmware_lines` | Partial: the error does not name `--force`; a `--force` run is checked at library level only |
| `test_wifi_transfer.py::test_receive_file_splits_the_marker_off` | `lib: wifi::receive::tests::reads_the_file_and_the_marker` | |
| `test_wifi_transfer.py::test_receive_file_rejects_a_short_transfer` | `lib: wifi::receive::tests::a_close_part_way_fails_the_transfer` | |
| `test_wifi_transfer.py::test_receive_file_times_out_without_data` | `lib: wifi::receive::tests::silence_times_out` | |
| `test_wifi_transfer.py::test_receive_file_turns_a_reset_into_a_transfer_error` | `lib: wifi::session::tests::a_transfer_error_with_the_link_up_moves_on` | The simulator resets after 5000 bytes; the error's kind and message are not asserted |
| `test_wifi_transfer.py::test_receive_file_keeps_a_complete_file_reset_before_the_marker` | `lib: wifi::receive::tests::a_missing_marker_does_not_fail_the_file` | A close, not a reset, after the full file; the same match arm in `receive` |
| `test_wifi_transfer.py::test_receive_file_turns_a_local_write_error_into_a_transfer_error` | — | Not ported: `receive` reads into memory and writes nothing (Divergences: WiFi download records) |
| `test_wifi_transfer.py::test_split_messages_handles_concatenated_replies` | `lib: protocol::message::tests::split_messages_handles_concatenated_replies` | |
| `test_wifi_transfer.py::test_wait_for_message_sees_replies_after_the_mark` | `lib: session::tests::wait_for_message_sees_replies_after_the_mark` | |
| `test_wifi_transfer.py::test_status_codes_match_observed_order` | `lib: protocol::tests::status_codes_match_observed_order` | Partial: `TRANSFER_PORT` 8475 and the `END_MARKER` bytes are not asserted |
| `test_wifi_transfer.py::test_split_terse_unescapes_colons` | `lib: wifi::host::networkmanager::tests::terse_output_keeps_escaped_colons` | |
| `test_wifi_transfer.py::test_netsh_parsing_english_and_german` | `lib: wifi::host::netsh::tests::parses_english_and_german_output` | |
| `test_wifi_transfer.py::test_windows_profile_is_hidden_and_escaped` | `lib: wifi::host::netsh::tests::the_profile_is_hidden_wpa2_and_escaped` | |
| `test_wifi_transfer.py::test_wifi_transfer_records_the_size_of_each_download` | `lib: wifi::session::tests::a_batch_saves_verified_wifi_copies`<br>`cli: tests::wifi::transfers_everything_and_puts_the_wifi_back`<br>`cli: tests::wifi::delete_after_clears_the_batch` | Sidecar instead of `.downloads.json` (Divergences: Download records) |
