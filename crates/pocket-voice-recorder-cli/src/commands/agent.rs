//! agent run, status, sync, release, reconnect.

use std::fmt::Write as _;

use anyhow::{Result, bail};
use jiff::Timestamp;
use pocket_voice_recorder::agent::{
    Agent, AgentConfig, AgentEvent, AgentStatus, LinkStatus, RecordingStatus, Work,
};
use serde_json::json;

use pocket_voice_recorder::{DeviceEvent, Mode};

use super::record::{clock, describe, event_json};
use crate::cli::{AgentCommand, AgentRunArgs};
use crate::ui::{Style, bytes};
use crate::{Ctx, Platform, Ui, credential_source};

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, command: AgentCommand) -> Result<()> {
    match command {
        AgentCommand::Run(args) => serve(ctx, &args).await,
        AgentCommand::Status => status(ctx).await,
        AgentCommand::Sync => ask(ctx, Ask::Sync).await,
        AgentCommand::Release => ask(ctx, Ask::Release).await,
        AgentCommand::Reconnect => ask(ctx, Ask::Reconnect).await,
    }
}

async fn serve<P: Platform>(ctx: &mut Ctx<'_, P>, args: &AgentRunArgs) -> Result<()> {
    if ctx.uses_agent().await {
        bail!("an agent (the menu bar app or `pocket agent run`) is already running");
    }
    let (address, key) = ctx.device()?;
    let lock_path = ctx.lock_path()?;
    let live_dir = ctx.vars.live_dir()?;
    let store = ctx.store(args.output_dir.as_deref());
    let mut config = AgentConfig::new(address.clone(), key, store, live_dir);
    config.delete_after = args.delete_after;
    config.lock_path = Some(lock_path);
    config.credentials = Some(credential_source(
        ctx.vars.clone(),
        ctx.file.path().to_owned(),
        ctx.global.address.clone(),
        ctx.global.key.clone(),
    ));
    let ui = ctx.ui.clone();
    ui.line(ui.paint(format!("Agent for {address}"), Style::Bold));
    ui.line(format!("  Output:   {}", config.store.root().display()));
    ui.line(format!("  Live:     {}", config.live_dir.display()));
    if config.delete_after {
        ui.line("  Deletes recordings from the device once saved.");
    }
    ui.line("  Press Ctrl-C to stop.\n");

    let transport = ctx.platform.transport().await?;
    let (agent, handle) = Agent::new(transport, config);
    let mut events = handle.events();
    let mut status = handle.status();

    #[cfg(unix)]
    let socket_path = ctx.vars.agent_socket()?;
    #[cfg(unix)]
    let socket = {
        let path = socket_path.clone();
        let handle = handle.clone();
        tokio::spawn(
            async move { pocket_voice_recorder::agent::socket::serve(handle, &path).await },
        )
    };

    let running = agent.run();
    let interrupted = ctx.platform.interrupted();
    tokio::pin!(running, interrupted);
    let mut shown = status.borrow().link.clone();
    let mut switch = None;
    let stopped = loop {
        tokio::select! {
            () = &mut running => break false,
            () = &mut interrupted => break true,
            event = events.recv() => match event {
                Ok(event) => show_event(&ui, &event, &mut switch),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break false,
            },
            changed = status.changed() => {
                if changed.is_err() {
                    break false;
                }
                let link = status.borrow_and_update().link.clone();
                if std::mem::discriminant(&link) != std::mem::discriminant(&shown) {
                    show_link(&ui, &link);
                    shown = link;
                }
            }
        }
    };
    #[cfg(unix)]
    {
        if socket.is_finished() {
            if let Ok(Err(error)) = socket.await {
                ui.error(format!("the agent's socket failed: {error}"));
            }
        } else {
            socket.abort();
            let _ = std::fs::remove_file(&socket_path);
        }
    }
    if stopped {
        handle.quit();
        running.await;
        ui.warn("stopped");
    }
    Ok(())
}

fn now() -> String {
    jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string()
}

