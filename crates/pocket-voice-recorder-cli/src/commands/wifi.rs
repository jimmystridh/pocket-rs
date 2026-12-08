//! wifi-transfer, wifi-discover.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pocket_voice_recorder::protocol::TRANSFER_PORT;
use pocket_voice_recorder::store::Store;
use pocket_voice_recorder::sync::{Plan, SyncReport};
use pocket_voice_recorder::wifi::discover::{ScanOptions, same_subnet24, scan_ports};
use pocket_voice_recorder::wifi::host::{BackendKind, ManualStep, System};
use pocket_voice_recorder::wifi::{
    Job, WifiBatchEvent, WifiEvent, WifiOptions, WifiSession, download_each, preflight,
};
use pocket_voice_recorder::{FirmwareSupport, Pocket, Recording, group_thousands};
use serde_json::json;

use super::delete;
use super::download::{report_batch, report_plan, selection};
use crate::cli::{WifiBackendArg, WifiDiscoverArgs, WifiTransferArgs};
use crate::hook::Hooks;
use crate::ui::{Progress, Style, Ui};
use crate::{Ctx, Exit, Platform, PocketOf};

fn backend(arg: WifiBackendArg) -> BackendKind {
    match arg {
        WifiBackendArg::Auto => BackendKind::Auto,
        WifiBackendArg::Networkmanager => BackendKind::NetworkManager,
        WifiBackendArg::Netsh => BackendKind::Netsh,
        WifiBackendArg::Networksetup => BackendKind::NetworkSetup,
        WifiBackendArg::Manual => BackendKind::Manual,
    }
}

fn manual_prompt(ui: &Ui) -> Box<dyn FnMut(ManualStep) + Send> {
    let ui = ui.clone();
    Box::new(move |step| match step {
        ManualStep::Join { ssid, password } => ui.line(ui.paint(
            format!("Join the WiFi network {ssid} (password {password}) now."),
            Style::Bold,
        )),
        ManualStep::Rejoin => ui.line(ui.paint(
            "The device's network is restarting: rejoin it when it is back.",
            Style::Bold,
        )),
        ManualStep::SwitchBack => {
            ui.line(ui.paint("Done: switch back to your usual network.", Style::Bold));
        }
        _ => {}
    })
}

/// What to transfer, worked out over the Bluetooth connection.
async fn jobs<L: pocket_voice_recorder::Link>(
    ui: &Ui,
    pocket: &Pocket<L>,
    store: &Store,
    args: &WifiTransferArgs,
    vars: &crate::Vars,
) -> Result<Vec<Job>> {
    let selection = selection(&args.selection, args.overwrite)?;
    if let (Some(date), Some(timestamp)) = (&args.date, &args.timestamp) {
        let wanted = super::recording(date, timestamp)?;
        let listing = pocket.list(wanted.date()).await?;
        let recording = match listing.recordings.into_iter().find(|r| r.id == wanted.id) {
            Some(recording) => recording,
            None if listing.complete => {
                bail!("{}/{} is not on the device", wanted.date(), wanted.name())
            }
            None => wanted,
        };
        let path = match &args.output {
            Some(path) => vars.expand(path),
            None => store.path_for(&recording.id),
        };
        if !args.overwrite && !pocket_voice_recorder::store::needs_download(&path) {
            ui.line(format!(
                "{} already exists (--overwrite downloads it again).",
                path.display()
            ));
            return Ok(Vec::new());
        }
        return Ok(vec![Job { recording, path }]);
    }
    let plan = Plan::new(store, pocket.recordings().await?, &selection);
    report_plan(ui, &plan, &selection);
    Ok(plan
        .todo
        .into_iter()
        .map(|recording| Job {
            path: store.path_for(&recording.id),
            recording,
        })
        .collect())
}

/// Progress shared by the session's and the batch's callbacks.
#[derive(Clone, Default)]
struct Bar(Arc<Mutex<Option<Progress>>>);

impl Bar {
    fn start(&self, ui: &Ui, label: &str) {
        let mut bar = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old) = bar.take() {
            old.clear();
        }
        *bar = Some(ui.progress(label));
    }

    fn update(&self, received: u64, total: Option<u64>) {
        let bar = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(bar) = bar.as_ref() {
            bar.update(received, total);
        }
    }

    fn clear(&self) {
        let mut bar = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old) = bar.take() {
            old.clear();
        }
    }
}

