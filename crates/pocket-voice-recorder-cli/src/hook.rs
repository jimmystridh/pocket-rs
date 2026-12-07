//! `--exec`: a command run after each saved recording.

use std::process::Stdio;

use pocket_voice_recorder::Recording;
use pocket_voice_recorder::store::{Saved, Via};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::ui::Ui;

/// The environment the command gets.
pub fn environment(recording: &Recording, saved: &Saved) -> Vec<(&'static str, String)> {
    vec![
        ("POCKET_FILE", saved.path.display().to_string()),
        ("POCKET_DATE", recording.date().to_string()),
        ("POCKET_TIMESTAMP", recording.name().to_string()),
        ("POCKET_DURATION_S", recording.duration_s.to_string()),
        ("POCKET_SHA256", saved.sidecar.sha256.clone()),
        (
            "POCKET_VERIFIED",
            u8::from(saved.sidecar.verified).to_string(),
        ),
        (
            "POCKET_TRANSPORT",
            match saved.sidecar.transport {
                Via::Ble => "ble",
                Via::Wifi => "wifi",
            }
            .to_owned(),
        ),
    ]
}

/// `sh -c command`.
#[cfg(not(windows))]
fn shell(command: &str) -> tokio::process::Command {
    let mut shell = tokio::process::Command::new("sh");
    shell.args(["-c", command]);
    shell
}

/// `cmd /C command`, the command passed as written: quoting it as an argument would
/// turn its quotes into `\"`, which `cmd` does not understand.
#[cfg(windows)]
fn shell(command: &str) -> tokio::process::Command {
    let mut shell = tokio::process::Command::new("cmd");
    shell.arg("/C").raw_arg(command);
    shell
}

/// Runs `command` through the shell for `saved`. A failure is reported, never fatal.
///
/// The command's output goes to stderr, so `--json` output on stdout stays parseable.
pub async fn run(command: &str, recording: &Recording, saved: &Saved, ui: &Ui) -> bool {
    let mut shell = shell(command);
    shell
        .envs(environment(recording, saved))
        .stdin(Stdio::null())
        .stdout(std::io::stderr())
        .kill_on_drop(true);
    match shell.status().await {
        Ok(status) if status.success() => true,
        Ok(status) => {
            ui.warn(format!(
                "--exec failed for {} ({status})",
                saved.path.display()
            ));
            false
        }
        Err(error) => {
            ui.warn(format!("--exec could not start: {error}"));
            false
        }
    }
}

/// Runs the hook for each saved recording in turn, in the background, so downloads go
/// on meanwhile. Without a command it does nothing.
pub struct Hooks {
    sender: Option<mpsc::UnboundedSender<(Recording, Saved)>>,
    worker: Option<JoinHandle<usize>>,
}

impl Hooks {
    pub fn start(command: Option<&str>, ui: &Ui) -> Self {
        let Some(command) = command.map(str::to_owned) else {
            return Self {
                sender: None,
                worker: None,
            };
        };
        let (sender, mut receiver) = mpsc::unbounded_channel::<(Recording, Saved)>();
        let ui = ui.clone();
        let worker = tokio::spawn(async move {
            let mut failures = 0;
            while let Some((recording, saved)) = receiver.recv().await {
                if !run(&command, &recording, &saved, &ui).await {
                    failures += 1;
                }
            }
            failures
        });
        Self {
            sender: Some(sender),
            worker: Some(worker),
        }
    }

    /// Queues the hook for `saved`.
    pub fn submit(&self, recording: &Recording, saved: &Saved) {
        if let Some(sender) = &self.sender {
            // The worker only stops once the sender is gone.
            let _ = sender.send((recording.clone(), saved.clone()));
        }
    }

    /// Waits for the queued hooks; returns how many failed.
    pub async fn finish(mut self) -> usize {
        self.sender = None;
        match self.worker.take() {
            Some(worker) => worker.await.unwrap_or(1),
            None => 0,
        }
    }
}
