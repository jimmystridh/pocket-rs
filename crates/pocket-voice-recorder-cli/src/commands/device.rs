//! status, time sync, usb, list.

use anyhow::{Result, bail};
use jiff::Timestamp;
use pocket_voice_recorder::{
    DeviceEvent, DeviceState, FirmwareSupport, Mark, Mode, sort_chronologically,
};
use serde_json::json;

use super::{local_state, recording_json};
use crate::cli::{ListArgs, StatusArgs, UsbArgs, UsbMode};
use crate::ui::{Style, bytes, table};
use crate::{Ctx, Platform};

pub async fn status<P: Platform>(ctx: &mut Ctx<'_, P>, args: &StatusArgs) -> Result<()> {
    let _lock = ctx.lock("status").await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let connected_at = std::time::Instant::now();
    let status = pocket.status().await;
    let mode = match &status {
        Ok(_) => pocket.mode().await.ok(),
        Err(_) => None,
    };
    let under_way = recording_under_way(&pocket);
    let synced = match (&status, args.sync_time) {
        (Ok(_), true) => Some(pocket.set_time(Timestamp::now()).await),
        _ => None,
    };
    pocket.close().await;
    let status = status?;
    let synced = synced.transpose()?.is_some();

    let ui = &ctx.ui;
    let unknown = || ui.paint("?", Style::Dim);
    ui.line(format!(
        "Battery:   {}",
        status.battery.map_or_else(unknown, |b| format!("{b}%"))
    ));
    ui.line(format!(
        "Firmware:  {}",
        status.firmware.as_ref().map_or_else(unknown, |f| {
            let note = match f.support() {
                FirmwareSupport::Full => "Bluetooth and WiFi transfer",
                FirmwareSupport::BleOnly => "Bluetooth; WiFi transfer untested",
                FirmwareSupport::Untested => "untested",
            };
            format!("{f} ({note})")
        })
    ));
    ui.line(format!(
        "Storage:   {}",
        status.storage.map_or_else(unknown, |s| format!(
            "{} of {} MB used ({}%)",
            bytes(s.used_mb()),
            bytes(s.total_mb),
            s.used_percent()
        ))
    ));
    ui.line(format!(
        "State:     {}",
        status.state.map_or_else(unknown, |s| s.to_string())
    ));
    ui.line(format!(
        "Switch:    {}",
        mode.as_ref().map_or_else(unknown, |m| match m {
            Mode::Conversation => "conversation".to_owned(),
            Mode::Call => "call".to_owned(),
            other => format!("unknown ({})", other.code()),
        })
    ));
    let still_recording = status.state.is_none_or(DeviceState::is_recording);
    let recording = under_way
        .filter(|_| still_recording)
        .map(|(name, elapsed_s)| {
            let running = status.state == Some(DeviceState::Recording);
            let since = if running {
                u32::try_from(connected_at.elapsed().as_secs()).unwrap_or(0)
            } else {
                0
            };
            (name, elapsed_s.saturating_add(since))
        });
    if let Some((name, elapsed_s)) = &recording {
        ui.line(format!(
            "Recording: {name}, {} in",
            super::record::clock(*elapsed_s)
        ));
    }
    if synced {
        ui.line("Clock:     set to this machine's (UTC)");
    }
    ui.emit(&json!({
        "battery": status.battery,
        "firmware": status.firmware.as_ref().map(ToString::to_string),
        "storage": status.storage.map(|s| json!({
            "free_mb": s.free_mb, "total_mb": s.total_mb, "used_mb": s.used_mb(),
        })),
        "state": status.state.map(state_json),
        "mode": mode.as_ref().map(Mode::code),
        "recording": recording.as_ref().map(|(name, elapsed_s)| json!({
            "name": name, "elapsed_s": elapsed_s,
        })),
        "clock_set": synced,
    }));
    Ok(())
}

/// The recording the device said was under way when the connection came up.
fn recording_under_way<L: pocket_voice_recorder::Link>(
    pocket: &pocket_voice_recorder::Pocket<L>,
) -> Option<(String, u32)> {
    let mut events = pocket.events_since(Mark::START);
    let mut found = None;
    while let Some(event) = events.try_next() {
        match event {
            DeviceEvent::RecordingInProgress { name, elapsed_s } => {
                found = Some((name, elapsed_s));
            }
            DeviceEvent::RecordingStopped => found = None,
            _ => {}
        }
    }
    found
}