fn show_link(ui: &Ui, link: &LinkStatus) {
    let text = match link {
        LinkStatus::Starting => return,
        LinkStatus::Searching { .. } => "not in range; looking".to_owned(),
        LinkStatus::Connecting => "found the device; connecting".to_owned(),
        LinkStatus::Connected { .. } => "connected".to_owned(),
        LinkStatus::Released => "let go of the device".to_owned(),
        LinkStatus::KeyRefused => "the device refused the session key".to_owned(),
        LinkStatus::Busy { holder } => format!("waiting: {holder} is using the device"),
        LinkStatus::Unavailable { reason } => format!("cannot look for the device: {reason}"),
        other => format!("{other:?}"),
    };
    ui.line(format!("[{}] {text}", now()));
    ui.emit_line(&json!({ "event": "link", "link": link }));
}

/// Prints what the agent tells, leaving out the device's answers to its questions
/// (battery, state), which `pocket agent status` shows, and the side switch unless it
/// moved.
fn show_event(ui: &Ui, event: &AgentEvent, switch: &mut Option<Mode>) {
    let (text, value) = match event {
        AgentEvent::Device(DeviceEvent::Battery(_) | DeviceEvent::State(_)) => return,
        AgentEvent::Device(DeviceEvent::Mode(mode)) if switch.as_ref() == Some(mode) => return,
        AgentEvent::Device(device) => {
            if let DeviceEvent::Mode(mode) = device {
                *switch = Some(mode.clone());
            }
            (describe(device), event_json(device))
        }
        AgentEvent::Saved {
            name,
            path,
            duration_s,
            verified,
        } => (
            format!(
                "saved {name} ({}){}: {}",
                clock(*duration_s),
                if *verified { "" } else { ", unverified" },
                path.display()
            ),
            json!({
                "event": "saved", "name": name, "path": path,
                "duration_s": duration_s, "verified": verified,
            }),
        ),
        AgentEvent::Problem(problem) => (
            format!("problem: {problem}"),
            json!({ "event": "problem", "message": problem }),
        ),
        AgentEvent::LowBattery(percent) => (
            format!("battery low: {percent}%"),
            json!({ "event": "low_battery", "percent": percent }),
        ),
        other => (
            format!("{other:?}"),
            json!({ "event": format!("{other:?}") }),
        ),
    };
    ui.line(format!("[{}] {text}", now()));
    ui.emit_line(&value);
}

async fn status<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    let status = agent_status(ctx).await?;
    let ui = &ctx.ui;
    let now = Timestamp::now();
    ui.line(format!("Link:      {}", link_label(&status.link, now)));
    if let Some(device) = &status.device {
        let unknown = || ui.paint("?", Style::Dim);
        ui.line(format!(
            "Battery:   {}",
            device.battery.map_or_else(unknown, |b| format!("{b}%"))
        ));
        if let (Some(free), Some(total)) = (device.free_mb, device.total_mb) {
            ui.line(format!(
                "Storage:   {} of {} MB free",
                bytes(free),
                bytes(total)
            ));
        }
        if let Some(mode) = &device.mode {
            ui.line(format!("Switch:    {mode}"));
        }
        if let Some(usb) = device.usb {
            ui.line(format!("USB:       {}", if usb { "on" } else { "off" }));
        }
    }
    if let Some(recording) = &status.recording {
        ui.line(format!("Recording: {}", recording_label(recording, now)));
    }
    if let Some(work) = work_label(&status.work) {
        ui.line(format!("Working:   {work}"));
    }
    if let Some(sync) = &status.last_sync {
        let mut text = format!(
            "{} saved, {} failed, {} deleted",
            sync.saved, sync.failed, sync.deleted
        );
        if let Some(error) = &sync.error {
            let _ = write!(text, " ({error})");
        }
        ui.line(format!("Last sync: {text}"));
    }
    if let Some(on_device) = &status.on_device {
        let waiting = on_device.iter().filter(|r| !r.downloaded).count();
        ui.line(format!(
            "On device: {} recording(s), {waiting} not downloaded",
            on_device.len()
        ));
    }
    ui.emit(&serde_json::to_value(&status)?);
    Ok(())
}

fn link_label(link: &LinkStatus, now: Timestamp) -> String {
    match link {
        LinkStatus::Starting => "starting".to_owned(),
        LinkStatus::Searching { next_try_at } => {
            let wait = next_try_at.duration_since(now).as_secs().max(0);
            format!("not in range; looking again in {wait}s")
        }
        LinkStatus::Connecting => "connecting".to_owned(),
        LinkStatus::Connected { since } => {
            let secs = u32::try_from(now.duration_since(*since).as_secs().max(0)).unwrap_or(0);
            format!("connected for {}", clock(secs))
        }
        LinkStatus::Released => "let go (`pocket agent reconnect` takes it back)".to_owned(),
        LinkStatus::KeyRefused => "the device refused the session key".to_owned(),
        LinkStatus::Busy { holder } => format!("waiting for {holder}"),
        LinkStatus::Unavailable { reason } => reason.clone(),
        other => format!("{other:?}"),
    }
}

