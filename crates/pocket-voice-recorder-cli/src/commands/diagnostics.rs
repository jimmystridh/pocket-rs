//! explore, sniff, probe: raw GATT diagnostics, for firmware nobody has decoded yet.

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pocket_voice_recorder::gatt::{
    self, Characteristic, GattLink, GattTransport, Notifications, Response, as_text,
    characteristic_name, describe_bytes, mp3_from, service_name, short_uuid,
};
use pocket_voice_recorder::protocol::{Command, uuids};
use pocket_voice_recorder::{SessionKey, group_thousands};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::cli::{ProbeArgs, SniffArgs};
use crate::ui::{Style, Ui};
use crate::{Ctx, Exit, Platform};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// More than this on one characteristic is likely audio.
const HIGH_VOLUME: usize = 1000;

type GattOf<P> = <<P as Platform>::Transport as GattTransport>::Gatt;

async fn open<P: Platform>(ctx: &Ctx<'_, P>) -> Result<(GattOf<P>, Notifications)> {
    let address = ctx.settings.require_address()?.to_owned();
    let transport = ctx.platform.transport().await?;
    ctx.ui.note(format!("Connecting to {address}..."));
    ctx.interruptible(async { Ok(transport.open_gatt(&address, CONNECT_TIMEOUT).await?) })
        .await
        .with_context(|| {
            format!(
                "could not connect to {address}; make sure the device is on and not \
                 connected to the vendor app"
            )
        })
}

fn label(uuid: Uuid, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{uuid} ({name})"),
        None => uuid.to_string(),
    }
}

fn value_text(uuid: Uuid, value: &[u8]) -> String {
    if let ([percent], true) = (value, uuid == uuids::BATTERY_LEVEL) {
        return format!("{percent}%");
    }
    as_text(value).map_or_else(|| hex::encode(value), |text| format!("\"{text}\""))
}

