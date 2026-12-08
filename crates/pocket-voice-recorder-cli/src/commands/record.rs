//! record start, pause, resume, stop, listen; events.

use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use pocket_voice_recorder::{DeviceEvent, Link, LivePacket, Mark, Mode, Pocket, StopOutcome};
use serde_json::{Value, json};

use crate::cli::{ListenArgs, RecordCommand};
use crate::{Ctx, Exit, Platform};

/// How long after connecting the device has to say a recording is under way.
const IN_PROGRESS_WAIT: Duration = Duration::from_millis(1500);

/// How often a direct connection that only listens asks for the battery, as the vendor
/// app does, so the device keeps it.
const HEARTBEAT: Duration = Duration::from_secs(30);

/// How long `--from-start` waits for the agent to write what this command has heard.
const SPLICE_WAIT: Duration = Duration::from_secs(2);

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, command: RecordCommand) -> Result<()> {
    match command {
        RecordCommand::Start => start(ctx).await,
        RecordCommand::Pause => change(ctx, "pause").await,
        RecordCommand::Resume => change(ctx, "resume").await,
        RecordCommand::Stop => stop(ctx).await,
        RecordCommand::Listen(args) => listen(ctx, &args).await,
    }
}

async fn start<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    let _lock = ctx.lock("record start").await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let started = pocket.start_recording().await;
    pocket.close().await;
    let started = started?;
    let mode = started.mode.as_ref().map(mode_label);
    ctx.ui.line(match &mode {
        Some(mode) => format!("Recording {} ({mode}).", started.name),
        None => format!("Recording {}.", started.name),
    });
    ctx.ui.emit(&json!({
        "name": started.name,
        "mode": started.mode.as_ref().map(Mode::code),
    }));
    Ok(())
}

async fn change<P: Platform>(ctx: &mut Ctx<'_, P>, action: &str) -> Result<()> {
    let _lock = ctx.lock(&format!("record {action}")).await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let result = match action {
        "pause" => pocket.pause_recording().await,
        _ => pocket.resume_recording().await,
    };
    pocket.close().await;
    result?;
    let (done, state) = match action {
        "pause" => ("Paused.", "paused"),
        _ => ("Resumed.", "recording"),
    };
    ctx.ui.line(done);
    ctx.ui.emit(&json!({ "state": state }));
    Ok(())
}

async fn stop<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    let _lock = ctx.lock("record stop").await?;
    let through_agent = ctx.uses_agent().await;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let outcome = pocket.stop_recording().await;
    pocket.close().await;
    let stopped = match outcome? {
        StopOutcome::Stopped => {
            ctx.ui.line(if through_agent {
                "Stopped. The agent downloads it now."
            } else {
                "Stopped."
            });
            true
        }
        StopOutcome::NotRecording => {
            ctx.ui.line("Nothing was recording.");
            false
        }
    };
    ctx.ui.emit(&json!({ "stopped": stopped }));
    Ok(())
}

/// A recording under way when the connection came up, as the device reports it right
/// after the session key.
async fn in_progress<L: Link>(pocket: &Pocket<L>) -> Option<(String, u32)> {
    let mut events = pocket.events_since(Mark::START);
    let found = async {
        while let Some(event) = events.next().await {
            if let DeviceEvent::RecordingInProgress { name, elapsed_s } = event {
                return Some((name, elapsed_s));
            }
        }
        None
    };
    tokio::time::timeout(IN_PROGRESS_WAIT, found)
        .await
        .ok()
        .flatten()
}

/// Where `listen` writes.
enum Sink {
    Stdout,
    File(File),
}

impl Sink {
    fn write<P: Platform>(&mut self, ctx: &Ctx<'_, P>, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Stdout => ctx.ui.bytes(bytes),
            Self::File(file) => file.write_all(bytes).context("writing the recording")?,
        }
        Ok(())
    }
}

async fn listen<P: Platform>(ctx: &mut Ctx<'_, P>, args: &ListenArgs) -> Result<()> {
    let _lock = ctx.lock("record listen").await?;
    let through_agent = ctx.uses_agent().await;
    let live_path = if args.from_start {
        live_copy(ctx).await?
    } else {
        None
    };
    let mut sink = match &args.output {
        Some(path) => Sink::File(
            File::create(path).with_context(|| format!("cannot write {}", path.display()))?,
        ),
        None => Sink::Stdout,
    };
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let result = ctx
        .interruptible(follow(
            ctx,
            &pocket,
            &mut sink,
            live_path.as_deref(),
            !through_agent,
        ))
        .await;
    pocket.close().await;
    let written = result?;
    if let Some(path) = &args.output {
        ctx.ui
            .note(format!("Wrote {written} bytes to {}.", path.display()));
        ctx.ui.emit(&json!({ "bytes": written, "path": path }));
    }
    Ok(())
}

