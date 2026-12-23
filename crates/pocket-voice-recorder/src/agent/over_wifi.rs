//! Downloading over the device's WiFi, for recordings that take long over Bluetooth.
//!
//! This machine leaves its own network for the device's meanwhile, so an agent never does
//! it by itself: a front end offers it, and the user decides. Whatever it does not get,
//! the agent downloads over Bluetooth once it is back.

use std::future::Future;
use std::time::Duration;

use super::hub::Credentials;
use super::{AgentEvent, AgentHandle, LinkStatus, Shared, Work};
use crate::error::{Error, Result};
use crate::link::{Link, Transport};
use crate::lock::DeviceLock;
use crate::session::Pocket;
use crate::sync::{Plan, Selection};
use crate::wifi::{
    Dialer, HostWifi, Job, WifiBatchEvent, WifiEvent, WifiOptions, WifiSession, download_each,
    preflight,
};

/// How long the agent may take to let go of the device.
const LET_GO: Duration = Duration::from_secs(15);

/// What a WiFi download starts from.
struct Prepared<L: Link> {
    pocket: Pocket<L>,
    options: WifiOptions,
    jobs: Vec<Job>,
}

/// Shows no work once dropped.
struct Working<'a, L: Link>(&'a Shared<L>);

impl<L: Link> Drop for Working<'_, L> {
    fn drop(&mut self) {
        self.0.update(|s| s.work = Work::Idle);
    }
}

impl<L: Link> AgentHandle<L> {
    /// Downloads everything not downloaded yet over the device's WiFi, with this machine
    /// moved onto it by `host`, and puts this machine's WiFi back.
    ///
    /// The agent lets go of the device meanwhile, giving up on a Bluetooth download under
    /// way, and connects again afterwards. Progress shows as [`AgentStatus::work`]; each
    /// recording saved or failed is an [`AgentEvent`], as when the agent downloads it. An
    /// error is one that kept the whole of it from happening.
    ///
    /// When `stop` resolves it ends early, but still puts this machine's WiFi back, which
    /// dropping the future cannot.
    ///
    /// [`AgentStatus::work`]: super::AgentStatus::work
    pub async fn download_over_wifi<T, H, D>(
        &self,
        transport: &T,
        host: H,
        dialer: D,
        stop: impl Future<Output = ()> + Send,
    ) -> Result<()>
    where
        T: Transport,
        H: HostWifi,
        D: Dialer,
    {
        let shared = &*self.shared;
        let Ok(_only) = shared.over_wifi.try_lock() else {
            return Err(Error::Locked {
                holder: "a WiFi download under way".into(),
            });
        };
        let _lease = self.lease();
        self.released().await?;
        shared.update(|s| s.work = Work::JoiningWifi);
        let _working = Working(shared);
        let _lock = match &shared.config.lock_path {
            Some(path) => {
                let holder = format!("pid {} (WiFi download)", std::process::id());
                Some(DeviceLock::acquire(path, &holder)?)
            }
            None => None,
        };

        let mut stop = std::pin::pin!(stop);
        let prepared = tokio::select! {
            prepared = self.prepare(transport) => prepared?,
            () = &mut stop => return Ok(()),
        };
        let Some(Prepared {
            pocket,
            options,
            jobs,
        }) = prepared
        else {
            return Ok(());
        };
        let mut session = WifiSession::new(&pocket, host, dialer, options, |event| {
            if let WifiEvent::Progress(progress) = event {
                shared.update(|s| {
                    if let Work::DownloadingOverWifi { received, size, .. } = &mut s.work {
                        *received = progress.received;
                        *size = progress.total;
                    }
                });
            }
        });
        let outcome = tokio::select! {
            outcome = async {
                session.begin().await?;
                download_each(&mut session, &jobs, |event| shared.on_wifi(&event)).await;
                Ok(())
            } => outcome,
            () = &mut stop => Ok(()),
        };
        if let Err(error) = session.close().await {
            shared.tell(AgentEvent::Problem(format!(
                "could not put this machine's WiFi back: {error}. Switch back to your usual \
                 network by hand."
            )));
        }
        pocket.close().await;
        outcome
    }

    /// Waits until the agent has let go of the device.
    async fn released(&self) -> Result<()> {
        let mut status = self.status();
        let released = status.wait_for(|s| s.link == LinkStatus::Released);
        if matches!(tokio::time::timeout(LET_GO, released).await, Ok(Ok(_))) {
            Ok(())
        } else {
            Err(Error::Locked {
                holder: "the agent".into(),
            })
        }
    }

    /// Connects and finds out what to download; `None` if that is nothing.
    async fn prepare<T: Transport>(&self, transport: &T) -> Result<Option<Prepared<T::Link>>> {
        let config = self.config();
        let Credentials { address, key } = self.credentials();
        let pocket = Pocket::connect_with(transport, &address, &key, config.timing.clone()).await?;
        let planned = async {
            let firmware = preflight(&pocket, false).await?;
            let recordings = pocket.recordings().await?;
            let jobs: Vec<Job> = Plan::new(&config.store, recordings, &Selection::default())
                .todo
                .into_iter()
                .map(|recording| Job {
                    path: config.store.path_for(&recording.id),
                    recording,
                })
                .collect();
            Ok((WifiOptions::for_firmware(&firmware), jobs))
        }
        .await;
        match planned {
            Ok((options, jobs)) if !jobs.is_empty() => Ok(Some(Prepared {
                pocket,
                options,
                jobs,
            })),
            other => {
                pocket.close().await;
                other.map(|_| None)
            }
        }
    }
}

impl<L: Link> Shared<L> {
    fn on_wifi(&self, event: &WifiBatchEvent<'_>) {
        match event {
            WifiBatchEvent::Started {
                index,
                total,
                recording,
            } => self.update(|s| {
                s.work = Work::DownloadingOverWifi {
                    index: *index,
                    total: *total,
                    name: recording.id.name.to_string(),
                    received: 0,
                    size: None,
                };
            }),
            WifiBatchEvent::Saved { saved, .. } => self.saved(saved),
            WifiBatchEvent::Failed { recording, error } => {
                self.tell(AgentEvent::Problem(format!(
                    "downloading {} over WiFi failed: {error}. Bluetooth downloads it instead, \
                     which takes longer.",
                    recording.id
                )));
            }
        }
    }
}
