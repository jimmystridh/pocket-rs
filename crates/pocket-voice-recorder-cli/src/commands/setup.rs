//! setup: the device, its session key, and where recordings go.

use std::time::Duration;

use anyhow::{Result, bail};
use pocket_voice_recorder::{Advertisement, Pocket, SessionKey, Transport};
use serde_json::json;

use crate::config::{DEFAULT_OUTPUT_DIR, Setting};
use crate::ui::Style;
use crate::{Ctx, Platform};

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>) -> Result<()> {
    ctx.step_aside().await?;
    let ui = ctx.ui.clone();
    if ui.is_json() {
        bail!("setup asks questions; it has no --json output");
    }
    ui.line(ui.paint("Pocket setup", Style::Bold));
    ui.line(format!(
        "Settings are saved to {}. Press Enter to keep a value.",
        ctx.file.path().display()
    ));

    ui.line(ui.paint("\nStep 1: the device", Style::Cyan));
    ui.note("Scanning for a Pocket (press its button to wake it)...");
    let found = match ctx.platform.transport().await {
        Ok(transport) => ctx
            .interruptible(async { Ok(transport.scan(Duration::from_secs(5)).await?) })
            .await
            .unwrap_or_else(|e| {
                ui.warn(format!("Bluetooth scan failed: {e:#}"));
                Vec::new()
            }),
        Err(e) => {
            ui.warn(format!("Bluetooth is not available: {e:#}"));
            Vec::new()
        }
    };
    let pockets: Vec<_> = found
        .into_iter()
        .filter(Advertisement::is_likely_pocket)
        .collect();
    for pocket in &pockets {
        ui.line(format!(
            "  Found {} ({})",
            ui.paint(pocket.name.as_deref().unwrap_or("?"), Style::Green),
            pocket.address
        ));
    }
    let current = ctx.file.get(Setting::Address).map(str::to_owned);
    let suggested = pockets
        .first()
        .map(|p| p.address.clone())
        .or_else(|| current.clone());
    if suggested.is_none() {
        ui.warn("no Pocket found; you can enter its address by hand or run setup again");
    }
    let address = ctx.prompter.input("Device address", suggested.as_deref())?;
    if !address.is_empty() {
        ctx.file.set(Setting::Address, &address);
    }

    ui.line(ui.paint("\nStep 2: the session key", Style::Cyan));
    ui.note(
        "16 characters that authenticate the Bluetooth connection. Capture it from the \
         vendor app's APP&SK& write (see docs/protocol.md), or leave it blank and pair a \
         reset Pocket without the app: pocket pair",
    );
    let has_key = ctx.file.get(Setting::SessionKey).is_some();
    let prompt = if has_key {
        "Session key (Enter keeps the current one)"
    } else {
        "Session key"
    };
    let typed = ctx.prompter.secret(prompt)?;
    if !typed.is_empty() {
        let key: SessionKey = typed.parse()?;
        if !key.is_canonical() {
            ui.warn("session keys are 16 letters and digits; double-check the value");
        }
        ctx.file.set(Setting::SessionKey, key.expose());
    }

    ui.line(ui.paint("\nStep 3: where recordings go", Style::Cyan));
    let directory = ctx.prompter.input(
        "Save recordings to",
        Some(
            ctx.file
                .get(Setting::OutputDir)
                .unwrap_or(DEFAULT_OUTPUT_DIR),
        ),
    )?;
    if !directory.is_empty() {
        ctx.file.set(Setting::OutputDir, &directory);
    }

    ctx.file.save()?;
    ui.success(format!("\nConfig saved to {}", ctx.file.path().display()));

    let address = ctx.file.get(Setting::Address).map(str::to_owned);
    let key = ctx
        .file
        .get(Setting::SessionKey)
        .map(str::parse::<SessionKey>);
    match (address, key) {
        (Some(address), Some(Ok(key))) => {
            if ctx
                .prompter
                .confirm("Test the connection to the device?", true)?
            {
                let tested = ctx
                    .interruptible(async {
                        let transport = ctx.platform.transport().await?;
                        let pocket = Pocket::connect(transport, &address, &key).await?;
                        let battery = pocket.battery().await;
                        pocket.close().await;
                        Ok(battery?)
                    })
                    .await;
                match tested {
                    Ok(battery) => ui.success(format!("Connected. Battery: {battery}%")),
                    Err(e) => {
                        ui.warn(format!("connection failed: {e:#}"));
                        ui.note("Make sure the device is awake (press its button).");
                    }
                }
            }
        }
        (_, None) => {
            ui.warn(
                "no session key configured; device commands will not work until there is \
                 one. Pair a reset Pocket without the vendor app with `pocket pair`, or \
                 capture the app's key and run `pocket config set device.session_key KEY`.",
            );
        }
        _ => {}
    }

    ui.line(ui.paint("\nSetup complete.", Style::Green));
    ui.line("  pocket status         battery, storage and firmware");
    ui.line("  pocket list           recordings on the device");
    ui.line("  pocket download-all   download what is new");
    ui.emit(&json!({ "config": ctx.file.path() }));
    Ok(())
}
