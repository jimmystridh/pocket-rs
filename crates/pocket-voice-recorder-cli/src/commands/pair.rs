//! pair.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pocket_voice_recorder::pair::{PairEvent, PairOptions, PairOutcome, pair};
use pocket_voice_recorder::{Advertisement, SessionKey, Transport};
use serde_json::json;

use crate::cli::PairArgs;
use crate::config::{Setting, create_private, write_private};
use crate::ui::Style;
use crate::{Ctx, Exit, Platform};

/// Writes `text` to a new `<path>.<stamp>.bak`, owner-only from the start; never
/// overwrites one.
fn write_backup(path: &Path, text: &str) -> Result<PathBuf> {
    let stamp = jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M%S")
        .to_string();
    let file_name = path.file_name().map_or_else(
        || "config.toml".into(),
        |n| n.to_string_lossy().into_owned(),
    );
    for n in 1..100 {
        let suffix = if n == 1 {
            stamp.clone()
        } else {
            format!("{stamp}-{n}")
        };
        let backup = path.with_file_name(format!("{file_name}.{suffix}.bak"));
        match create_private(&backup) {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                return Ok(backup);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(e).with_context(|| format!("could not write {}", backup.display()));
            }
        }
    }
    bail!("too many backups of {} named {stamp}", path.display())
}

/// The config as it was, to put back if the device never saw the new key.
struct Previous {
    path: PathBuf,
    text: Option<String>,
    backup: Option<PathBuf>,
}

impl Previous {
    fn take(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        let backup = text.as_deref().map(|t| write_backup(path, t)).transpose()?;
        Ok(Self {
            path: path.to_owned(),
            text,
            backup,
        })
    }

    fn note(&self) -> String {
        self.backup.as_ref().map_or_else(String::new, |b| {
            format!(" The previous config is in {}.", b.display())
        })
    }

    fn restore(&self) -> Result<()> {
        match &self.text {
            Some(text) => write_private(&self.path, text.as_bytes())?,
            None => match fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
        }
        if let Some(backup) = &self.backup {
            // The config itself is the old one again.
            let _ = fs::remove_file(backup);
        }
        Ok(())
    }
}

