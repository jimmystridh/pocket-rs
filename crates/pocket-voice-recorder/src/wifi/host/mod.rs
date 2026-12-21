//! Moving this machine's WiFi onto the device's access point and back.
//!
//! Each backend remembers the network it was on, joins the device with a temporary
//! profile, and on [`restore`](HostWifi::restore) rejoins the original network and
//! removes the profile. The device's SSID is hidden, so profiles are marked hidden: the
//! OS then probes for the SSID directly instead of waiting for it to appear in a scan.
//!
//! `join` never re-issues a connect while one is still in progress: that disconnects
//! and reconnects, and the device drops its transfer socket when its client leaves.
//!
//! Backends: [`NetworkManager`] (Linux, `nmcli`), [`Netsh`] (Windows), [`NetworkSetup`]
//! (macOS, `networksetup`), and [`Manual`] (any OS: the user joins by hand while this
//! waits for an address on the device's subnet). [`Auto`] picks one by OS.

mod manual;
mod netsh;
mod networkmanager;
mod networksetup;

use std::fmt;
use std::future::Future;
use std::net::Ipv4Addr;
use std::process::Stdio;
use std::str::FromStr;
use std::time::Duration;

use tokio::time::Instant;

pub use manual::{Manual, ManualStep};
pub use netsh::{Netsh, NetshInterface, parse_netsh_interfaces, windows_profile};
pub use networkmanager::{NetworkManager, split_terse};
pub use networksetup::{NetworkSetup, parse_hardware_ports};

use super::discover::same_subnet24;
use crate::protocol::TRANSFER_HOST;

/// The name of the temporary profile for the device's network.
pub const PROFILE: &str = "pocket-voice-recorder";

/// This machine's WiFi could not be switched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostWifiError(pub String);

impl HostWifiError {
    /// An error described by `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// A way of moving this machine onto the device's access point and back.
pub trait HostWifi: Send {
    /// A short name for messages, e.g. `networkmanager`.
    fn name(&self) -> &'static str;

    /// Finds the WiFi interface and remembers the network it is on.
    fn setup(&mut self) -> impl Future<Output = Result<(), HostWifiError>> + Send;

    /// Creates the temporary profile for the device's network.
    fn prepare(
        &mut self,
        ssid: &str,
        password: &str,
    ) -> impl Future<Output = Result<(), HostWifiError>> + Send;

    /// Joins the device's network, trying until `deadline`. True once this machine has
    /// an address on the device's subnet.
    fn join(
        &mut self,
        ssid: &str,
        deadline: Instant,
    ) -> impl Future<Output = Result<bool, HostWifiError>> + Send;

    /// Leaves the device's network but keeps the profile, to join again after the
    /// access point restarts.
    fn leave(&mut self) -> impl Future<Output = Result<(), HostWifiError>> + Send;

    /// Rejoins the original network and removes the temporary profile.
    fn restore(&mut self) -> impl Future<Output = Result<(), HostWifiError>> + Send;
}

/// What a program printed and how it exited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// The exit code: 127 if it could not be started, 124 if it timed out.
    pub code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

impl CommandOutput {
    /// A successful run that printed `stdout`.
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    /// A failed run that printed `stderr`.
    pub fn failed(code: i32, stderr: impl Into<String>) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    /// Whether it exited with 0.
    pub fn success(&self) -> bool {
        self.code == 0
    }

    /// Everything it printed, for messages.
    pub fn text(&self) -> String {
        let mut text = self.stdout.trim().to_owned();
        if !self.stderr.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(self.stderr.trim());
        }
        text
    }

    /// The last line it printed, or the exit code.
    pub fn summary(&self) -> String {
        self.text()
            .lines()
            .last()
            .map_or_else(|| format!("exit code {}", self.code), str::to_owned)
    }
}

/// What the backends need from the operating system: running programs and asking the
/// routing table. Tests substitute a scripted one.
pub trait System: Send + Sync {
    /// Runs `program` with `args`; never fails, see [`CommandOutput::code`].
    fn run(
        &self,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> impl Future<Output = CommandOutput> + Send;

    /// The address this machine would use to reach `host`.
    fn local_address_for(&self, host: Ipv4Addr) -> Option<Ipv4Addr>;
}

/// The real operating system.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealSystem;

impl System for RealSystem {
    async fn run(&self, program: &str, args: &[&str], timeout: Duration) -> CommandOutput {
        // The other arguments can include the WiFi password.
        tracing::debug!(program, action = args.first(), "run");
        let child = tokio::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(error) => return CommandOutput::failed(127, format!("{program}: {error}")),
        };
        match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => CommandOutput {
                code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Ok(Err(error)) => CommandOutput::failed(1, format!("{program}: {error}")),
            Err(_) => CommandOutput::failed(
                124,
                format!("{program}: timed out after {}s", timeout.as_secs()),
            ),
        }
    }

