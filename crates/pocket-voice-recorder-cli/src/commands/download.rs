//! download, download-all (sync), watch.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pocket_voice_recorder::download::{FetchEvent, FetchOptions, fetch};
use pocket_voice_recorder::store::{Store, Via, save_recording};
use pocket_voice_recorder::sync::{
    Plan, Selection, SyncEvent, SyncReport, download_each, list_recordings,
};
use pocket_voice_recorder::watch::{WatchEvent, WatchOptions, watch as watch_device};
use pocket_voice_recorder::{Pocket, Recording, Timing, group_thousands};
use serde_json::{Value, json};

use super::delete;
use super::{recording_json, saved_json};
use crate::cli::{DownloadAllArgs, DownloadArgs, SelectionArgs, WatchArgs};
use crate::hook::{self, Hooks};
use crate::ui::{Progress, Style, Ui};
use crate::{Ctx, Exit, Platform};

pub(super) fn selection(args: &SelectionArgs, overwrite: bool) -> Result<Selection> {
    Ok(Selection {
        since: args
            .since
            .as_deref()
            .map(|d| super::date(d, "--since"))
            .transpose()?,
        overwrite,
    })
}

fn label(recording: &Recording) -> String {
    format!("{}/{}", recording.date(), recording.name())
}

/// Reports one download's events on `ui`.
struct FetchView {
    ui: Ui,
    bar: Option<Progress>,
}

impl FetchView {
    fn new(ui: &Ui) -> Self {
        Self {
            ui: ui.clone(),
            bar: None,
        }
    }

    fn start(&mut self, label: &str) {
        self.finish();
        self.bar = Some(self.ui.progress(label));
    }

    fn on(&mut self, event: &FetchEvent<'_>) {
        match event {
            FetchEvent::Attempt { attempt, of } if *attempt > 1 => {
                self.ui.note(format!("    attempt {attempt} of {of}"));
            }
            FetchEvent::Progress(progress) => {
                if let Some(bar) = &self.bar {
                    bar.update(progress.received, progress.total);
                }
            }
            FetchEvent::Rejected { attempt, reason } => {
                if let Some(bar) = &self.bar {
                    bar.clear();
                }
                self.ui.warn(format!("attempt {attempt}: {reason}"));
            }
            _ => {}
        }
    }

    fn finish(&mut self) {
        if let Some(bar) = self.bar.take() {
            bar.clear();
        }
    }
}

pub async fn one<P: Platform>(ctx: &mut Ctx<'_, P>, args: &DownloadArgs) -> Result<()> {
    let wanted = super::recording(&args.date, &args.timestamp)?;
    let store = ctx.store(args.output_dir.as_deref());
    let path = match &args.output {
        Some(path) => ctx.vars.expand(path),
        None => store.path_for(&wanted.id),
    };
    let (address, key) = ctx.device()?;
    let _lock = ctx.lock("download").await?;
    let transport = &ctx.transport().await?;

    // The listing gives the duration, which the download is checked against and which
    // `delete --downloaded` later compares with.
    ctx.ui.note(format!("Connecting to {address}..."));
    let recording = ctx
        .interruptible(async {
            let pocket = Pocket::connect(transport, &address, &key).await?;
            let listing = pocket.list(wanted.date()).await;
            pocket.close().await;
            let listing = listing?;
            let found = listing.recordings.into_iter().find(|r| r.id == wanted.id);
            match found {
                Some(recording) => Ok(recording),
                None if listing.complete => bail!("{} is not on the device", label(&wanted)),
                None => {
                    ctx.ui.warn(format!(
                        "the listing of {} did not finish; downloading {} without its \
                         duration to check against",
                        wanted.date(),
                        label(&wanted)
                    ));
                    Ok(wanted.clone())
                }
            }
        })
        .await?;

    ctx.ui.line(format!(
        "Downloading {} ({}, ~{} KB)...",
        label(&recording),
        recording.duration_label(),
        group_thousands(recording.estimated_bytes() / 1024)
    ));
    let mut view = FetchView::new(&ctx.ui);
    view.start(&label(&recording));
    let fetched = ctx
        .interruptible(async {
            Ok(fetch(
                transport,
                &address,
                &key,
                &recording,
                &FetchOptions::default(),
                |event| view.on(&event),
            )
            .await?)
        })
        .await;
    view.finish();
    let fetched = fetched.context("download failed; nothing saved")?;
    let saved = save_recording(&path, &recording, &fetched.data, fetched.verified, Via::Ble)
        .with_context(|| format!("could not write {}", path.display()))?;

    ctx.ui.success(format!(
        "Saved {} bytes to {}",
        group_thousands(saved.sidecar.size),
        saved.path.display()
    ));
    if !fetched.verified {
        ctx.ui.warn(
            "the device did not announce the size, so the copy is not verified; \
             `delete --downloaded` keeps the recording on the device",
        );
    }
    if let Some(command) = &args.exec.exec {
        hook::run(command, &recording, &saved, &ctx.ui).await;
    }
    ctx.ui.emit(&json!({
        "saved": saved_json(&recording, &saved),
        "attempts": fetched.attempts,
    }));
    Ok(())
}

