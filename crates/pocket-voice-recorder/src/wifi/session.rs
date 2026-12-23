//! The device's access point: raised, joined, and used for transfers.

use std::path::PathBuf;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::receive::{ReceiveOptions, receive};
use super::{Dialer, HostWifi, HostWifiError, WifiError};
use crate::TransferProgress;
use crate::download::is_short;
use crate::error::{Error, Result};
use crate::link::Link;
use crate::protocol::{Command, Message, WifiStatus};
use crate::session::Pocket;
use crate::store::{Saved, Via, save_recording};
use crate::sync::SyncReport;
use crate::types::{Firmware, Recording};

/// The battery level below which the device does not run its access point reliably.
pub const MIN_BATTERY_PERCENT: u8 = 10;

/// Timings and limits of a [`WifiSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiOptions {
    /// Transfer connections the device serves per access point session; see
    /// [`Firmware::files_per_ap_session`].
    pub files_per_session: usize,
    /// How long joining may take, from raising the access point.
    pub join_timeout: Duration,
    /// How long until the device reports the client (`WIFIS=1`), from raising it.
    pub ready_timeout: Duration,
    /// How often to send `APP&WPING` while the access point is up; zero for never.
    pub heartbeat: Duration,
    /// How often to ask for `WIFIS` while joining.
    pub status_interval: Duration,
    /// The pause between the file request and the switch to WiFi.
    pub switch_delay: Duration,
    /// How long to keep trying to connect to the transfer socket.
    pub connect_wait: Duration,
    /// The pause between connection attempts.
    pub connect_retry: Duration,
    /// How long to wait for acknowledgements of `WIFIO` and `WIFIC`.
    pub ack_timeout: Duration,
    /// How long to wait for the credentials.
    pub credentials_timeout: Duration,
    /// How long to wait for the size of a requested file.
    pub size_timeout: Duration,
    /// How long to wait for `MCU&OFF` after a file.
    pub off_timeout: Duration,
    /// Pauses between lowering and raising the access point, one per try (the first
    /// raise of a session skips the first). Right after a reset transfer, firmware 1.8
    /// was seen to ignore the first `WIFIO`; the next restart worked.
    pub restart_waits: Vec<Duration>,
    /// Socket timeouts.
    pub receive: ReceiveOptions,
}

impl Default for WifiOptions {
    fn default() -> Self {
        Self {
            files_per_session: Firmware::DEFAULT_FILES_PER_AP_SESSION,
            join_timeout: Duration::from_secs(90),
            ready_timeout: Duration::from_secs(90),
            heartbeat: Duration::from_secs(5),
            status_interval: Duration::from_secs(1),
            switch_delay: Duration::from_millis(300),
            connect_wait: Duration::from_secs(15),
            connect_retry: Duration::from_millis(500),
            ack_timeout: Duration::from_secs(5),
            credentials_timeout: Duration::from_secs(5),
            size_timeout: Duration::from_secs(10),
            off_timeout: Duration::from_secs(10),
            restart_waits: [2, 5, 10].map(Duration::from_secs).to_vec(),
            receive: ReceiveOptions::default(),
        }
    }
}

impl WifiOptions {
    /// The defaults, with the connection limit of `firmware`.
    pub fn for_firmware(firmware: &Firmware) -> Self {
        Self {
            files_per_session: firmware.files_per_ap_session(),
            ..Self::default()
        }
    }
}

/// What a [`WifiSession`] reports while it works.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WifiEvent {
    /// The access point is coming up; this machine is joining it.
    Joining {
        /// Its SSID.
        ssid: String,
    },
    /// This machine is on the access point and the device reports it.
    Joined {
        /// Its SSID.
        ssid: String,
    },
    /// The access point did not come up; it is being restarted.
    AccessPointRetry,
    /// The access point is restarting for the next files.
    Restarting,
    /// The device dropped the transfer connection, or the file came up short; it is tried
    /// again on a fresh access point.
    Retrying {
        /// What happened.
        reason: String,
    },
    /// Data arrived.
    Progress(TransferProgress),
    /// The device did not report the end of a transfer (`MCU&OFF`).
    MissingEnd,
}