    fn local_address_for(&self, host: Ipv4Addr) -> Option<Ipv4Addr> {
        super::discover::local_address_for(host)
    }
}

/// The parts every backend shares: the system, the device's address, the interface.
#[derive(Debug, Clone)]
struct Common<S> {
    system: S,
    host: Ipv4Addr,
    iface: Option<String>,
}

impl<S: System> Common<S> {
    async fn run(&self, program: &str, args: &[&str]) -> CommandOutput {
        self.system
            .run(program, args, Duration::from_secs(30))
            .await
    }

    async fn run_for(&self, timeout: Duration, program: &str, args: &[&str]) -> CommandOutput {
        self.system.run(program, args, timeout).await
    }

    fn iface(&self) -> &str {
        self.iface.as_deref().unwrap_or_default()
    }

    /// This machine's address on the device's subnet, if it has one.
    fn on_ap(&self) -> Option<Ipv4Addr> {
        self.system
            .local_address_for(self.host)
            .filter(|&address| same_subnet24(address, self.host))
    }

    /// Waits up to `wait` for an address on the device's subnet.
    async fn wait_for_address(&self, wait: Duration) -> Option<Ipv4Addr> {
        let end = Instant::now() + wait;
        loop {
            let address = self.on_ap();
            if address.is_some() || Instant::now() >= end {
                return address;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

/// Which backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendKind {
    /// By OS: netsh on Windows, networksetup on macOS, NetworkManager elsewhere.
    #[default]
    Auto,
    /// NetworkManager (`nmcli`).
    NetworkManager,
    /// Windows' `netsh wlan`.
    Netsh,
    /// macOS' `networksetup`.
    NetworkSetup,
    /// The user joins by hand.
    Manual,
}

impl BackendKind {
    /// Every name [`FromStr`] accepts.
    pub const NAMES: [&'static str; 5] =
        ["auto", "networkmanager", "netsh", "networksetup", "manual"];

    /// The backend `Auto` stands for on this OS.
    #[must_use]
    pub fn resolve(self) -> Self {
        match self {
            Self::Auto if cfg!(windows) => Self::Netsh,
            Self::Auto if cfg!(target_os = "macos") => Self::NetworkSetup,
            Self::Auto => Self::NetworkManager,
            other => other,
        }
    }
}

impl FromStr for BackendKind {
    type Err = HostWifiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(Self::Auto),
            "networkmanager" => Ok(Self::NetworkManager),
            "netsh" => Ok(Self::Netsh),
            "networksetup" => Ok(Self::NetworkSetup),
            "manual" => Ok(Self::Manual),
            other => Err(HostWifiError::new(format!("unknown WiFi backend {other}"))),
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let index = match self {
            Self::Auto => 0,
            Self::NetworkManager => 1,
            Self::Netsh => 2,
            Self::NetworkSetup => 3,
            Self::Manual => 4,
        };
        f.write_str(Self::NAMES[index])
    }
}

/// A backend chosen at run time.
#[derive(Debug)]
pub enum Auto<S: System = RealSystem> {
    /// NetworkManager.
    NetworkManager(NetworkManager<S>),
    /// netsh.
    Netsh(Netsh<S>),
    /// networksetup.
    NetworkSetup(NetworkSetup<S>),
    /// By hand.
    Manual(Manual<S>),
}

impl<S: System + Clone + 'static> Auto<S> {
    /// The backend `kind` stands for, on `iface` (default: the first WiFi interface).
    /// `prompt` tells the user what to do with the manual backend.
    pub fn new(
        kind: BackendKind,
        system: S,
        iface: Option<String>,
        prompt: impl FnMut(ManualStep) + Send + 'static,
    ) -> Self {
        let host = TRANSFER_HOST;
        match kind.resolve() {
            BackendKind::Netsh => Self::Netsh(Netsh::new(system, host, iface)),
            BackendKind::NetworkSetup => Self::NetworkSetup(NetworkSetup::new(system, host, iface)),
            BackendKind::Manual => Self::Manual(Manual::new(system, host, prompt)),
            BackendKind::NetworkManager | BackendKind::Auto => {
                Self::NetworkManager(NetworkManager::new(system, host, iface))
            }
        }
    }
}

macro_rules! dispatch {
    ($self:ident, $backend:ident => $call:expr) => {
        match $self {
            Self::NetworkManager($backend) => $call,
            Self::Netsh($backend) => $call,
            Self::NetworkSetup($backend) => $call,
            Self::Manual($backend) => $call,
        }
    };
}

impl<S: System> HostWifi for Auto<S> {
    fn name(&self) -> &'static str {
        dispatch!(self, b => b.name())
    }

    async fn setup(&mut self) -> Result<(), HostWifiError> {
        dispatch!(self, b => b.setup().await)
    }

    async fn prepare(&mut self, ssid: &str, password: &str) -> Result<(), HostWifiError> {
        dispatch!(self, b => b.prepare(ssid, password).await)
    }

    async fn join(&mut self, ssid: &str, deadline: Instant) -> Result<bool, HostWifiError> {
        dispatch!(self, b => b.join(ssid, deadline).await)
    }

    async fn leave(&mut self) -> Result<(), HostWifiError> {
        dispatch!(self, b => b.leave().await)
    }

    async fn restore(&mut self) -> Result<(), HostWifiError> {
        dispatch!(self, b => b.restore().await)
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted [`System`].

    use std::collections::VecDeque;
    use std::net::Ipv4Addr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{CommandOutput, System};

    #[derive(Debug, Default)]
    struct Script {
        /// (command prefix, outputs to hand out in turn; the last one repeats).
        replies: Vec<(String, VecDeque<CommandOutput>)>,
        calls: Vec<String>,
        address: Option<Ipv4Addr>,
        /// Commands that put this machine on the device's subnet when run.
        joins: Vec<String>,
    }

    /// A [`System`] whose programs answer from a script.
    #[derive(Debug, Clone, Default)]
    pub(crate) struct FakeSystem(Arc<Mutex<Script>>);

    impl FakeSystem {
        fn script(&self) -> std::sync::MutexGuard<'_, Script> {
            self.0.lock().unwrap()
        }

        /// Commands starting with `prefix` answer `outputs` in turn, then the last again.
        pub(crate) fn reply(&self, prefix: &str, outputs: impl IntoIterator<Item = CommandOutput>) {
            self.script()
                .replies
                .push((prefix.to_owned(), outputs.into_iter().collect()));
        }

        /// Running a command starting with `prefix` puts this machine on the subnet.
        pub(crate) fn joins_on(&self, prefix: &str) {
            self.script().joins.push(prefix.to_owned());
        }

        pub(crate) fn set_address(&self, address: Option<Ipv4Addr>) {
            self.script().address = address;
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            self.script().calls.clone()
        }
    }

    impl System for FakeSystem {
        async fn run(&self, program: &str, args: &[&str], _timeout: Duration) -> CommandOutput {
            let line = std::iter::once(program)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ");
            let mut script = self.script();
            script.calls.push(line.clone());
            if script.joins.iter().any(|p| line.starts_with(p.as_str())) {
                script.address = Some(Ipv4Addr::new(192, 168, 200, 2));
            }
            let reply = script
                .replies
                .iter_mut()
                .rev()
                .find(|(prefix, _)| line.starts_with(prefix.as_str()));
            match reply {
                Some((_, outputs)) if outputs.len() > 1 => outputs.pop_front().unwrap_or_default(),
                Some((_, outputs)) => outputs.front().cloned().unwrap_or_default(),
                None => CommandOutput::default(),
            }
        }

        fn local_address_for(&self, _host: Ipv4Addr) -> Option<Ipv4Addr> {
            self.script().address
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_names_round_trip() {
        for name in BackendKind::NAMES {
            assert_eq!(name.parse::<BackendKind>().unwrap().to_string(), name);
        }
        assert!("airport".parse::<BackendKind>().is_err());
        assert_ne!(BackendKind::Auto.resolve(), BackendKind::Auto);
    }

    #[test]
    fn output_summaries() {
        let output = CommandOutput {
            code: 1,
            stdout: "first\nsecond\n".into(),
            stderr: "oops\n".into(),
        };
        assert_eq!(output.text(), "first\nsecond\noops");
        assert_eq!(output.summary(), "oops");
        assert_eq!(CommandOutput::failed(4, "").summary(), "exit code 4");
    }

    #[tokio::test]
    async fn a_missing_program_exits_127() {
        let output = RealSystem
            .run("pocket-no-such-program", &[], Duration::from_secs(5))
            .await;
        assert_eq!(output.code, 127);
    }
}