pub async fn explore<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    ctx.step_aside().await?;
    let _lock = ctx.lock("explore").await?;
    let (link, _notifications) = open(ctx).await?;
    let explored = ctx
        .interruptible(async { Ok(gatt::explore(&link).await) })
        .await;
    let _ = link.disconnect().await;
    let explored = explored?;

    let ui = &ctx.ui;
    let mut custom = false;
    for service in &explored {
        let name = service_name(service.uuid);
        custom |= name.is_none();
        let title = match name {
            Some(_) => ui.paint(label(service.uuid, name), Style::Cyan),
            None => format!("{} (custom)", ui.paint(service.uuid, Style::Cyan)),
        };
        ui.line(title);
        for explored in &service.characteristics {
            let c = &explored.characteristic;
            let hint = c
                .properties
                .hint()
                .map_or_else(String::new, |h| format!("  << {h}"));
            ui.line(format!(
                "  {} [{}]{}",
                ui.paint(label(c.uuid, characteristic_name(c.uuid)), Style::Green),
                c.properties,
                ui.paint(hint, Style::Yellow)
            ));
            match &explored.value {
                Some(Ok(value)) => ui.line(format!("      value: {}", value_text(c.uuid, value))),
                Some(Err(_)) => ui.line("      value: (read failed)"),
                None => {}
            }
            for descriptor in &c.descriptors {
                ui.line(ui.paint(format!("      {descriptor} (descriptor)"), Style::Dim));
            }
        }
    }
    if custom {
        ui.note(
            "Custom services found. Characteristics that notify (N) may stream audio; those \
             written to (W, Wn) likely take commands. docs/protocol.md has the Pocket's map.",
        );
    }
    ui.emit(&json!({
        "services": explored.iter().map(|s| json!({
            "uuid": s.uuid,
            "name": service_name(s.uuid),
            "characteristics": s.characteristics.iter().map(|e| json!({
                "uuid": e.characteristic.uuid,
                "name": characteristic_name(e.characteristic.uuid),
                "properties": e.characteristic.properties.names(),
                "descriptors": e.characteristic.descriptors,
                "value": match &e.value {
                    Some(Ok(v)) => json!(hex::encode(v)),
                    Some(Err(error)) => json!({ "error": error }),
                    None => Value::Null,
                },
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    }));
    Ok(())
}

pub async fn sniff<P: Platform>(ctx: &mut Ctx<'_, P>, args: &SniffArgs) -> Result<()> {
    ctx.step_aside().await?;
    let _lock = ctx.lock("sniff").await?;
    let (link, mut notifications) = open(ctx).await?;
    let skip = if args.uart {
        vec![]
    } else {
        vec![uuids::UART_RX]
    };
    let ui = ctx.ui.clone();
    ui.line(ui.paint(
        format!("Listening for {}s (Ctrl-C stops early)...", args.duration),
        Style::Bold,
    ));
    let mut first_seen = Vec::new();
    let sniffed = gatt::sniff(
        &link,
        &mut notifications,
        Duration::from_secs(args.duration),
        &skip,
        ctx.platform.interrupted(),
        |n| {
            if !first_seen.contains(&n.characteristic) {
                first_seen.push(n.characteristic);
                ui.note(format!(
                    "  first data on {}: {}",
                    short_uuid(n.characteristic),
                    describe_bytes(&n.data, 16)
                ));
            }
        },
    )
    .await;
    let _ = link.disconnect().await;

    for uuid in &sniffed.subscribed {
        ui.note(format!(
            "Subscribed: {}",
            label(*uuid, characteristic_name(*uuid))
        ));
    }
    for (uuid, error) in &sniffed.refused {
        ui.warn(format!("could not subscribe to {uuid}: {error}"));
    }
    if sniffed.disconnected {
        ui.warn("the device dropped the connection");
    }
    ui.line(ui.paint(
        format!("\nSummary ({:.0}s):", sniffed.elapsed.as_secs_f64()),
        Style::Bold,
    ));
    let mut streams: Vec<_> = sniffed.streams.iter().collect();
    streams.sort_by_key(|(_, s)| std::cmp::Reverse(s.data.len()));
    if streams.is_empty() {
        ui.line(
            "No data from any characteristic. The device may need a command first: try \
             probe, or start a recording on the device and sniff again.",
        );
    }
    let seconds = sniffed.elapsed.as_secs_f64().max(f64::EPSILON);
    for (uuid, stream) in &streams {
        let line = format!(
            "  {}: {} bytes, {} packets, {:.0} B/s, last {}",
            label(**uuid, characteristic_name(**uuid)),
            group_thousands(stream.data.len() as u64),
            stream.packets,
            stream.data.len() as f64 / seconds,
            describe_bytes(&stream.last, 16)
        );
        if stream.data.len() > HIGH_VOLUME {
            ui.line(ui.paint(
                format!("{line}  << high volume (likely audio)"),
                Style::Green,
            ));
        } else {
            ui.line(line);
        }
    }
    let mut dumped = Value::Null;
    if let (Some(path), Some((_, stream))) = (&args.dump, sniffed.busiest()) {
        let path = ctx.vars.expand(path);
        let (data, kind) = match mp3_from(&stream.data) {
            Some(audio) => (audio, "MP3 audio"),
            None => (&stream.data[..], "raw data"),
        };
        std::fs::write(&path, data)
            .with_context(|| format!("could not write {}", path.display()))?;
        ui.success(format!(
            "Saved the busiest stream ({kind}, {} bytes) to {}",
            group_thousands(data.len() as u64),
            path.display()
        ));
        dumped = json!(path);
    }
    ui.emit(&json!({
        "seconds": sniffed.elapsed.as_secs_f64(),
        "subscribed": sniffed.subscribed,
        "refused": sniffed.refused.iter().map(|(u, e)| json!({ "uuid": u, "error": e })).collect::<Vec<_>>(),
        "disconnected": sniffed.disconnected,
        "streams": streams.iter().map(|(uuid, s)| json!({
            "uuid": uuid,
            "packets": s.packets,
            "bytes": s.data.len(),
        })).collect::<Vec<_>>(),
        "dump": dumped,
    }));
    Ok(())
}

/// `text`, or the bytes of `0x…` hex.
fn payload(text: &str) -> Result<Vec<u8>> {
    let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) else {
        return Ok(text.as_bytes().to_vec());
    };
    let digits: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    hex::decode(&digits).with_context(|| format!("--data {text}: not hex (two digits per byte)"))
}

/// The writable characteristic `text` names: a full UUID or its short form.
fn find(writable: &[Characteristic], text: &str) -> Result<Characteristic> {
    let full = Uuid::parse_str(text).ok();
    writable
        .iter()
        .find(|c| Some(c.uuid) == full || short_uuid(c.uuid).eq_ignore_ascii_case(text))
        .cloned()
        .ok_or_else(|| {
            let known: Vec<String> = writable.iter().map(|c| short_uuid(c.uuid)).collect();
            anyhow::anyhow!(
                "no writable characteristic {text}; the device has: {}",
                known.join(", ")
            )
        })
}

/// Sends the session key, so the command characteristic answers.
async fn authenticate<G: GattLink>(
    link: &G,
    notifications: &mut Notifications,
    key: &SessionKey,
    ui: &Ui,
) -> Result<()> {
    let command = gatt::writable(link)
        .into_iter()
        .find(|c| c.uuid == uuids::COMMAND)
        .context("the device has no command characteristic; pass --no-auth")?;
    let answers = gatt::probe(
        link,
        notifications,
        &command,
        &Command::SessionKey(key.clone()).encode(),
        Duration::from_secs(3),
    )
    .await?;
    if answers
        .iter()
        .any(|r| r.notification.data.windows(9).any(|w| w == b"MCU&SK&OK"))
    {
        ui.note("Authenticated.");
        Ok(())
    } else {
        bail!("the device did not accept the session key; pass --no-auth to probe anyway")
    }
}

struct Row {
    written: Uuid,
    sent: Vec<u8>,
    outcome: std::result::Result<Vec<Response>, String>,
}

fn show(ui: &Ui, row: &Row) {
    ui.line(format!(
        "{} << {}",
        short_uuid(row.written),
        ui.paint(describe_bytes(&row.sent, 32), Style::Yellow)
    ));
    match &row.outcome {
        Err(error) => ui.line(ui.paint(format!("    write failed: {error}"), Style::Red)),
        Ok(responses) if responses.is_empty() => ui.line(ui.paint("    ... silence", Style::Dim)),
        Ok(responses) => {
            for r in responses {
                ui.line(format!(
                    "    {} >> {} ({:.3}s)",
                    ui.paint(short_uuid(r.notification.characteristic), Style::Green),
                    describe_bytes(&r.notification.data, 32),
                    r.after.as_secs_f64()
                ));
            }
        }
    }
}

/// One connection: authenticate, subscribe, write each payload.
async fn probe_over<P: Platform>(
    ctx: &Ctx<'_, P>,
    target: Option<&str>,
    payloads: &[Vec<u8>],
    wait: Duration,
    key: Option<&SessionKey>,
) -> Result<(Vec<Row>, Vec<Characteristic>)> {
    let (link, mut notifications) = open(ctx).await?;
    let result = async {
        let writable = gatt::writable(&link);
        gatt::subscribe_all(&link, &[uuids::UART_RX]).await;
        if let Some(key) = key {
            authenticate(&link, &mut notifications, key, &ctx.ui).await?;
        }
        let Some(target) = target else {
            return Ok((Vec::new(), writable));
        };
        let characteristic = find(&writable, target)?;
        let mut rows = Vec::new();
        for payload in payloads {
            let outcome = gatt::probe(&link, &mut notifications, &characteristic, payload, wait)
                .await
                .map_err(|e| e.to_string());
            let row = Row {
                written: characteristic.uuid,
                sent: payload.clone(),
                outcome,
            };
            show(&ctx.ui, &row);
            rows.push(row);
        }
        Ok((rows, writable))
    };
    let result = ctx.interruptible(result).await;
    let _ = link.disconnect().await;
    result
}

pub async fn probe<P: Platform>(ctx: &mut Ctx<'_, P>, args: &ProbeArgs) -> Result<()> {
    ctx.step_aside().await?;
    if !(args.wait.is_finite() && args.wait >= 0.0) {
        bail!("--wait must be a number of seconds");
    }
    let wait = Duration::from_secs_f64(args.wait);
    let payloads: Vec<Vec<u8>> = match (&args.data, args.sweep) {
        (Some(data), _) => vec![payload(data)?],
        (None, true) => gatt::DEFAULT_PROBES.iter().map(|p| p.to_vec()).collect(),
        (None, false) => vec![Command::Battery.encode()],
    };
    let key = if args.no_auth {
        None
    } else if ctx.settings.has_key() {
        Some(ctx.settings.require_key()?)
    } else {
        ctx.ui
            .warn("no session key configured; probing without authenticating");
        None
    };
    let _lock = ctx.lock("probe").await?;

    let targets: Vec<String> = if args.sweep && args.characteristic.is_none() {
        let (_, writable) = probe_over(ctx, None, &[], wait, None).await?;
        ctx.ui.note(format!(
            "Probing {} writable characteristic(s) with {} payload(s), reconnecting for each",
            writable.len(),
            payloads.len()
        ));
        writable.iter().map(|c| c.uuid.to_string()).collect()
    } else {
        vec![
            args.characteristic
                .clone()
                .unwrap_or_else(|| uuids::COMMAND.to_string()),
        ]
    };

    let mut rows = Vec::new();
    for (i, target) in targets.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        match probe_over(ctx, Some(target), &payloads, wait, key.as_ref()).await {
            Ok((found, _)) => rows.extend(found),
            Err(error) if error.downcast_ref::<Exit>().is_some() => return Err(error),
            Err(error) if targets.len() > 1 => {
                ctx.ui.error(format!("probing {target}: {error:#}"));
            }
            Err(error) => return Err(error),
        }
    }

    let answered = rows
        .iter()
        .filter(|r| r.outcome.as_ref().is_ok_and(|v| !v.is_empty()))
        .count();
    ctx.ui.line(ctx.ui.paint(
        format!("\n{answered} of {} write(s) got an answer.", rows.len()),
        Style::Bold,
    ));
    if answered == 0 && !rows.is_empty() {
        ctx.ui.note(
            "Nothing answered. Press the device's button to start or stop a recording and \
             probe again, or capture what the vendor app writes (docs/protocol.md).",
        );
    }
    ctx.ui.emit(&json!({
        "writes": rows.iter().map(|r| json!({
            "characteristic": r.written,
            "sent": hex::encode(&r.sent),
            "error": r.outcome.as_ref().err(),
            "responses": r.outcome.as_ref().map(|v| v.iter().map(|resp| json!({
                "characteristic": resp.notification.characteristic,
                "data": hex::encode(&resp.notification.data),
                "text": as_text(&resp.notification.data),
                "after_s": resp.after.as_secs_f64(),
            })).collect::<Vec<_>>()).unwrap_or_default(),
        })).collect::<Vec<_>>(),
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::payload;

    #[test]
    fn payloads_are_text_or_hex() {
        assert_eq!(payload("APP&BAT").unwrap(), b"APP&BAT");
        assert_eq!(payload("0x01ff 02").unwrap(), [1, 0xff, 2]);
        assert!(payload("0x1").is_err());
        assert!(payload("0xzz").is_err());
    }
}