/// A file transferred over WiFi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiTransfer {
    /// Exactly the size the device announced.
    pub data: Vec<u8>,
    /// Whether the end marker followed.
    pub marker_ok: bool,
    /// How long it took, from the request to the last byte.
    pub elapsed: Duration,
}

impl WifiTransfer {
    /// Bytes per second.
    pub fn rate(&self) -> f64 {
        let seconds = self.elapsed.as_secs_f64();
        if seconds > 0.0 {
            self.data.len() as f64 / seconds
        } else {
            0.0
        }
    }
}

/// Checks that the device can serve WiFi transfers: firmware 1.7 or 1.8 (unless `force`),
/// and a battery above [`MIN_BATTERY_PERCENT`]. Returns the firmware.
pub async fn preflight<L: Link>(pocket: &Pocket<L>, force: bool) -> Result<Firmware> {
    let firmware = pocket.firmware().await?;
    if !firmware.wifi_transfer_known() && !force {
        return Err(WifiError::UnsupportedFirmware(firmware.to_string()).into());
    }
    let battery = pocket.battery().await?;
    if battery < MIN_BATTERY_PERCENT {
        return Err(WifiError::LowBattery(battery).into());
    }
    Ok(firmware)
}

/// The device's access point, raised and joined, for transfers.
///
/// [`start`](Self::start) raises it and moves this machine onto it;
/// [`download`](Self::download) transfers one file; [`close`](Self::close) lowers it and
/// puts this machine's WiFi back. Always call `close`, also after errors: dropping the
/// session stops its background tasks but cannot restore this machine's WiFi.
pub struct WifiSession<'p, L: Link, H: HostWifi, D: Dialer> {
    pocket: &'p Pocket<L>,
    host: H,
    dialer: D,
    options: WifiOptions,
    on_event: Box<dyn FnMut(WifiEvent) + Send + 'p>,
    ssid: Option<String>,
    connections: usize,
    ap_starts: u32,
    raised: bool,
    prepared: bool,
    audio: bool,
    heartbeat: Option<JoinHandle<()>>,
}

impl<L: Link, H: HostWifi, D: Dialer> std::fmt::Debug for WifiSession<'_, L, H, D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WifiSession")
            .field("host", &self.host.name())
            .field("ssid", &self.ssid)
            .field("connections", &self.connections)
            .field("ap_starts", &self.ap_starts)
            .finish_non_exhaustive()
    }
}

impl<'p, L: Link, H: HostWifi, D: Dialer> WifiSession<'p, L, H, D> {
    /// Raises the access point and moves this machine onto it with `host`.
    ///
    /// On failure everything is put back before the error returns. Dropping the future
    /// part way cannot put anything back; to stop a start on Ctrl-C, use
    /// [`new`](Self::new) and [`begin`](Self::begin) instead.
    pub async fn start(
        pocket: &'p Pocket<L>,
        host: H,
        dialer: D,
        options: WifiOptions,
        on_event: impl FnMut(WifiEvent) + Send + 'p,
    ) -> Result<Self> {
        let mut session = Self::new(pocket, host, dialer, options, on_event);
        match session.begin().await {
            Ok(()) => Ok(session),
            Err(error) => {
                if let Err(restore) = session.close().await {
                    tracing::warn!(%restore, "could not restore this machine's WiFi");
                }
                Err(error)
            }
        }
    }

    /// A session that has not started: nothing has happened yet.
    pub fn new(
        pocket: &'p Pocket<L>,
        host: H,
        dialer: D,
        options: WifiOptions,
        on_event: impl FnMut(WifiEvent) + Send + 'p,
    ) -> Self {
        Self {
            pocket,
            host,
            dialer,
            options,
            on_event: Box::new(on_event),
            ssid: None,
            connections: 0,
            ap_starts: 0,
            raised: false,
            prepared: false,
            audio: false,
            heartbeat: None,
        }
    }

    /// Raises the access point and moves this machine onto it.
    ///
    /// Whether it fails, succeeds or its future is dropped part way,
    /// [`close`](Self::close) afterwards undoes whatever part of it ran.
    pub async fn begin(&mut self) -> Result<()> {
        self.pocket
            .ensure_not_recording("transfer over WiFi")
            .await?;
        self.host.setup().await?;
        self.pocket.start_audio_sink().await?;
        self.audio = true;
        if !self.options.heartbeat.is_zero() {
            self.heartbeat = Some(spawn_repeating(
                self.pocket.clone(),
                Command::WifiPing,
                self.options.heartbeat,
                true,
            ));
        }
        self.bring_up(false).await
    }