fn on_wifi_event(ui: &Ui, bar: &Bar, event: WifiEvent) {
    match event {
        WifiEvent::Joining { ssid } => ui.note(format!("Joining {ssid}...")),
        WifiEvent::Joined { ssid } => ui.note(format!("On {ssid}.")),
        WifiEvent::AccessPointRetry => {
            ui.note("The access point did not come up; restarting it...");
        }
        WifiEvent::Restarting => ui.note("Restarting the access point for the next files..."),
        WifiEvent::Retrying { reason } => {
            bar.clear();
            ui.warn(format!("{reason}; trying again on a fresh access point"));
        }
        WifiEvent::Progress(progress) => bar.update(progress.received, progress.total),
        WifiEvent::MissingEnd => {
            ui.warn("the end marker was missing; the file has the full size the device reported");
        }
        _ => {}
    }
}

/// Runs the session to the end, always putting this machine's WiFi back.
async fn transfer_over<P: Platform>(
    ctx: &Ctx<'_, P>,
    pocket: &PocketOf<P>,
    options: WifiOptions,
    jobs: &[Job],
    hooks: &Hooks,
    args: &WifiTransferArgs,
) -> Result<SyncReport> {
    let ui = ctx.ui.clone();
    let bar = Bar::default();
    let kind = args.wifi.map_or(ctx.settings.wifi_backend, backend);
    let iface = args
        .iface
        .clone()
        .or_else(|| ctx.settings.wifi_iface.clone());
    let host = ctx.platform.host_wifi(kind, iface, manual_prompt(&ui));
    ui.line("Over WiFi: this machine's WiFi switches to the device's network until done.");

    let session_ui = ui.clone();
    let session_bar = bar.clone();
    let mut session = WifiSession::new(pocket, host, ctx.platform.dialer(), options, move |e| {
        on_wifi_event(&session_ui, &session_bar, e);
    });
    let mut current: Option<Recording> = None;
    let outcome = tokio::select! {
        result = async {
            session.begin().await?;
            Ok::<_, pocket_voice_recorder::Error>(download_each(&mut session, jobs, |event| match event {
                WifiBatchEvent::Started { index, total, recording } => {
                    ui.line(format!("  [{index}/{total}] {}/{}", recording.date(), recording.name()));
                    bar.start(&ui, &format!("{}/{}", recording.date(), recording.name()));
                    current = Some(recording.clone());
                }
                WifiBatchEvent::Saved { saved, transfer } => {
                    bar.clear();
                    ui.success(format!(
                        "    Saved {} bytes to {} ({} KB/s)",
                        group_thousands(saved.sidecar.size),
                        saved.path.display(),
                        group_thousands((transfer.rate() / 1024.0) as u64)
                    ));
                    if let Some(recording) = &current {
                        hooks.submit(recording, saved);
                    }
                }
                WifiBatchEvent::Failed { error, .. } => {
                    bar.clear();
                    ui.error(format!("    Failed: {error:#}"));
                }
                _ => {}
            })
            .await)
        } => result.map_err(anyhow::Error::from),
        () = ctx.platform.interrupted() => Err(Exit::Interrupted.into()),
    };
    bar.clear();
    if let Err(error) = session.close().await {
        ui.error(format!(
            "could not put this machine's WiFi back: {error}. Switch back to your usual \
             network by hand."
        ));
    }
    outcome
}

