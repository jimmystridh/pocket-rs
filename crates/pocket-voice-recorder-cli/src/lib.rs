//! `pocket`, the command line for the Pocket AI voice recorder, built on the
//! [`pocket_voice_recorder`] library.
//!
//! The binary is a thin `main`; everything else lives here so it can be tested in-process
//! against a simulated device and so `cargo xtask docs` can render the reference from
//! [`command`].

#![forbid(unsafe_code)]
#![allow(
    unreachable_pub,
    reason = "the modules are private to the binary; `pub` marks what other modules use"
)]

mod cli;
mod commands;
mod config;
mod hook;
mod platform;
mod prompt;
mod route;
mod ui;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clap::{CommandFactory, FromArgMatches, Parser};
use pocket_voice_recorder::agent::CredentialSource;
use pocket_voice_recorder::agent::hub::Credentials;
#[cfg(unix)]
use pocket_voice_recorder::agent::socket::{SocketLease, SocketTransport};
use pocket_voice_recorder::lock::DeviceLock;
use pocket_voice_recorder::store::Store;
use pocket_voice_recorder::wifi::host::BackendKind;
use pocket_voice_recorder::{Pocket, SessionKey, Transport};

pub use config::Vars;
pub use platform::{Platform, RealPlatform};
pub use prompt::{Prompter, Terminal};
pub use ui::Ui;

use cli::{Cli, Global};
use config::{ConfigFile, Settings};
use route::{Route, RouteLink};

/// The `pocket` command, for documentation and completions.
pub fn command() -> clap::Command {
    Cli::command()
}

/// How verbose `args` ask the log to be (`-v` counted), for setting up logging before
/// [`run`]; 0 if they do not parse.
pub fn verbosity(args: &[OsString]) -> u8 {
    Cli::try_parse_from(args).map_or(0, |cli| cli.global.verbose)
}

/// The device and folder `pocket` is configured for, for front ends other than the
/// command line (the menu bar app).
#[derive(Debug, Clone)]
pub struct Configured {
    /// The config file read.
    pub config_path: PathBuf,
    /// The device's address.
    pub address: String,
    /// Its session key.
    pub key: SessionKey,
    /// Where recordings go.
    pub store: Store,
    /// The device lock `pocket` commands take.
    pub lock_path: PathBuf,
    /// Where an agent writes live copies.
    pub live_dir: PathBuf,
    /// Where an agent listens for `pocket` commands.
    pub agent_socket: PathBuf,
    /// How this machine joins the device's WiFi.
    pub wifi_backend: BackendKind,
    /// The WiFi interface; the first one if not set.
    pub wifi_iface: Option<String>,
}

/// Reads the configuration as `pocket` would without flags: `POCKET_CONFIG` or the
/// default file, then the environment over it.
pub fn configured(vars: &Vars) -> Result<Configured> {
    let config_path = match vars.get("POCKET_CONFIG") {
        Some(path) => vars.expand(Path::new(path)),
        None => vars.config_path()?,
    };
    let file = ConfigFile::load(&config_path)?;
    let settings = Settings::resolve(&file, vars, None, None)
        .with_context(|| format!("in {}", config_path.display()))?;
    Ok(Configured {
        address: settings.require_address()?.to_owned(),
        key: settings.require_key()?,
        store: Store::new(settings.output_dir(None, vars)).with_layout(settings.output_layout),
        lock_path: vars.lock_path()?,
        live_dir: vars.live_dir()?,
        agent_socket: vars.agent_socket()?,
        wifi_backend: settings.wifi_backend,
        wifi_iface: settings.wifi_iface,
        config_path,
    })
}

/// Reads the device's address and key again as they are configured by then, with the
/// flags given over them, for an agent to follow a new pairing.
pub fn credential_source(
    vars: Vars,
    config_path: PathBuf,
    address: Option<String>,
    key: Option<String>,
) -> CredentialSource {
    CredentialSource::new(move || {
        let file = ConfigFile::load(&config_path).ok()?;
        let settings = Settings::resolve(&file, &vars, address.as_deref(), key.as_deref()).ok()?;
        Some(Credentials {
            address: settings.require_address().ok()?.to_owned(),
            key: settings.require_key().ok()?,
        })
    })
}

/// How a run ended without a result to print.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Something failed and was already reported.
    Failed,
    /// The user pressed Ctrl-C.
    Interrupted,
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        })
    }
}

impl std::error::Error for Exit {}

/// The link type of a platform's transport.
pub(crate) type LinkOf<P> = <<P as Platform>::Transport as Transport>::Link;

/// A session as [`Ctx::connect`] opens it.
pub(crate) type PocketOf<P> = Pocket<RouteLink<LinkOf<P>>>;

/// How long a command waits for a running agent to let go of the device.
#[cfg(unix)]
const STEP_ASIDE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// Everything a command works with.
pub(crate) struct Ctx<'a, P: Platform> {
    pub platform: &'a P,
    pub ui: Ui,
    pub prompter: &'a mut dyn Prompter,
    pub vars: Vars,
    pub global: Global,
    pub file: ConfigFile,
    pub settings: Settings,
    /// A running agent, once looked for.
    #[cfg(unix)]
    agent: tokio::sync::OnceCell<Option<SocketTransport>>,
    /// Keeps a running agent away from the device while this command uses it directly.
    #[cfg(unix)]
    lease: Option<SocketLease>,
}

