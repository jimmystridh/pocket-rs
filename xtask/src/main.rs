//! Repository maintenance tasks. Run with `cargo xtask <task>`.

#![forbid(unsafe_code)]
#![allow(clippy::print_stdout)]

mod docs;
mod git;
mod porting;
mod secrets;
mod tray;
mod upstream;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(about = "Maintenance tasks for pocket-voice-recorder")]
struct Args {
    #[command(subcommand)]
    task: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Show what changed upstream since the pinned commit.
    Upstream {
        /// Also print the diff of every in-scope file.
        #[arg(long)]
        diff: bool,
        /// Move the pin to upstream's head (or to the given commit) after review.
        #[arg(long, value_name = "COMMIT", num_args = 0..=1, default_missing_value = "")]
        bump: Option<String>,
        /// Use the cached clone as it is, without fetching.
        #[arg(long)]
        offline: bool,
    },
    /// Check that every in-scope upstream test has a row in PORTING.md.
    PortingCheck {
        /// Use the cached clone as it is, without fetching.
        #[arg(long)]
        offline: bool,
    },
    /// Regenerate docs/cli.md and the man pages from the CLI definition.
    Docs {
        /// Fail if the generated files are out of date instead of writing them.
        #[arg(long)]
        check: bool,
    },
    /// Search the working tree and history for this machine's session key and device address.
    Secrets,
    /// Build the macOS menu bar app as `target/release/Pocket Tray.app`.
    TrayApp {
        /// Also copy it into this folder, e.g. ~/Applications.
        #[arg(long, value_name = "DIR")]
        install: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    let root = workspace_root();
    match args.task {
        Task::Upstream {
            diff,
            bump,
            offline,
        } => upstream::run(&root, diff, bump, offline),
        Task::PortingCheck { offline } => porting::run(&root, offline),
        Task::Docs { check } => docs::run(&root, check),
        Task::Secrets => secrets::run(&root),
        Task::TrayApp { install } => tray::run(&root, install),
    }
}

fn workspace_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .map_or(manifest.clone(), std::path::Path::to_path_buf)
}