    /// The access point's SSID, once known.
    pub fn ssid(&self) -> Option<&str> {
        self.ssid.as_deref()
    }

    /// How many times the access point came up.
    pub fn ap_starts(&self) -> u32 {
        self.ap_starts
    }

    /// Raises the access point, lowering it first when `restart`. If the device ignores
    /// `WIFIO`, it is lowered and raised again with longer pauses, once per
    /// [`WifiOptions::restart_waits`]. This machine leaves the network only once.
    async fn bring_up(&mut self, restart: bool) -> Result<()> {
        let tries = self.options.restart_waits.len().max(1);
        let mut attempt = 0;
        loop {
            if restart || attempt > 0 {
                self.lower().await?;
                if restart && attempt == 0 {
                    self.host.leave().await?;
                }
                let wait = self
                    .options
                    .restart_waits
                    .get(attempt)
                    .copied()
                    .unwrap_or_default();
                tokio::time::sleep(wait).await;
            }
            match self.raise().await {
                Err(Error::Wifi(WifiError::AccessPoint(_)))
                    if attempt + 1 < tries && self.pocket.is_connected() =>
                {
                    (self.on_event)(WifiEvent::AccessPointRetry);
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    async fn lower(&mut self) -> Result<()> {
        let core = &self.pocket.core;
        core.request(&Command::WifiDown, self.options.ack_timeout, |m| {
            matches!(m, Message::WifiDown).then_some(())
        })
        .await?;
        self.raised = false;
        Ok(())
    }

    /// `WIFIO`, then `WIFI` for the credentials, then join while `WIFIS` is polled until
    /// it reports a client: the vendor app's order on firmware 1.8.
    async fn raise(&mut self) -> Result<()> {
        let pocket = self.pocket;
        let core = &pocket.core;
        let since = core.mark();
        let raised_at = Instant::now();
        self.raised = true;
        let acknowledged = core
            .request(&Command::WifiUp, self.options.ack_timeout, |m| {
                matches!(m, Message::WifiUp).then_some(())
            })
            .await?;
        if acknowledged.is_none() {
            return Err(
                WifiError::AccessPoint("the device did not acknowledge APP&WIFIO".into()).into(),
            );
        }
        let ssid = match self.ssid.clone() {
            Some(ssid) => ssid,
            None => self.fetch_credentials().await?,
        };
        (self.on_event)(WifiEvent::Joining { ssid: ssid.clone() });
        let poll = spawn_repeating(
            self.pocket.clone(),
            Command::WifiStatus,
            self.options.status_interval,
            false,
        );
        let joined = self.join_and_wait(&ssid, since, raised_at).await;
        poll.abort();
        joined?;
        self.connections = 0;
        self.ap_starts += 1;
        (self.on_event)(WifiEvent::Joined { ssid });
        Ok(())
    }

    /// Asks for the access point's credentials and prepares this machine to join it.
    async fn fetch_credentials(&mut self) -> Result<String> {
        let credentials = self
            .pocket
            .core
            .request(
                &Command::WifiCredentials,
                self.options.credentials_timeout,
                |m| match m {
                    Message::WifiCredentials { ssid, password } => {
                        Some((ssid.clone(), password.clone()))
                    }
                    _ => None,
                },
            )
            .await?;
        let Some((ssid, password)) = credentials else {
            return Err(WifiError::Transfer(
                "the device did not report its WiFi credentials".into(),
            )
            .into());
        };
        // Set first: a profile half made by a failed or cancelled prepare still needs
        // removing.
        self.prepared = true;
        self.host.prepare(&ssid, &password).await?;
        self.ssid = Some(ssid.clone());
        Ok(ssid)
    }

    async fn join_and_wait(
        &mut self,
        ssid: &str,
        since: crate::session::Mark,
        raised_at: Instant,
    ) -> Result<()> {
        if !self
            .host
            .join(ssid, raised_at + self.options.join_timeout)
            .await?
        {
            return Err(WifiError::Join(format!(
                "could not join {ssid} within {}s",
                self.options.join_timeout.as_secs()
            ))
            .into());
        }
        let remaining = (raised_at + self.options.ready_timeout)
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(100));
        let ready = self
            .pocket
            .core
            .wait_for(since, remaining, |m| {
                matches!(m, Message::WifiStatus(WifiStatus::ClientJoined)).then_some(())
            })
            .await;
        if ready.is_none() {
            if !self.pocket.is_connected() {
                return Err(Error::Disconnected);
            }
            return Err(
                WifiError::Join("the device never reported a client (WIFIS=1)".into()).into(),
            );
        }
        Ok(())
    }

    /// Transfers one recording.
    ///
    /// If the device drops the transfer connection or the file stops part way (both seen
    /// on firmware 1.8), it is tried once more on a fresh access point: that takes a
    /// fraction of the time Bluetooth would. Every other failure fails the file.
    pub async fn download(&mut self, recording: &Recording) -> Result<WifiTransfer> {
        match self.download_once(recording).await {
            Err(Error::Wifi(WifiError::Dropped(reason) | WifiError::Incomplete(reason)))
                if self.pocket.is_connected() =>
            {
                tracing::info!(recording = %recording.id, %reason, "WiFi transfer tried again");
                (self.on_event)(WifiEvent::Retrying { reason });
                self.download_once(recording).await
            }
            other => other,
        }
    }

    async fn download_once(&mut self, recording: &Recording) -> Result<WifiTransfer> {
        if self.connections >= self.options.files_per_session {
            (self.on_event)(WifiEvent::Restarting);
            self.bring_up(true).await?;
        }
        // The connection must be open BEFORE the switch: APP&U&WIFI with no client
        // connected hangs the device until it reports MCU&SHUT.
        let mut stream = match self.connect().await {
            Ok(stream) => stream,
            Err(error) => {
                // Not listening on this access point any more; the next file gets a
                // fresh one.
                self.connections = self.options.files_per_session;
                return Err(error);
            }
        };
        self.connections += 1;
        let result = self.transfer(recording, &mut stream).await;
        if result.is_err() {
            // The device's state is unknown now; start the next file on a fresh access
            // point rather than gamble on this one.
            self.connections = self.options.files_per_session;
        }
        let _ = stream.shutdown().await;
        result
    }

    async fn connect(&mut self) -> Result<D::Stream> {
        let deadline = Instant::now() + self.options.connect_wait;
        loop {
            let error = match self.dialer.dial().await {
                Ok(stream) => return Ok(stream),
                Err(error) => error,
            };
            if Instant::now() >= deadline {
                return Err(WifiError::Connect(format!(
                    "the transfer socket did not accept a connection within {}s ({error})",
                    self.options.connect_wait.as_secs()
                ))
                .into());
            }
            tokio::time::sleep(self.options.connect_retry).await;
        }
    }

    async fn transfer(
        &mut self,
        recording: &Recording,
        stream: &mut D::Stream,
    ) -> Result<WifiTransfer> {
        let started = Instant::now();
        let pocket = self.pocket;
        let core = &pocket.core;
        let size = core
            .request(
                &Command::Transfer(recording.id.clone()),
                self.options.size_timeout,
                |m| match m {
                    Message::TransferSize(size) => Some(*size),
                    _ => None,
                },
            )
            .await?;
        let Some(size) = size else {
            return Err(WifiError::Transfer(
                "the device did not answer the file request (MCU&U)".into(),
            )
            .into());
        };
        if size == 0 || is_short(size, recording) {
            return Err(WifiError::Transfer(format!(
                "the device announced only {size} bytes, about {} were expected",
                recording.estimated_bytes()
            ))
            .into());
        }
        tokio::time::sleep(self.options.switch_delay).await;
        let switched = core.send(&Command::SwitchToWifi).await?;
        let on_event = &mut self.on_event;
        let received = receive(stream, size, &self.options.receive, |progress| {
            on_event(WifiEvent::Progress(progress));
        })
        .await?;
        let elapsed = started.elapsed();
        let ended = core
            .wait_for(switched, self.options.off_timeout, |m| {
                matches!(m, Message::TransferEnd).then_some(())
            })
            .await;
        if ended.is_none() {
            (self.on_event)(WifiEvent::MissingEnd);
        }
        Ok(WifiTransfer {
            data: received.data,
            marker_ok: received.marker_ok,
            elapsed,
        })
    }

    /// Lowers the access point and puts this machine's WiFi back.
    ///
    /// Fails only if this machine's WiFi could not be restored; the caller should tell
    /// the user to switch back by hand.
    pub async fn close(mut self) -> std::result::Result<(), HostWifiError> {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
        if self.raised && self.pocket.is_connected() {
            let _ = self.lower().await;
        }
        self.raised = false;
        if self.audio {
            self.pocket.stop_audio().await;
            self.audio = false;
        }
        if self.prepared {
            self.prepared = false;
            self.host.restore().await?;
        }
        Ok(())
    }
}

impl<L: Link, H: HostWifi, D: Dialer> Drop for WifiSession<'_, L, H, D> {
    fn drop(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
    }
}

/// Sends `command` every `interval` while the device is connected; `delay_first` waits
/// one interval before the first.
fn spawn_repeating<L: Link>(
    pocket: Pocket<L>,
    command: Command,
    interval: Duration,
    delay_first: bool,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if delay_first {
            tokio::time::sleep(interval).await;
        }
        loop {
            if pocket.is_connected() {
                let _ = pocket.core.send(&command).await;
            }
            tokio::time::sleep(interval).await;
        }
    })
}