impl<P: Platform> Ctx<'_, P> {
    /// The device address and session key, or how to set them.
    pub fn device(&self) -> Result<(String, SessionKey)> {
        Ok((
            self.settings.require_address()?.to_owned(),
            self.settings.require_key()?,
        ))
    }

    /// The download store, at `flag` or the configured folder.
    pub fn store(&self, flag: Option<&Path>) -> Store {
        Store::new(self.settings.output_dir(flag, &self.vars))
            .with_layout(self.settings.output_layout)
    }

    pub fn lock_path(&self) -> Result<PathBuf> {
        self.vars.lock_path()
    }

    /// A running agent's socket, if one answers and this command has not stepped aside.
    #[cfg(unix)]
    pub async fn agent(&self) -> Option<SocketTransport> {
        if self.lease.is_some() {
            return None;
        }
        self.agent
            .get_or_init(|| async {
                let path = self.vars.agent_socket().ok()?;
                SocketTransport::probe(path).await
            })
            .await
            .clone()
    }

    /// Whether commands go through a running agent.
    pub async fn uses_agent(&self) -> bool {
        #[cfg(unix)]
        return self.agent().await.is_some();
        #[cfg(not(unix))]
        false
    }

    /// Takes the device lock for `command`, unless a running agent holds the device, in
    /// which case the agent takes turns between its clients.
    pub async fn lock(&self, command: &str) -> Result<Option<DeviceLock>> {
        #[cfg(unix)]
        if self.agent().await.is_some() {
            return Ok(None);
        }
        let holder = format!("pid {} ({command})", std::process::id());
        Ok(Some(DeviceLock::acquire(&self.lock_path()?, &holder)?))
    }

    /// The way to the device: through a running agent, or this machine's Bluetooth.
    pub async fn transport(&self) -> Result<Route<'_, P::Transport>> {
        #[cfg(unix)]
        if let Some(agent) = self.agent().await {
            return Ok(Route::Agent(agent));
        }
        Ok(Route::Direct(self.platform.transport().await?))
    }

    /// For a command that needs this machine's Bluetooth itself: a running agent lets go
    /// of the device for as long as the command runs.
    pub async fn step_aside(&mut self) -> Result<()> {
        #[cfg(unix)]
        if let Some(agent) = self.agent().await {
            use pocket_voice_recorder::agent::LinkStatus;
            use pocket_voice_recorder::agent::socket::{Answer, Request};
            self.ui.note("Asking the agent to let go of the Pocket...");
            let lease = agent.lease().await?;
            let deadline = tokio::time::Instant::now() + STEP_ASIDE_WAIT;
            loop {
                let released = matches!(
                    agent.request(Request::Status).await,
                    Ok(Answer::Status(status)) if matches!(status.link, LinkStatus::Released)
                );
                if released || tokio::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            self.lease = Some(lease);
        }
        Ok(())
    }

    /// Connects and authenticates.
    pub async fn connect(&self) -> Result<PocketOf<P>> {
        let (address, key) = self.device()?;
        let transport = self.transport().await?;
        if matches!(transport, Route::Direct(_)) {
            self.ui.note(format!("Connecting to {address}..."));
        }
        Ok(Pocket::connect(&transport, &address, &key).await?)
    }

    /// Runs `work`, or stops with [`Exit::Interrupted`] on Ctrl-C.
    pub async fn interruptible<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            result = work => result,
            () = self.platform.interrupted() => Err(Exit::Interrupted.into()),
        }
    }
}

/// Runs `pocket` with `args` (the program name first) and returns the exit code.
pub async fn run<P: Platform>(
    args: impl IntoIterator<Item = OsString>,
    platform: &P,
    ui: &Ui,
    prompter: &mut dyn Prompter,
    vars: Vars,
) -> i32 {
    let matches = match Cli::command().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(error) => {
            let code = error.exit_code();
            let text = error.render().to_string();
            if code == 0 {
                ui.line(text.trim_end());
            } else {
                ui.raw_err(text);
            }
            return code;
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => {
            ui.raw_err(error.render());
            return 2;
        }
    };
    ui.set_json(cli.global.json);
    match dispatch(cli, platform, ui, prompter, vars).await {
        Ok(()) => 0,
        Err(error) => match error.downcast_ref::<Exit>() {
            Some(Exit::Failed) => 1,
            Some(Exit::Interrupted) => {
                ui.warn("interrupted");
                130
            }
            None => {
                ui.error(format!("{error:#}"));
                1
            }
        },
    }
}

async fn dispatch<P: Platform>(
    cli: Cli,
    platform: &P,
    ui: &Ui,
    prompter: &mut dyn Prompter,
    vars: Vars,
) -> Result<()> {
    let config_path = match &cli.global.config {
        Some(path) => vars.expand(path),
        None => vars.config_path()?,
    };
    // `doctor` reports a broken config instead of failing on it.
    let file = match ConfigFile::load(&config_path) {
        Ok(file) => file,
        Err(error) if matches!(cli.command, cli::Command::Doctor(_)) => {
            return commands::doctor::broken_config(ui, &config_path, &error);
        }
        Err(error) => return Err(error),
    };
    let settings = Settings::resolve(
        &file,
        &vars,
        cli.global.address.as_deref(),
        cli.global.key.as_deref(),
    )
    .with_context(|| format!("in {}", config_path.display()))?;
    let mut ctx = Ctx {
        platform,
        ui: ui.clone(),
        prompter,
        vars,
        global: cli.global,
        file,
        settings,
        #[cfg(unix)]
        agent: tokio::sync::OnceCell::new(),
        #[cfg(unix)]
        lease: None,
    };
    commands::run(&mut ctx, cli.command).await
}
