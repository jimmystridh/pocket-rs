//! In-process tests of the command line against a simulated device: each runs `pocket`
//! with arguments, a temporary config and scripted answers, and checks what it printed,
//! its exit code, and what became of the device and the files.

#[cfg(unix)]
mod agent;
mod config;
mod delete;
mod device;
mod diagnostics;
mod doctor;
mod download;
mod pair;
mod record;
mod repair;
mod setup;
mod wifi;

use std::collections::HashMap;
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use pocket_voice_recorder::sim::{SimDialer, SimHostWifi, SimulatedPocket};
use pocket_voice_recorder::wifi::host::{BackendKind, CommandOutput, ManualStep, System};
use serde_json::Value;
use tempfile::TempDir;

use crate::config::Vars;
use crate::platform::Platform;
use crate::prompt::scripted::{Answer, Scripted};
use crate::ui::capture;

/// Nothing, to compare an empty list with.
pub(crate) const NONE: [String; 0] = [];

pub(crate) const DATE: &str = "2026-12-01";
pub(crate) const NAME: &str = "20261201093000";
pub(crate) const OTHER: &str = "20261201101500";
pub(crate) const LATER_DATE: &str = "2026-12-03";
pub(crate) const LATER: &str = "20261203080000";

/// Programs and routes, scripted.
#[derive(Debug, Clone, Default)]
pub(crate) struct FakeSystem {
    replies: Arc<Mutex<HashMap<String, CommandOutput>>>,
    address: Arc<Mutex<Option<Ipv4Addr>>>,
}

impl FakeSystem {
    pub fn reply(&self, program: &str, output: CommandOutput) {
        self.replies
            .lock()
            .unwrap()
            .insert(program.to_owned(), output);
    }

    pub fn set_address(&self, address: Option<Ipv4Addr>) {
        *self.address.lock().unwrap() = address;
    }
}

impl System for FakeSystem {
    async fn run(&self, program: &str, _args: &[&str], _timeout: Duration) -> CommandOutput {
        self.replies
            .lock()
            .unwrap()
            .get(program)
            .cloned()
            .unwrap_or_else(|| CommandOutput::failed(127, format!("{program}: not found")))
    }

    fn local_address_for(&self, _host: Ipv4Addr) -> Option<Ipv4Addr> {
        *self.address.lock().unwrap()
    }
}

/// The machine, with a simulated device on it.
pub(crate) struct Sim {
    pub pocket: SimulatedPocket,
    pub host: SimHostWifi,
    pub dialer: SimDialer,
    pub system: FakeSystem,
    /// Ctrl-C this long after the command starts.
    pub interrupt_after: Option<Duration>,
    pub backends: Arc<Mutex<Vec<BackendKind>>>,
    /// No Bluetooth adapter: the transport cannot be made.
    pub no_adapter: bool,
}

impl Sim {
    fn new(pocket: SimulatedPocket) -> Self {
        let system = FakeSystem::default();
        system.reply(
            "bluetoothctl",
            CommandOutput::ok("Controller 00:11:22:33:44:55 (public)\n\tPowered: yes\n"),
        );
        Self {
            host: pocket.host_wifi(),
            dialer: pocket.dialer(),
            pocket,
            system,
            interrupt_after: None,
            backends: Arc::default(),
            no_adapter: false,
        }
    }
}

impl Platform for Sim {
    type Transport = SimulatedPocket;
    type HostWifi = SimHostWifi;
    type Dialer = SimDialer;
    type System = FakeSystem;

    async fn transport(&self) -> Result<&SimulatedPocket> {
        anyhow::ensure!(!self.no_adapter, "no Bluetooth adapter found");
        Ok(&self.pocket)
    }

    fn host_wifi(
        &self,
        kind: BackendKind,
        _iface: Option<String>,
        _prompt: Box<dyn FnMut(ManualStep) + Send>,
    ) -> SimHostWifi {
        self.backends.lock().unwrap().push(kind);
        self.host.clone()
    }

    fn dialer(&self) -> SimDialer {
        self.dialer.clone()
    }

    fn system(&self) -> &FakeSystem {
        &self.system
    }

    async fn interrupted(&self) {
        match self.interrupt_after {
            Some(after) => tokio::time::sleep(after).await,
            None => std::future::pending().await,
        }
    }
}

/// What a run did.
#[derive(Debug)]
pub(crate) struct Run {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub asked: Vec<String>,
}

