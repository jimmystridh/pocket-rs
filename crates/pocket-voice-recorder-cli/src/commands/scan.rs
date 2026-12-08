//! scan.

use std::time::Duration;

use anyhow::{Result, bail};
use pocket_voice_recorder::{Advertisement, Transport};
use serde_json::json;

use crate::cli::ScanArgs;
use crate::ui::{Style, table};
use crate::{Ctx, Platform};

/// Every device seen within `seconds`, with whether it looks like a Pocket.
pub async fn scan_for<P: Platform>(ctx: &Ctx<'_, P>, seconds: f64) -> Result<Vec<Advertisement>> {
    if !(seconds.is_finite() && seconds > 0.0) {
        bail!("--timeout must be a positive number of seconds");
    }
    let transport = ctx.platform.transport().await?;
    ctx.ui.note(format!(
        "Scanning for {seconds:.0}s... (press the button to wake the device)"
    ));
    ctx.interruptible(async { Ok(transport.scan(Duration::from_secs_f64(seconds)).await?) })
        .await
}

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, args: &ScanArgs) -> Result<()> {
    ctx.step_aside().await?;
    let found = scan_for(ctx, args.timeout).await?;
    let shown: Vec<&Advertisement> = found
        .iter()
        .filter(|a| args.all || a.is_likely_pocket())
        .collect();
    let ui = &ctx.ui;
    if shown.is_empty() {
        ui.line(if args.all {
            "No devices found.".to_owned()
        } else {
            format!(
                "No Pocket found ({} other device(s); --all lists them). Wake it with its \
                 button and close the vendor app: it takes one connection at a time.",
                found.len()
            )
        });
    } else {
        let rows: Vec<Vec<String>> = shown
            .iter()
            .map(|a| {
                let name = a.name.clone().unwrap_or_else(|| "(no name)".into());
                let name = if a.is_likely_pocket() {
                    ui.paint(name, Style::Green)
                } else {
                    name
                };
                vec![
                    name,
                    a.address.clone(),
                    a.rssi.map_or_else(|| "?".into(), |r| format!("{r} dBm")),
                ]
            })
            .collect();
        for line in table(&["Name", "Address", "Signal"], &rows) {
            ui.line(line);
        }
        if shown.iter().any(|a| a.is_likely_pocket()) {
            ui.note("Use the address with --address, or save it: pocket setup");
        }
    }
    ui.emit(&json!({
        "devices": shown.iter().map(|a| json!({
            "name": a.name,
            "address": a.address,
            "rssi": a.rssi,
            "pocket": a.is_likely_pocket(),
        })).collect::<Vec<_>>(),
    }));
    Ok(())
}
