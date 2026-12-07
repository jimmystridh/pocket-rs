//! `cargo xtask secrets`: make sure this machine's device secrets never reach the repository.
//!
//! The session key is also the first half of the device's WiFi password, and the
//! address identifies the device, so neither may be committed. This reads them from
//! the local configs (ours and upstream's) and searches the working tree and the
//! whole history for them, printing where they occur but never the values.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::git;

struct Secret {
    label: &'static str,
    value: String,
}

pub(crate) fn run(root: &Path) -> Result<()> {
    let secrets = local_secrets();
    if secrets.is_empty() {
        println!("No local device config found; nothing to search for.");
        return Ok(());
    }
    let mut found = Vec::new();
    for secret in &secrets {
        let tree = git::git(
            Some(root),
            &["grep", "-l", "-I", "--untracked", "-F", "-e", &secret.value],
        )
        .unwrap_or_default();
        for path in tree.lines() {
            found.push(format!("{} in {path}", secret.label));
        }
        let history = git::git(
            Some(root),
            &["log", "--all", "--format=%h %s", "-S", &secret.value],
        )
        .unwrap_or_default();
        for commit in history.lines() {
            found.push(format!("{} in commit {commit}", secret.label));
        }
    }
    if found.is_empty() {
        println!(
            "Searched the working tree and history for {} local secret(s): none found.",
            secrets.len()
        );
        return Ok(());
    }
    bail!(
        "Device secrets found in the repository:\n  {}",
        found.join("\n  ")
    )
}

fn local_secrets() -> Vec<Secret> {
    let mut secrets = Vec::new();
    for path in config_paths() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(table) = text.parse::<toml::Table>() else {
            continue;
        };
        let Some(device) = table.get("device").and_then(toml::Value::as_table) else {
            continue;
        };
        for (key, label) in [
            ("session_key", "session key"),
            ("address", "device address"),
        ] {
            if let Some(value) = device.get(key).and_then(toml::Value::as_str)
                && value.len() >= 8
            {
                secrets.push(Secret {
                    label,
                    value: value.to_owned(),
                });
                if key == "session_key" {
                    secrets.push(Secret {
                        label: "WiFi password (first 8 characters of the session key)",
                        value: value[..8].to_owned(),
                    });
                }
            }
        }
    }
    secrets.sort_by(|a, b| a.value.cmp(&b.value));
    secrets.dedup_by(|a, b| a.value == b.value);
    secrets
}

fn config_paths() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config_home =
        std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    let mut paths = vec![
        config_home
            .join("pocket-voice-recorder")
            .join("config.toml"),
        home.join(".pocket-libre").join("config.toml"),
    ];
    if let Some(custom) = std::env::var_os("POCKET_CONFIG") {
        paths.push(PathBuf::from(custom));
    }
    paths
}