/// A device state as JSON gives it.
pub(crate) fn state_json(state: DeviceState) -> String {
    match state {
        DeviceState::Unknown(code) => code.to_string(),
        known => known.to_string().to_lowercase(),
    }
}

pub async fn time_sync<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    let _lock = ctx.lock("time sync").await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let now = Timestamp::now();
    let result = pocket.set_time(now).await;
    pocket.close().await;
    result?;
    let shown = now.strftime("%Y-%m-%d %H:%M:%S UTC").to_string();
    ctx.ui.line(format!("Device clock set to {shown}."));
    ctx.ui.emit(&json!({ "clock": now.to_string() }));
    Ok(())
}

pub async fn usb<P: Platform>(ctx: &mut Ctx<'_, P>, args: &UsbArgs) -> Result<()> {
    let _lock = ctx.lock("usb").await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let result = async {
        let mut state = match args.mode {
            UsbMode::Status => None,
            UsbMode::On => pocket.set_usb(true).await?,
            UsbMode::Off => pocket.set_usb(false).await?,
        };
        // The set reply does not always carry the state.
        if state.is_none() {
            state = pocket.usb().await?;
        }
        anyhow::Ok(state)
    }
    .await;
    pocket.close().await;
    let Some(on) = result? else {
        bail!("the device did not report a USB state");
    };
    ctx.ui.line(format!(
        "USB mass storage: {}",
        if on { "on" } else { "off" }
    ));
    ctx.ui.emit(&json!({ "usb": on }));
    let wanted = match args.mode {
        UsbMode::On => Some(true),
        UsbMode::Off => Some(false),
        UsbMode::Status => None,
    };
    if wanted.is_some_and(|w| w != on) {
        bail!(
            "the device did not switch USB mass storage {}",
            if on { "off" } else { "on" }
        );
    }
    Ok(())
}

pub async fn list<P: Platform>(ctx: &mut Ctx<'_, P>, args: &ListArgs) -> Result<()> {
    let only = args
        .date
        .as_deref()
        .map(|d| super::date(d, "--date"))
        .transpose()?;
    let store = ctx.store(args.output_dir.as_deref());
    let _lock = ctx.lock("list").await?;
    let pocket = ctx.interruptible(ctx.connect()).await?;
    let result = async {
        let dates = match &only {
            Some(date) => vec![date.clone()],
            None => pocket.list_dates().await?,
        };
        let mut listings = Vec::new();
        for date in dates {
            let listing = pocket.list(&date).await?;
            listings.push((date, listing));
        }
        anyhow::Ok(listings)
    };
    let listings = ctx.interruptible(result).await;
    pocket.close().await;
    let listings = listings?;

    let ui = &ctx.ui;
    let mut recordings = Vec::new();
    let mut incomplete = Vec::new();
    for (date, listing) in listings {
        if !listing.complete {
            ui.warn(format!(
                "the listing of {date} did not finish; it may be missing recordings"
            ));
            incomplete.push(date.to_string());
        }
        for skipped in &listing.skipped {
            ui.warn(format!(
                "skipped {skipped}: its name is not safe to use as a file name"
            ));
        }
        recordings.extend(listing.recordings);
    }
    sort_chronologically(&mut recordings);
    let rows: Vec<Vec<String>> = recordings
        .iter()
        .map(|r| {
            vec![
                r.date().to_string(),
                r.name().to_string(),
                r.duration_label(),
                format!("{} KB", bytes(r.estimated_bytes() / 1024)),
                local_state(&store, r).to_owned(),
            ]
        })
        .collect();
    if recordings.is_empty() {
        ui.line("No recordings on the device.");
    } else {
        for line in table(&["Date", "Name", "Duration", "~Size", "Local"], &rows) {
            ui.line(line);
        }
        ui.line(format!("\n{} recording(s)", recordings.len()));
    }
    ui.emit(&json!({
        "recordings": recordings.iter().map(|r| {
            let mut value = recording_json(r);
            value["local"] = json!(local_state(&store, r));
            value
        }).collect::<Vec<_>>(),
        "incomplete_dates": incomplete,
    }));
    Ok(())
}
