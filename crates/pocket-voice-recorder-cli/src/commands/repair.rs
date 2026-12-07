//! repair.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use pocket_voice_recorder::group_thousands;
use pocket_voice_recorder::repair::{DUPLICATE_SIZE, RepairOptions, repair_file};
use serde_json::json;

use crate::cli::RepairArgs;
use crate::ui::Style;
use crate::{Ctx, Exit, Platform};

/// Every `.mp3` below `dir`, sorted.
fn mp3s_below(dir: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            mp3s_below(&path, found)?;
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp3"))
        {
            found.push(path);
        }
    }
    Ok(())
}

pub fn run<P: Platform>(ctx: &mut Ctx<'_, P>, args: &RepairArgs) -> Result<()> {
    let mut files = Vec::new();
    for path in &args.paths {
        let path = ctx.vars.expand(path);
        if path.is_dir() {
            mp3s_below(&path, &mut files)?;
        } else if path.exists() {
            files.push(path);
        } else {
            bail!("{} does not exist", path.display());
        }
    }
    let options = RepairOptions {
        write: !args.dry_run,
        backup: !args.no_backup,
    };
    let ui = &ctx.ui;
    let (mut fixed, mut clean, mut errors) = (0, 0, 0);
    let mut results = Vec::new();
    for file in &files {
        let repair = match repair_file(file, options) {
            Ok(repair) => repair,
            Err(error) => {
                errors += 1;
                ui.error(format!("{}: {error}", file.display()));
                results.push(json!({ "path": file, "error": error.to_string() }));
                continue;
            }
        };
        results.push(json!({
            "path": file,
            "removed": repair.removed,
            "unrepaired": repair.unrepaired,
        }));
        if !repair.changed() {
            clean += 1;
            continue;
        }
        fixed += 1;
        let verb = if args.dry_run {
            "would remove"
        } else {
            "removed"
        };
        let note = if repair.unrepaired > 0 {
            format!(", {} other break(s) left as they were", repair.unrepaired)
        } else {
            String::new()
        };
        ui.line(format!(
            "{}: {verb} {} duplicates ({} bytes){note}",
            file.display(),
            group_thousands(repair.removed as u64),
            group_thousands((repair.removed * DUPLICATE_SIZE) as u64)
        ));
    }
    let verb = if args.dry_run { "Would fix" } else { "Fixed" };
    ui.line(ui.paint(
        format!("{verb} {fixed} file(s); {clean} had nothing to fix."),
        Style::Bold,
    ));
    ui.emit(&json!({ "dry_run": args.dry_run, "files": results }));
    if errors > 0 {
        return Err(Exit::Failed.into());
    }
    Ok(())
}