/// Reports a plan the way upstream does; returns whether there is anything to do.
pub(super) fn report_plan(ui: &Ui, plan: &Plan, selection: &Selection) -> bool {
    if plan.listed == 0 {
        ui.line("No recordings on the device.");
    } else if plan.selected() == 0 {
        let since = selection
            .since
            .as_ref()
            .map_or_else(String::new, ToString::to_string);
        ui.line(format!(
            "No recordings from {since} on ({} on the device).",
            plan.listed
        ));
    } else if plan.todo.is_empty() {
        ui.line(format!(
            "{} recording(s) to consider, all already downloaded (--overwrite downloads \
             them again).",
            plan.selected()
        ));
    } else {
        let existing = if plan.existing.is_empty() {
            String::new()
        } else {
            format!(" ({} already downloaded)", plan.existing.len())
        };
        ui.line(ui.paint(
            format!("{} recording(s) to download{existing}", plan.todo.len()),
            Style::Bold,
        ));
    }
    !plan.todo.is_empty()
}

/// Reports a finished batch; returns its JSON.
pub(super) fn report_batch(ui: &Ui, store: &Store, report: &SyncReport, todo: usize) -> Value {
    ui.line(ui.paint(
        format!(
            "\n{} downloaded, {} failed (into {})",
            report.saved.len(),
            report.failed.len(),
            store.root().display()
        ),
        Style::Bold,
    ));
    if !report.not_attempted.is_empty() {
        ui.warn(format!(
            "{} of {todo} recording(s) were not attempted{}",
            report.not_attempted.len(),
            if report.link_lost {
                ": the Bluetooth link was lost. If the device does not connect again, \
                 press and hold its button to restart it"
            } else {
                ""
            }
        ));
    }
    json!({
        "saved": report.saved.iter().map(|s| json!({
            "path": s.path,
            "size": s.sidecar.size,
            "sha256": s.sidecar.sha256,
            "verified": s.sidecar.verified,
        })).collect::<Vec<_>>(),
        "failed": report.failed.iter().map(|(r, e)| {
            let mut value = recording_json(r);
            value["error"] = json!(format!("{e:#}"));
            value
        }).collect::<Vec<_>>(),
        "not_attempted": report.not_attempted.iter().map(recording_json).collect::<Vec<_>>(),
        "link_lost": report.link_lost,
    })
}

pub async fn all<P: Platform>(ctx: &mut Ctx<'_, P>, args: &DownloadAllArgs) -> Result<()> {
    let selection = selection(&args.selection, args.overwrite)?;
    let store = ctx.store(args.selection.output_dir.as_deref());
    let (address, key) = ctx.device()?;
    let lock = ctx.lock("download-all").await?;
    let transport = &ctx.transport().await?;

    ctx.ui.note(format!("Connecting to {address}..."));
    let recordings = ctx
        .interruptible(async {
            Ok(list_recordings(transport, &address, &key, &Timing::default()).await?)
        })
        .await?;
    let plan = Plan::new(&store, recordings, &selection);
    let ui = ctx.ui.clone();
    let mut value = json!({ "listed": plan.listed, "existing": plan.existing.len() });
    let mut failed = false;
    if report_plan(&ui, &plan, &selection) {
        let hooks = Hooks::start(args.exec.exec.as_deref(), &ui);
        let mut view = FetchView::new(&ui);
        let mut current: Option<Recording> = None;
        let report = ctx
            .interruptible(async {
                Ok(download_each(
                    transport,
                    &address,
                    &key,
                    &store,
                    &plan.todo,
                    &FetchOptions::default(),
                    |event| match event {
                        SyncEvent::Started {
                            index,
                            total,
                            recording,
                        } => {
                            ui.line(format!(
                                "  [{index}/{total}] {} (~{} KB)",
                                label(recording),
                                group_thousands(recording.estimated_bytes() / 1024)
                            ));
                            view.start(&label(recording));
                            current = Some(recording.clone());
                        }
                        SyncEvent::Fetch(event) => view.on(&event),
                        SyncEvent::Saved(saved) => {
                            view.finish();
                            ui.success(format!(
                                "    Saved {} bytes{}",
                                group_thousands(saved.sidecar.size),
                                if saved.sidecar.verified {
                                    ""
                                } else {
                                    " (not verified: no size announced)"
                                }
                            ));
                            if let Some(recording) = &current {
                                hooks.submit(recording, saved);
                            }
                        }
                        SyncEvent::Failed { error, .. } => {
                            view.finish();
                            ui.error(format!("    {error:#}; nothing saved. Run again to retry."));
                        }
                        _ => {}
                    },
                )
                .await?)
            })
            .await;
        view.finish();
        hooks.finish().await;
        let report = report?;
        failed = !report.failed.is_empty() || !report.not_attempted.is_empty();
        value["downloads"] = report_batch(&ui, &store, &report, plan.todo.len());
    }
    if args.delete_after {
        drop(lock);
        let deleted = delete::downloaded(ctx, &store, selection.since.as_ref(), true).await?;
        failed |= !deleted.complete;
        value["deleted"] = deleted.json;
    }
    ctx.ui.emit(&value);
    if failed {
        return Err(Exit::Failed.into());
    }
    Ok(())
}

