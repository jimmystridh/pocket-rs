//! `pocket-tray`: a macOS menu bar app that keeps the Pocket connected, as its phone app
//! does: it shows what the Pocket is doing, starts, pauses and stops recordings, and
//! downloads each recording when it stops.

#![allow(
    unreachable_pub,
    reason = "the modules are private to the binary; `pub` marks what other modules use"
)]
#![cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only the macOS app uses the modules; their tests run everywhere"
    )
)]

mod history;
mod icon;
mod menu;
mod prefs;

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod login;
#[cfg(target_os = "macos")]
mod notify;

use std::process::ExitCode;

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("POCKET_LOG").unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new(
                    "warn,btleplug=off,btleplug::common=warn,pocket_voice_recorder=info,pocket_tray=info",
                )
            }),
        )
        .with_ansi(false)
        .init();
    run()
}

#[cfg(target_os = "macos")]
fn run() -> ExitCode {
    app::run()
}

#[cfg(not(target_os = "macos"))]
fn run() -> ExitCode {
    tracing::error!("pocket-tray runs on macOS only; use `pocket agent run` elsewhere");
    ExitCode::FAILURE
}
