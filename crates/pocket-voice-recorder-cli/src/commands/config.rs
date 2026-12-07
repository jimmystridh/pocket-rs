//! config: show, path, get, set, unset.

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use crate::cli::{ConfigAction, ConfigArgs};
use crate::config::Setting;
use crate::{Ctx, Platform};

/// A secret shown only by its last four characters.
pub fn redact(value: &str) -> String {
    let tail: String = value
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if value.chars().count() > 8 {
        format!("...{tail}")
    } else {
        "****".to_owned()
    }
}

pub fn run<P: Platform>(ctx: &mut Ctx<'_, P>, args: ConfigArgs) -> Result<()> {
    let ui = ctx.ui.clone();
    match args.action.unwrap_or(ConfigAction::Show) {
        ConfigAction::Path => {
            ui.line(ctx.file.path().display());
            ui.emit(&json!({ "path": ctx.file.path() }));
        }
        ConfigAction::Show => {
            if !ctx.file.exists() {
                ui.note(format!(
                    "No config file at {}; run `pocket setup`.",
                    ctx.file.path().display()
                ));
            }
            let mut values = Map::new();
            for key in Setting::ALL {
                let Some(value) = ctx.file.get(key) else {
                    continue;
                };
                let shown = if key.is_secret() {
                    redact(value)
                } else {
                    value.to_owned()
                };
                ui.line(format!("{} = {shown}", key.name()));
                values.insert(
                    key.name(),
                    if key.is_secret() {
                        Value::Bool(true)
                    } else {
                        Value::String(value.to_owned())
                    },
                );
            }
            ui.emit(&json!({ "path": ctx.file.path(), "values": values }));
        }
        ConfigAction::Get { key } => {
            let key = Setting::parse(&key)?;
            let Some(value) = ctx.file.get(key) else {
                bail!("{} is not set", key.name());
            };
            ui.line(value);
            ui.emit(&json!({ key.name(): value }));
        }
        ConfigAction::Set { key, value } => {
            let key = Setting::parse(&key)?;
            key.validate(&value)?;
            ctx.file.set(key, &value);
            ctx.file.save()?;
            ui.success(format!("Set {}.", key.name()));
            ui.emit(&json!({ "set": key.name() }));
        }
        ConfigAction::Unset { key } => {
            let key = Setting::parse(&key)?;
            ctx.file.unset(key);
            ctx.file.save()?;
            ui.success(format!("Removed {}.", key.name()));
            ui.emit(&json!({ "unset": key.name() }));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn secrets_show_only_their_tail() {
        assert_eq!(redact("ABCDEFGH12345678"), "...5678");
        assert_eq!(redact("short"), "****");
    }
}