/// The running agent's live copy of the recording under way, for `--from-start`.
async fn live_copy<P: Platform>(ctx: &Ctx<'_, P>) -> Result<Option<std::path::PathBuf>> {
    #[cfg(unix)]
    if let Some(agent) = ctx.agent().await {
        use pocket_voice_recorder::agent::socket::{Answer, Request};
        if let Answer::Status(status) = agent.request(Request::Status).await? {
            return Ok(status.recording.and_then(|recording| recording.live_path));
        }
        return Ok(None);
    }
    ctx.ui.warn(
        "--from-start needs a running agent (the menu bar app or `pocket agent run`); \
         listening from now",
    );
    Ok(None)
}

/// Writes the recording as it streams until it stops; returns the bytes written.
async fn follow<P: Platform, L: Link>(
    ctx: &Ctx<'_, P>,
    pocket: &Pocket<L>,
    sink: &mut Sink,
    live_path: Option<&Path>,
    heartbeat: bool,
) -> Result<u64> {
    let mut audio = pocket.live_audio().await?;
    let mut events = pocket.events();
    let ui = &ctx.ui;
    if let Some((name, elapsed_s)) = in_progress(pocket).await {
        ui.note(format!("Listening to {name}, {} in.", clock(elapsed_s)));
    } else {
        ui.note("Waiting for a recording to start...");
        loop {
            match events.next().await {
                Some(DeviceEvent::RecordingStarted { name }) => {
                    ui.note(format!("Listening to {name}."));
                    break;
                }
                Some(_) => {}
                None => return Err(lost(ctx)),
            }
        }
    }
    let mut pending_copy = live_path;
    let mut written = 0u64;
    let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
    let mut take = async |packet: LivePacket| -> Result<()> {
        match packet {
            LivePacket::Audio(bytes) => {
                let bytes = match pending_copy.take() {
                    Some(path) => spliced(path, &bytes).await,
                    None => bytes,
                };
                sink.write(ctx, &bytes)?;
                written += bytes.len() as u64;
            }
            LivePacket::Missed(count) => {
                ui.warn(format!("{count} packets were lost: the output has a gap"));
            }
        }
        Ok(())
    };
    loop {
        tokio::select! {
            packet = audio.next() => match packet {
                Some(packet) => take(packet).await?,
                None => return Err(lost(ctx)),
            },
            event = events.next() => match event {
                Some(DeviceEvent::RecordingStopped) => {
                    while let Some(packet) = audio.try_next() {
                        take(packet).await?;
                    }
                    break;
                }
                Some(DeviceEvent::RecordingPaused) => ui.note("Paused."),
                Some(DeviceEvent::RecordingResumed) => ui.note("Resumed."),
                Some(_) => {}
                None => return Err(lost(ctx)),
            },
            _ = beat.tick(), if heartbeat => {
                let _ = pocket.battery().await;
            }
        }
    }
    if let Some(path) = pending_copy {
        let copy = std::fs::read(path).unwrap_or_default();
        sink.write(ctx, &copy)?;
        written += copy.len() as u64;
    }
    ui.note("The recording stopped.");
    Ok(written)
}

fn lost<P: Platform>(ctx: &Ctx<'_, P>) -> anyhow::Error {
    ctx.ui
        .error("the connection dropped before the recording stopped");
    Exit::Failed.into()
}

