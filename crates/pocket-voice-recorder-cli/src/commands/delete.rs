//! delete, and the --delete-after of download-all and wifi-transfer.

use anyhow::{Result, bail};
use pocket_voice_recorder::cleanup::{
    CleanupOptions, Deletion, delete_recordings, find_downloaded,
};
use pocket_voice_recorder::store::Store;
use pocket_voice_recorder::{Error, Recording, RecordingDate, Timing};
use serde_json::{Value, json};

use super::recording_json;
use crate::cli::DeleteArgs;
use crate::ui::Ui;
use crate::{Ctx, Exit, Platform};

/// What a deletion run did.
pub(super) struct Deleted {
    /// Every recording asked for was deleted and confirmed.
    pub complete: bool,
    pub json: Value,
}

fn name(recording: &Recording) -> String {
    format!("{}/{}", recording.date(), recording.name())
}

fn describe(ui: &Ui, recording: &Recording, outcome: Deletion) -> &'static str {
    let name = name(recording);
    match outcome {
        Deletion::Deleted => {
            ui.success(format!("  Deleted {name}"));
            "deleted"
        }
        Deletion::StillListed => {
            ui.error(format!("  {name} is still on the device."));
            "still_listed"
        }
        Deletion::Unconfirmed => {
            ui.warn(format!(
                "could not confirm that {name} was deleted; check with `pocket list`"
            ));
            "unconfirmed"
        }
        Deletion::NotListed => {
            ui.error(format!(
                "  Could not list {}; kept {name}.",
                recording.date()
            ));
            "not_listed"
        }
        Deletion::NotOnDevice => {
            ui.error(format!("  {name} is not on the device."));
            "not_on_device"
        }
        Deletion::Changed { listed_s } => {
            ui.warn(format!(
                "keeping {name}: the device now lists {listed_s}s, the copy is of {}s",
                recording.duration_s
            ));
            "changed"
        }
        _ => "unknown",
    }
}

async fn delete_each<P: Platform>(ctx: &Ctx<'_, P>, recordings: &[Recording]) -> Result<Deleted> {
    let (address, key) = ctx.device()?;
    let transport = ctx.platform.transport().await?;
    let ui = ctx.ui.clone();
    let mut outcomes = Vec::new();
    let report = ctx
        .interruptible(async {
            Ok(delete_recordings(
                transport,
                &address,
                &key,
                recordings,
                &Timing::default(),
                |recording, outcome| {
                    let mut value = recording_json(recording);
                    value["outcome"] = json!(describe(&ui, recording, outcome));
                    outcomes.push(value);
                },
            )
            .await?)
        })
        .await?;
    Ok(Deleted {
        complete: report.all_deleted(),
        json: json!({ "deleted": report.deleted(), "outcomes": outcomes }),
    })
}

/// Deletes from the device every recording with a complete, verified copy in `store`.
pub(super) async fn downloaded<P: Platform>(
    ctx: &mut Ctx<'_, P>,
    store: &Store,
    since: Option<&RecordingDate>,
    assume_yes: bool,
) -> Result<Deleted> {
    let (address, key) = ctx.device()?;
    let _lock = ctx.lock("delete")?;
    let transport = ctx.platform.transport().await?;
    let ui = ctx.ui.clone();
    ui.line(ui.paint(
        "\nRemoving downloaded recordings from the device...",
        crate::ui::Style::Bold,
    ));
    let options = CleanupOptions {
        since: since.cloned(),
        ..CleanupOptions::default()
    };
    let candidates = ctx
        .interruptible(async {
            Ok(find_downloaded(transport, &address, &key, store, &options).await)
        })
        .await?;
    let candidates = match candidates {
        Ok(candidates) => candidates,
        Err(error @ Error::KeyRejected) => return Err(error.into()),
        Err(error) => {
            ui.error(format!(
                "could not reach the device to delete recordings: {error:#}"
            ));
            ui.warn("nothing was deleted; run `pocket delete --downloaded` once it connects again");
            return Err(Exit::Failed.into());
        }
    };
    for recording in &candidates.kept {
        ui.warn(format!(
            "keeping {} (no copy in {} that its download verified for this size and duration)",
            name(recording),
            store.root().display()
        ));
    }
    if candidates.deletable.is_empty() {
        ui.note("Nothing to delete.");
        return Ok(Deleted {
            complete: true,
            json: json!({ "deleted": 0, "outcomes": [] }),
        });
    }
    if !assume_yes {
        for recording in &candidates.deletable {
            ui.line(format!("  {recording}"));
        }
        let question = format!(
            "Delete these {} recording(s) from the device? This cannot be undone",
            candidates.deletable.len()
        );
        if !ctx.prompter.confirm(&question, false)? {
            bail!("aborted; nothing deleted");
        }
    }
    let deleted = delete_each(ctx, &candidates.deletable).await?;
    ui.line(ui.paint(
        format!(
            "{} of {} recording(s) deleted from the device.",
            deleted.json["deleted"],
            candidates.deletable.len()
        ),
        crate::ui::Style::Bold,
    ));
    Ok(deleted)
}

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, args: &DeleteArgs) -> Result<()> {
    let deleted = if args.downloaded {
        let since = args
            .since
            .as_deref()
            .map(|d| super::date(d, "--since"))
            .transpose()?;
        let store = ctx.store(args.output_dir.as_deref());
        downloaded(ctx, &store, since.as_ref(), args.yes).await?
    } else {
        let (Some(date), Some(timestamp)) = (&args.date, &args.timestamp) else {
            bail!("pass --date and --timestamp, or --downloaded");
        };
        let recording = super::recording(date, timestamp)?;
        if !args.yes {
            let question = format!(
                "Delete {} from the device? This cannot be undone",
                name(&recording)
            );
            if !ctx.prompter.confirm(&question, false)? {
                bail!("aborted; nothing deleted");
            }
        }
        let _lock = ctx.lock("delete")?;
        delete_each(ctx, std::slice::from_ref(&recording)).await?
    };
    ctx.ui.emit(&deleted.json);
    if !deleted.complete {
        return Err(Exit::Failed.into());
    }
    Ok(())
}