pub async fn transfer<P: Platform>(ctx: &mut Ctx<'_, P>, args: &WifiTransferArgs) -> Result<()> {
    ctx.step_aside().await?;
    let store = ctx.store(args.selection.output_dir.as_deref());
    let since = selection(&args.selection, args.overwrite)?.since;
    let lock = ctx.lock("wifi-transfer").await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let ui = ctx.ui.clone();

    let prepared = async {
        let firmware = preflight(&pocket, args.force).await?;
        if firmware.support() != FirmwareSupport::Full {
            ui.note(format!(
                "Firmware {firmware} is untested; restarting the access point for every file."
            ));
        }
        let jobs = jobs(&ui, &pocket, &store, args, &ctx.vars).await?;
        anyhow::Ok((firmware, jobs))
    };
    let prepared = ctx.interruptible(prepared).await;
    let (firmware, jobs) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            pocket.close().await;
            return Err(error);
        }
    };

    let mut value = json!({ "firmware": firmware.as_str() });
    let mut link_lost = false;
    let mut failed = false;
    if jobs.is_empty() {
        pocket.close().await;
    } else {
        let hooks = Hooks::start(args.exec.exec.as_deref(), &ui);
        let report = transfer_over(
            ctx,
            &pocket,
            WifiOptions::for_firmware(&firmware),
            &jobs,
            &hooks,
            args,
        )
        .await;
        hooks.finish().await;
        pocket.close().await;
        let report = match report {
            Ok(report) => report,
            Err(error) if error.downcast_ref::<Exit>() == Some(&Exit::Interrupted) => {
                ui.warn(
                    "interrupted. If this machine is still on the device's network, switch \
                     back to your usual one.",
                );
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        link_lost = report.link_lost;
        failed = !report.failed.is_empty() || !report.not_attempted.is_empty();
        value["downloads"] = report_batch(&ui, &store, &report, jobs.len());
    }
    drop(lock);

    if args.delete_after && link_lost {
        ui.warn(
            "not deleting anything from the device: the Bluetooth link was lost. Run \
             `pocket delete --downloaded` once it connects again.",
        );
    } else if args.delete_after {
        if !jobs.is_empty() {
            // The access point was up: let the device leave AP mode first.
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let deleted = delete::downloaded(ctx, &store, since.as_ref(), true).await?;
        failed |= !deleted.complete;
        value["deleted"] = deleted.json;
    }
    ctx.ui.emit(&value);
    if failed {
        return Err(Exit::Failed.into());
    }
    Ok(())
}

pub async fn discover<P: Platform>(ctx: &mut Ctx<'_, P>, args: &WifiDiscoverArgs) -> Result<()> {
    if args.start_port > args.end_port {
        bail!(
            "--start-port ({}) is above --end-port ({})",
            args.start_port,
            args.end_port
        );
    }
    let start = args.start_port.max(1);
    let host = args.host;
    let ui = ctx.ui.clone();
    let local = ctx.platform.system().local_address_for(host);
    match local {
        Some(local) if same_subnet24(local, host) => {}
        _ if args.force => {}
        None => {
            ui.warn(format!(
                "no route to {host}. Join the device's WiFi network first (or pass --force)."
            ));
            ui.emit(&json!({ "host": host, "swept": false }));
            return Ok(());
        }
        Some(local) => {
            ui.warn(format!(
                "this machine ({local}) is not on {host}'s network, so something else may \
                 answer for it. Join the device's WiFi network first (or pass --force)."
            ));
            ui.emit(&json!({ "host": host, "swept": false }));
            return Ok(());
        }
    }

    let count = usize::from(args.end_port - start) + 1;
    ui.line(ui.paint(
        format!(
            "Sweeping {host} ({} ports)...",
            group_thousands(count as u64)
        ),
        Style::Bold,
    ));
    let options = ScanOptions {
        ports: start..=args.end_port,
        ..ScanOptions::default()
    };
    let scan = ctx
        .interruptible(async {
            Ok(scan_ports(host, &options, |port| ui.note(format!("  open: {port}"))).await)
        })
        .await
        .context("sweep")?;

    if !scan.open.is_empty() {
        let listed: Vec<String> = scan.open.iter().map(ToString::to_string).collect();
        ui.line(ui.paint(
            format!(
                "\n{} open port(s) on {host}: {}",
                scan.open.len(),
                listed.join(", ")
            ),
            Style::Green,
        ));
        if scan.open.contains(&TRANSFER_PORT) {
            ui.line(format!(
                "{TRANSFER_PORT} is the transfer socket known from firmware 1.7 and 1.8."
            ));
        }
        ui.line(
            "On firmware other than 1.7 and 1.8, please report what you found to \
             pocket-libre: https://github.com/shahcolate/pocket-libre/issues",
        );
    } else if !scan.reliable {
        ui.error(format!(
            "sweep incomplete; do not report this as a result. {} The sweep ran out of \
             file descriptors, so ports may show as closed when they are not. Raise the \
             limit (ulimit -n 4096) and try again.",
            scan.error.as_deref().unwrap_or_default()
        ));
    } else {
        ui.line(format!(
            "\nNothing listening on {host}: swept {} ports{}.",
            group_thousands(scan.scanned as u64),
            local.map_or_else(String::new, |l| format!(" from {l}"))
        ));
        ui.line(format!(
            "On firmware 1.7 and 1.8, {TRANSFER_PORT} listens only while the access point \
             is up and has transfer connections left (one per session on 1.7, two on 1.8)."
        ));
    }
    ui.emit(&json!({
        "host": host,
        "swept": true,
        "open": scan.open,
        "scanned": scan.scanned,
        "reliable": scan.reliable,
        "error": scan.error,
    }));
    if !scan.reliable && scan.open.is_empty() {
        return Err(Exit::Failed.into());
    }
    Ok(())
}