/// What the live copy at `path` holds, joined to `first`, the first packet heard here.
/// The agent writes every packet to the copy as it arrives, so `first` is in it soon
/// after this command hears it.
async fn spliced(path: &Path, first: &[u8]) -> Vec<u8> {
    let deadline = tokio::time::Instant::now() + SPLICE_WAIT;
    loop {
        let copy = std::fs::read(path).unwrap_or_default();
        if let Some(at) = position_of(&copy, first) {
            let mut joined = copy;
            joined.truncate(at);
            joined.extend_from_slice(first);
            return joined;
        }
        if tokio::time::Instant::now() >= deadline {
            let mut joined = copy;
            joined.extend_from_slice(first);
            return joined;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Where `packet` last occurs in `copy`.
fn position_of(copy: &[u8], packet: &[u8]) -> Option<usize> {
    if packet.is_empty() || packet.len() > copy.len() {
        return None;
    }
    copy.windows(packet.len())
        .rposition(|window| window == packet)
}

pub async fn events<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    let _lock = ctx.lock("events").await?;
    let through_agent = ctx.uses_agent().await;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let ui = ctx.ui.clone();
    ui.note("Following the device. Press Ctrl-C to stop.");
    let follow = async {
        let mut events = pocket.events_since(Mark::START);
        let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
        loop {
            tokio::select! {
                event = events.next() => match event {
                    Some(event) => {
                        let now = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
                        ui.line(format!("[{now}] {}", describe(&event)));
                        ui.emit_line(&event_json(&event));
                    }
                    None => return Err(lost(ctx)),
                },
                _ = beat.tick(), if !through_agent => {
                    let _ = pocket.battery().await;
                }
            }
        }
    };
    let result: Result<()> = tokio::select! {
        result = follow => result,
        () = ctx.platform.interrupted() => Ok(()),
    };
    pocket.close().await;
    result
}

fn mode_label(mode: &Mode) -> String {
    match mode {
        Mode::Conversation => "conversation mode".to_owned(),
        Mode::Call => "call mode".to_owned(),
        other => format!("mode {}", other.code()),
    }
}

/// Seconds as m:ss, or h:mm:ss from an hour.
pub(crate) fn clock(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub(crate) fn describe(event: &DeviceEvent) -> String {
    match event {
        DeviceEvent::Mode(mode) => format!("side switch: {}", mode_label(mode)),
        DeviceEvent::RecordingStarted { name } => format!("recording started: {name}"),
        DeviceEvent::RecordingInProgress { name, elapsed_s } => {
            format!("recording under way: {name}, {} in", clock(*elapsed_s))
        }
        DeviceEvent::RecordingPaused => "recording paused".to_owned(),
        DeviceEvent::RecordingResumed => "recording resumed".to_owned(),
        DeviceEvent::RecordingStopped => "recording stopped".to_owned(),
        DeviceEvent::State(state) => format!("state: {state}"),
        DeviceEvent::Battery(percent) => format!("battery: {percent}%"),
        DeviceEvent::WifiUp => "WiFi access point up".to_owned(),
        DeviceEvent::WifiDown => "WiFi access point down".to_owned(),
        DeviceEvent::Shutdown => "shutting down".to_owned(),
        other => format!("{other:?}"),
    }
}

pub(crate) fn event_json(event: &DeviceEvent) -> Value {
    match event {
        DeviceEvent::Mode(mode) => json!({ "event": "mode", "mode": mode.code() }),
        DeviceEvent::RecordingStarted { name } => {
            json!({ "event": "recording_started", "name": name })
        }
        DeviceEvent::RecordingInProgress { name, elapsed_s } => {
            json!({ "event": "recording_in_progress", "name": name, "elapsed_s": elapsed_s })
        }
        DeviceEvent::RecordingPaused => json!({ "event": "recording_paused" }),
        DeviceEvent::RecordingResumed => json!({ "event": "recording_resumed" }),
        DeviceEvent::RecordingStopped => json!({ "event": "recording_stopped" }),
        DeviceEvent::State(state) => {
            json!({ "event": "state", "state": super::device::state_json(*state) })
        }
        DeviceEvent::Battery(percent) => json!({ "event": "battery", "percent": percent }),
        DeviceEvent::WifiUp => json!({ "event": "wifi_up" }),
        DeviceEvent::WifiDown => json!({ "event": "wifi_down" }),
        DeviceEvent::Shutdown => json!({ "event": "shutdown" }),
        other => json!({ "event": format!("{other:?}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_is_found_where_it_last_occurs() {
        assert_eq!(position_of(b"abcabc", b"bc"), Some(4));
        assert_eq!(position_of(b"abc", b"x"), None);
        assert_eq!(position_of(b"ab", b"abc"), None);
        assert_eq!(position_of(b"abc", b""), None);
    }

    #[test]
    fn durations_read_as_a_clock() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(75), "1:15");
        assert_eq!(clock(3725), "1:02:05");
    }
}