pub async fn watch<P: Platform>(ctx: &mut Ctx<'_, P>, args: &WatchArgs) -> Result<()> {
    if !(args.interval.is_finite() && args.interval > 0.0) {
        bail!("--interval must be a positive number of seconds");
    }
    #[cfg(unix)]
    if ctx.agent().await.is_some() {
        bail!(
            "an agent (the menu bar app or `pocket agent run`) is already connected and \
             downloads new recordings as they are made; see `pocket agent status`"
        );
    }
    let options = WatchOptions {
        interval: Duration::from_secs_f64(args.interval),
        selection: selection(&args.selection, false)?,
        lock: Some(ctx.lock_path()?),
        ..WatchOptions::default()
    };
    let store = ctx.store(args.selection.output_dir.as_deref());
    let (address, key) = ctx.device()?;
    let transport = &ctx.transport().await?;
    let ui = ctx.ui.clone();
    ui.line(ui.paint(format!("Watching for {address}"), Style::Bold));
    ui.line(format!("  Interval: {:.0}s", args.interval));
    ui.line(format!("  Output:   {}", store.root().display()));
    ui.line("  Press Ctrl-C to stop.\n");

    let hooks = Hooks::start(args.exec.exec.as_deref(), &ui);
    let mut view = FetchView::new(&ui);
    let mut current: Option<Recording> = None;
    let mut saved_total = 0u64;
    let stopped = tokio::select! {
        result = watch_device(transport, &address, &key, &store, &options, |event| {
            on_watch_event(&ui, &hooks, &mut view, &mut current, &mut saved_total, &event);
        }) => Some(result),
        () = ctx.platform.interrupted() => None,
    };
    view.finish();
    hooks.finish().await;
    if let Some(result) = stopped {
        let stats = result?;
        ui.note(format!(
            "{} checks, {} recordings saved.",
            stats.checks, stats.saved
        ));
    } else {
        ui.warn("stopped");
        ui.note(format!("{saved_total} recordings saved."));
    }
    Ok(())
}

fn on_watch_event(
    ui: &Ui,
    hooks: &Hooks,
    view: &mut FetchView,
    current: &mut Option<Recording>,
    saved_total: &mut u64,
    event: &WatchEvent<'_>,
) {
    let now = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
    match event {
        WatchEvent::Absent { next_check } => {
            ui.note(format!(
                "[{now}] not in range; next check in {}s",
                next_check.as_secs()
            ));
            ui.emit_line(&json!({ "event": "absent", "next_check_s": next_check.as_secs() }));
        }
        WatchEvent::Unavailable { error, next_check } => {
            ui.warn(format!(
                "[{now}] {error}; next check in {}s",
                next_check.as_secs()
            ));
            ui.emit_line(&json!({
                "event": "unavailable",
                "error": error.to_string(),
                "next_check_s": next_check.as_secs(),
            }));
        }
        WatchEvent::Found => {
            ui.line(format!("[{now}] found the device; syncing"));
            ui.emit_line(&json!({ "event": "found" }));
        }
        WatchEvent::Busy { holder } => {
            ui.warn(format!(
                "[{now}] the device is in use by {holder}; skipping this round"
            ));
            ui.emit_line(&json!({ "event": "busy", "holder": holder }));
        }
        WatchEvent::Sync(SyncEvent::Started {
            index,
            total,
            recording,
        }) => {
            ui.line(format!("  [{index}/{total}] {}", label(recording)));
            view.start(&label(recording));
            *current = Some((*recording).clone());
        }
        WatchEvent::Sync(SyncEvent::Fetch(event)) => view.on(event),
        WatchEvent::Sync(SyncEvent::Saved(saved)) => {
            view.finish();
            *saved_total += 1;
            ui.success(format!("    Saved {}", saved.path.display()));
            if let Some(recording) = current.as_ref() {
                hooks.submit(recording, saved);
                ui.emit_line(
                    &json!({ "event": "saved", "recording": saved_json(recording, saved) }),
                );
            }
        }
        WatchEvent::Sync(SyncEvent::Failed { recording, error }) => {
            view.finish();
            ui.error(format!("    {}: {error:#}", label(recording)));
            ui.emit_line(&json!({
                "event": "failed",
                "recording": recording_json(recording),
                "error": format!("{error:#}"),
            }));
        }
        WatchEvent::Synced(report) => {
            ui.line(format!(
                "[{now}] synced: {} saved, {} failed",
                report.saved.len(),
                report.failed.len()
            ));
            ui.emit_line(&json!({
                "event": "synced",
                "saved": report.saved.len(),
                "failed": report.failed.len(),
            }));
        }
        WatchEvent::Failed(error) => {
            view.finish();
            ui.error(format!("[{now}] sync failed: {error:#}"));
            ui.emit_line(&json!({ "event": "error", "error": format!("{error:#}") }));
        }
        _ => {}
    }
}