impl Run {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.out)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}):\n{}", self.out))
    }

    /// Asserts success and returns self.
    #[track_caller]
    pub fn ok(self) -> Self {
        assert_eq!(
            self.code, 0,
            "failed:\n--- stdout\n{}\n--- stderr\n{}",
            self.out, self.err
        );
        self
    }

    #[track_caller]
    pub fn failed(self, code: i32) -> Self {
        assert_eq!(
            self.code, code,
            "expected exit {code}:\n--- stdout\n{}\n--- stderr\n{}",
            self.out, self.err
        );
        self
    }

    /// stdout and stderr together.
    pub fn text(&self) -> String {
        format!("{}{}", self.out, self.err)
    }
}

/// A temporary home with a config for the simulated device.
pub(crate) struct Env {
    pub sim: Sim,
    pub dir: TempDir,
    pub vars: Vars,
}

impl Env {
    /// A paired simulated device, configured.
    pub fn new() -> Self {
        Self::with(SimulatedPocket::new())
    }

    /// `pocket`, configured for `pocket`. The folder is a literal string: Windows paths
    /// hold backslashes, which a basic TOML string would read as escapes.
    pub fn with(pocket: SimulatedPocket) -> Self {
        let env = Self::unconfigured(pocket);
        env.write_config(&format!(
            "[device]\naddress = \"{}\"\nsession_key = \"{}\"\n\n[output]\ndirectory = '{}'\n",
            SimulatedPocket::ADDRESS,
            SimulatedPocket::KEY,
            env.output().display()
        ));
        env
    }

    /// No config file.
    pub fn unconfigured(pocket: SimulatedPocket) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let vars = Vars::default()
            .with("HOME", dir.path().to_string_lossy())
            .with(
                "XDG_CONFIG_HOME",
                dir.path().join("config").to_string_lossy(),
            )
            .with("XDG_STATE_HOME", dir.path().join("state").to_string_lossy())
            .with(
                "POCKET_OUTPUT_DIR",
                dir.path().join("rec").to_string_lossy(),
            );
        Self {
            sim: Sim::new(pocket),
            dir,
            vars,
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir
            .path()
            .join("config")
            .join("pocket-voice-recorder")
            .join("config.toml")
    }

    pub fn write_config(&self, text: &str) {
        crate::config::write_private(&self.config_path(), text.as_bytes()).unwrap();
    }

    pub fn config(&self) -> String {
        std::fs::read_to_string(self.config_path()).unwrap_or_default()
    }

    pub fn output(&self) -> PathBuf {
        self.dir.path().join("rec")
    }

    pub fn recording_path(&self, date: &str, name: &str) -> PathBuf {
        self.output().join(date).join(format!("{name}.mp3"))
    }

    pub fn pocket(&self) -> &SimulatedPocket {
        &self.sim.pocket
    }

    pub async fn run(&self, args: &[&str]) -> Run {
        self.answering(args, []).await
    }

    pub async fn answering(&self, args: &[&str], answers: impl IntoIterator<Item = Answer>) -> Run {
        let (ui, out, err) = capture::ui(false);
        let mut prompter = Scripted::new(answers);
        let argv = std::iter::once("pocket")
            .chain(args.iter().copied())
            .map(OsString::from);
        let code = crate::run(argv, &self.sim, &ui, &mut prompter, self.vars.clone()).await;
        Run {
            code,
            out: out.text(),
            err: err.text(),
            asked: prompter.asked(),
        }
    }
}

/// `seconds` of the simulator's audio, as on the device.
pub(crate) fn audio_of(pocket: &SimulatedPocket, date: &str, name: &str) -> Vec<u8> {
    pocket.recording(date, name).expect("on the device")
}

/// Every file below `dir`, relative with `/` on every system, sorted.
pub(crate) fn files_below(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative: Vec<String> = path
                    .strip_prefix(root)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                found.push(relative.join("/"));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

/// What a download from firmware 1.8.9 saved before upstream #42: the last 192 bytes of
/// every full 4096-byte block twice.
pub(crate) fn with_duplicates(clean: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for block in clean.chunks(4096) {
        out.extend_from_slice(block);
        if block.len() == 4096 {
            out.extend_from_slice(&block[block.len() - 192..]);
        }
    }
    out
}

pub(crate) fn two_recordings() -> SimulatedPocket {
    SimulatedPocket::new()
        .with_recording(DATE, NAME, 3)
        .with_recording(LATER_DATE, LATER, 2)
}

pub(crate) use Answer::{No, Text, Yes};