fn recording_label(recording: &RecordingStatus, now: Timestamp) -> String {
    let mut text = format!(
        "{}, {} in",
        recording.name,
        clock(recording.elapsed_at(now))
    );
    if recording.paused {
        text.push_str(", paused");
    }
    if recording.live_bytes > 0 {
        let _ = write!(
            text,
            "; live copy {} KB",
            bytes(recording.live_bytes / 1024)
        );
    }
    if recording.partial {
        text.push_str(" (partial: heard from partway through)");
    }
    text
}

fn download_progress(received: u64, size: Option<u64>) -> String {
    match size {
        Some(size) if size > 0 => format!("{}%", received * 100 / size),
        _ => format!("{} KB", bytes(received / 1024)),
    }
}

fn work_label(work: &Work) -> Option<String> {
    Some(match work {
        Work::Idle => return None,
        Work::Listing => "listing the device".to_owned(),
        Work::Downloading {
            index,
            total,
            name,
            received,
            size,
        } => {
            let progress = download_progress(*received, *size);
            format!("downloading {name} ({index} of {total}), {progress}")
        }
        Work::JoiningWifi => "joining the device's WiFi".to_owned(),
        Work::DownloadingOverWifi {
            index,
            total,
            name,
            received,
            size,
        } => {
            let progress = download_progress(*received, *size);
            format!("downloading {name} over WiFi ({index} of {total}), {progress}")
        }
        Work::Deleting => "deleting downloaded recordings".to_owned(),
        other => format!("{other:?}"),
    })
}

#[derive(Clone, Copy)]
enum Ask {
    Sync,
    Release,
    Reconnect,
}

#[cfg(unix)]
async fn agent_status<P: Platform>(ctx: &Ctx<'_, P>) -> Result<AgentStatus> {
    use pocket_voice_recorder::agent::socket::{Answer, Request};
    match running(ctx).await?.request(Request::Status).await? {
        Answer::Status(status) => Ok(*status),
        other => bail!("the agent answered {other:?}"),
    }
}

#[cfg(unix)]
async fn ask<P: Platform>(ctx: &mut Ctx<'_, P>, what: Ask) -> Result<()> {
    use pocket_voice_recorder::agent::socket::{Answer, Request};
    let (request, done, key) = match what {
        Ask::Sync => (
            Request::SyncNow,
            "The agent is downloading what is new.",
            "sync",
        ),
        Ask::Release => (
            Request::Release,
            "The agent let go of the device. `pocket agent reconnect` takes it back.",
            "release",
        ),
        Ask::Reconnect => (
            Request::Reconnect,
            "The agent is looking for the device.",
            "reconnect",
        ),
    };
    match running(ctx).await?.request(request).await? {
        Answer::Done => {
            ctx.ui.line(done);
            ctx.ui.emit(&json!({ "done": key }));
            Ok(())
        }
        Answer::Failed(error) => bail!("the agent could not {key}: {error}"),
        other => bail!("the agent answered {other:?}"),
    }
}

#[cfg(unix)]
async fn running<P: Platform>(
    ctx: &Ctx<'_, P>,
) -> Result<pocket_voice_recorder::agent::socket::SocketTransport> {
    match ctx.agent().await {
        Some(agent) => Ok(agent),
        None => bail!(
            "no agent is running; start the menu bar app or `pocket agent run` (looked for {})",
            ctx.vars.agent_socket()?.display()
        ),
    }
}

#[cfg(not(unix))]
async fn agent_status<P: Platform>(_ctx: &Ctx<'_, P>) -> Result<AgentStatus> {
    bail!("talking to a running agent needs a Unix socket, which this system lacks")
}

#[cfg(not(unix))]
async fn ask<P: Platform>(_ctx: &mut Ctx<'_, P>, _what: Ask) -> Result<()> {
    bail!("talking to a running agent needs a Unix socket, which this system lacks")
}