/// The address from --address or the environment (not the config: pairing is for a
/// device that is not set up yet), else the one Pocket in range.
async fn address<P: Platform>(ctx: &Ctx<'_, P>) -> Result<String> {
    if let Some(address) = ctx
        .global
        .address
        .clone()
        .filter(|a| !a.is_empty())
        .or_else(|| ctx.vars.get("POCKET_ADDRESS").map(str::to_owned))
    {
        return Ok(address);
    }
    ctx.ui.note("Looking for a Pocket in range...");
    let transport = ctx.platform.transport().await?;
    let found = ctx
        .interruptible(async { Ok(transport.scan(Duration::from_secs(5)).await?) })
        .await?;
    let pockets: Vec<_> = found
        .into_iter()
        .filter(Advertisement::is_likely_pocket)
        .collect();
    match pockets.as_slice() {
        [] => {
            ctx.ui.error(
                "no Pocket found. Make sure it is reset (the LED pulses blue), nearby, and \
                 not connected to a phone.",
            );
            Err(Exit::Failed.into())
        }
        [one] => {
            ctx.ui.line(format!(
                "Found {} ({})",
                one.name.as_deref().unwrap_or("?"),
                one.address
            ));
            Ok(one.address.clone())
        }
        several => {
            let listing: Vec<String> = several
                .iter()
                .map(|a| format!("  {}  {}", a.name.as_deref().unwrap_or("?"), a.address))
                .collect();
            bail!(
                "several Pockets in range; pick one with --address:\n{}",
                listing.join("\n")
            )
        }
    }
}

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, args: &PairArgs) -> Result<()> {
    ctx.step_aside().await?;
    let key = match &args.new_key {
        Some(text) => {
            let key: SessionKey = text.parse().context("--new-key")?;
            if !key.is_canonical() {
                bail!("--new-key must be 16 letters and digits");
            }
            key
        }
        None => SessionKey::generate(),
    };
    let _lock = ctx.lock("pair").await?;
    let address = address(ctx).await?;

    let configured_address = ctx.file.get(Setting::Address).map(str::to_owned);
    let configured_key = ctx.file.get(Setting::SessionKey).is_some();
    if (configured_address.is_some() || configured_key) && !args.yes {
        let question = format!(
            "This replaces the configured device ({}){} in the config. Continue?",
            configured_address.as_deref().unwrap_or("no address"),
            if configured_key {
                " and its session key"
            } else {
                ""
            }
        );
        if !ctx.prompter.confirm(&question, false)? {
            bail!("aborted; nothing changed");
        }
    }

    // The previous config goes to a backup first: its key may be the only copy of one
    // the device still expects. Then the new key is saved before it is sent: once the
    // device takes it, it refuses every other, so it must not be lost if this run dies.
    let previous = Previous::take(ctx.file.path())?;
    ctx.file.set(Setting::Address, &address);
    ctx.file.set(Setting::SessionKey, key.expose());
    ctx.file.save()?;
    let kept = previous.note();
    let config_path = ctx.file.path().display().to_string();

    let transport = ctx.platform.transport().await?;
    let sent = AtomicBool::new(false);
    let ui = ctx.ui.clone();
    let result = ctx
        .interruptible(async {
            Ok(pair(
                transport,
                &address,
                &key,
                &PairOptions::default(),
                |event| match event {
                    PairEvent::KeySent => {
                        sent.store(true, Ordering::SeqCst);
                        ui.note("Sending the new session key...");
                    }
                    PairEvent::Checking { attempt } => {
                        ui.note(format!(
                            "Checking the pairing over a new connection ({attempt})..."
                        ));
                    }
                    _ => {}
                },
            )
            .await?)
        })
        .await;

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) if sent.load(Ordering::SeqCst) => {
            // Once the key has gone out the device may have taken it, so it stays.
            if error.downcast_ref::<Exit>().is_none() {
                ui.error(format!(
                    "the connection failed during pairing: {error:#}. The device may have \
                     taken the key, so it stays in the config: check with `pocket status`.{kept}"
                ));
                return Err(Exit::Failed.into());
            }
            return Err(error);
        }
        Err(error) => {
            previous.restore()?;
            if error.downcast_ref::<Exit>().is_some() {
                return Err(error);
            }
            ui.error(format!(
                "could not connect to {address}: {error:#}. The config is unchanged."
            ));
            return Err(Exit::Failed.into());
        }
    };

    let mut value = json!({ "address": address, "config": config_path, "backup": previous.backup });
    let failed = match &outcome {
        PairOutcome::Paired { battery, firmware } => {
            ui.line(ui.paint(format!("Paired {address}"), Style::Green));
            ui.line(format!("Battery: {battery}%   Firmware: {firmware}"));
            ui.line(format!("The session key is saved in {config_path}.{kept}"));
            value["outcome"] = json!("paired");
            value["battery"] = json!(battery);
            value["firmware"] = json!(firmware.as_str());
            false
        }
        PairOutcome::PairedUnchecked => {
            ui.success(format!(
                "Paired {address}; the session key is saved in {config_path}. The device did \
                 not take a second connection yet (it drops the first one after pairing); \
                 check with `pocket status`.{kept}"
            ));
            value["outcome"] = json!("paired_unchecked");
            false
        }
        PairOutcome::Refused => {
            previous.restore()?;
            ui.error(
                "this Pocket already has a session key and refused the new one; the config \
                 is unchanged. To pair it anyway, do a hardware reset first (see `pocket pair \
                 --help`).",
            );
            value["outcome"] = json!("refused");
            value["backup"] = json!(null);
            true
        }
        PairOutcome::RefusedOnReconnect => {
            ui.error(format!(
                "the Pocket refused the new key when reconnecting, so the pairing did not \
                 hold; the device was probably not freshly reset. The new key stays in the \
                 config in case it did: check with `pocket status`.{kept} To pair, do a \
                 hardware reset and run pair again (see `pocket pair --help`)."
            ));
            value["outcome"] = json!("refused_on_reconnect");
            true
        }
        PairOutcome::NoAnswer => {
            ui.warn(format!(
                "the Pocket did not answer the pairing request. It may have taken the key \
                 anyway, so the new key stays in the config: check with `pocket status`.{kept} \
                 If that fails, reset the device and run pair again."
            ));
            value["outcome"] = json!("no_answer");
            true
        }
        PairOutcome::Interrupted(error) => {
            ui.error(format!(
                "the connection failed during pairing: {error}. The device may have taken \
                 the key, so it stays in the config: check with `pocket status`.{kept}"
            ));
            value["outcome"] = json!("interrupted");
            true
        }
        _ => {
            ui.warn(format!("pairing ended without a known outcome.{kept}"));
            true
        }
    };
    ui.emit(&value);
    if failed {
        return Err(Exit::Failed.into());
    }
    Ok(())
}
