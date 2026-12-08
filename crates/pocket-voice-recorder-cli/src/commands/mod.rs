//! One module per command.

mod agent;
mod config;
mod delete;
mod device;
mod diagnostics;
pub mod doctor;
mod download;
mod pair;
mod record;
mod repair;
mod scan;
mod setup;
mod wifi;

use anyhow::{Context as _, Result};
use clap::CommandFactory;
use pocket_voice_recorder::store::{Saved, Store, Via};
use pocket_voice_recorder::{Recording, RecordingDate, RecordingId};
use serde_json::{Value, json};

use crate::cli::{Cli, Command};
use crate::{Ctx, Platform};

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, command: Command) -> Result<()> {
    match command {
        Command::Setup => setup::run(ctx).await,
        Command::Config(args) => config::run(ctx, args),
        Command::Scan(args) => scan::run(ctx, &args).await,
        Command::Pair(args) => pair::run(ctx, &args).await,
        Command::Status(args) => device::status(ctx, &args).await,
        Command::Record(command) => record::run(ctx, command).await,
        Command::Events => record::events(ctx).await,
        Command::Agent(command) => agent::run(ctx, command).await,
        Command::Time(cli::TimeCommand::Sync) => device::time_sync(ctx).await,
        Command::Usb(args) => device::usb(ctx, &args).await,
        Command::List(args) => device::list(ctx, &args).await,
        Command::Download(args) => download::one(ctx, &args).await,
        Command::DownloadAll(args) => download::all(ctx, &args).await,
        Command::Delete(args) => delete::run(ctx, &args).await,
        Command::Watch(args) => download::watch(ctx, &args).await,
        Command::WifiTransfer(args) => wifi::transfer(ctx, &args).await,
        Command::WifiDiscover(args) => wifi::discover(ctx, &args).await,
        Command::Repair(args) => repair::run(ctx, &args),
        Command::Doctor(args) => doctor::run(ctx, &args).await,
        Command::Explore => diagnostics::explore(ctx).await,
        Command::Sniff(args) => diagnostics::sniff(ctx, &args).await,
        Command::Probe(args) => diagnostics::probe(ctx, &args).await,
        Command::Completions(args) => {
            let mut out = Vec::new();
            clap_complete::generate(args.shell, &mut Cli::command(), "pocket", &mut out);
            ctx.ui.line(String::from_utf8_lossy(&out).trim_end());
            Ok(())
        }
    }
}

use crate::cli;

/// A date folder from a flag.
pub(crate) fn date(value: &str, flag: &str) -> Result<RecordingDate> {
    value
        .parse()
        .with_context(|| format!("{flag} must be a plain identifier such as 2026-12-01"))
}

/// A recording named by `--date` and `--timestamp`.
pub(crate) fn recording(date: &str, timestamp: &str) -> Result<Recording> {
    let id = RecordingId::parse(date, timestamp)
        .context("--date and --timestamp must be plain identifiers")?;
    Ok(Recording::unlisted(id))
}

pub(crate) fn recording_json(recording: &Recording) -> Value {
    json!({
        "date": recording.date().as_str(),
        "name": recording.name().as_str(),
        "duration_s": recording.duration_s,
        "estimated_bytes": recording.estimated_bytes(),
    })
}

pub(crate) fn saved_json(recording: &Recording, saved: &Saved) -> Value {
    json!({
        "date": recording.date().as_str(),
        "name": recording.name().as_str(),
        "path": saved.path,
        "size": saved.sidecar.size,
        "sha256": saved.sidecar.sha256,
        "verified": saved.sidecar.verified,
        "transport": match saved.sidecar.transport { Via::Ble => "ble", Via::Wifi => "wifi" },
    })
}

/// What the store holds for a listed recording.
pub(crate) fn local_state(store: &Store, recording: &Recording) -> &'static str {
    let path = store.path_for(&recording.id);
    if store.has_complete_copy(recording) {
        "verified"
    } else if !path.exists() {
        if store.needs_download(&recording.id) {
            "-"
        } else {
            "handed off"
        }
    } else if store.needs_download(&recording.id) {
        "unverified"
    } else {
        "copy"
    }
}