/// What [`download_each`] should do with one recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// Which recording.
    pub recording: Recording,
    /// Where to save it.
    pub path: PathBuf,
}

/// What [`download_each`] reports while it works.
#[derive(Debug)]
#[non_exhaustive]
pub enum WifiBatchEvent<'a> {
    /// A recording is next.
    Started {
        /// Its position, from 1.
        index: usize,
        /// Recordings in all.
        total: usize,
        /// Which.
        recording: &'a Recording,
    },
    /// A recording was saved.
    Saved {
        /// Where, and its sidecar.
        saved: &'a Saved,
        /// The transfer.
        transfer: &'a WifiTransfer,
    },
    /// A recording failed; nothing of it was saved.
    Failed {
        /// Which.
        recording: &'a Recording,
        /// Why.
        error: &'a Error,
    },
}

/// Downloads each job over `session`, saving each with a verified sidecar (a WiFi
/// transfer always delivers exactly the announced size).
///
/// A failed file is reported and the run goes on, except when the Bluetooth link is
/// lost or the access point would not come back: then the rest are left
/// ([`SyncReport::not_attempted`]).
pub async fn download_each<L: Link, H: HostWifi, D: Dialer>(
    session: &mut WifiSession<'_, L, H, D>,
    jobs: &[Job],
    mut on_event: impl FnMut(WifiBatchEvent<'_>),
) -> SyncReport {
    let mut report = SyncReport::default();
    for (i, job) in jobs.iter().enumerate() {
        on_event(WifiBatchEvent::Started {
            index: i + 1,
            total: jobs.len(),
            recording: &job.recording,
        });
        let outcome = match session.download(&job.recording).await {
            Ok(transfer) => {
                save_recording(&job.path, &job.recording, &transfer.data, true, Via::Wifi)
                    .map(|saved| (saved, transfer))
            }
            Err(error) => Err(error),
        };
        match outcome {
            Ok((saved, transfer)) => {
                on_event(WifiBatchEvent::Saved {
                    saved: &saved,
                    transfer: &transfer,
                });
                report.saved.push(saved);
            }
            Err(error) => {
                on_event(WifiBatchEvent::Failed {
                    recording: &job.recording,
                    error: &error,
                });
                let link_lost = error.is_link_lost() || !session.pocket.is_connected();
                let ap_gone = matches!(error, Error::Wifi(WifiError::AccessPoint(_)));
                report.failed.push((job.recording.clone(), error));
                if link_lost || ap_gone {
                    report.link_lost = link_lost;
                    report.not_attempted =
                        jobs[i + 1..].iter().map(|j| j.recording.clone()).collect();
                    break;
                }
            }
        }
    }
    report
}

#[cfg(test)]
mod tests;
