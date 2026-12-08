//! Staying connected, as the vendor app does.
//!
//! An [`Agent`] keeps a connection to one Pocket for as long as it runs: it reconnects
//! when the device comes back in range, follows what the device reports, writes the
//! live stream of a recording to a copy as it is made, downloads each recording once it
//! stops (and anything else not yet downloaded) and, if asked, deletes what it has
//! saved. [`AgentHandle::status`] tells what it knows; [`AgentHandle::events`] what
//! happened.
//!
//! The device takes one connection at a time, so the agent shares its own through a
//! [`hub::Hub`]: anything built on a [`Transport`] works through
//! [`AgentHandle::transport`], and on Unix [`socket`] serves the same to other
//! processes, so a `pocket` command does not have to wait for the agent to let go.

pub mod hub;
mod live;
#[cfg(unix)]
pub mod socket;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::cleanup::{CleanupOptions, delete_recordings, find_downloaded};
use crate::download::FetchOptions;
use crate::error::{Error, Result};
use crate::link::{Link, Transport};
use crate::lock::DeviceLock;
use crate::recording::{DeviceEvent, LivePacket};
use crate::session::{Connection, Mark, Pocket, Timing};
use crate::store::Store;
use crate::sync::{Plan, Selection, SyncEvent, download_each};
use crate::types::{DeviceState, Mode, Recording, RecordingName, SessionKey};
use hub::{Hub, HubTransport, TurnMode, VirtualLink};
use live::LiveCopy;

/// When to look for the device again after it was not found or the link dropped.
#[derive(Debug, Clone)]
pub struct Retry {
    /// While it has been gone less than `fast_for`, and whenever a recording was under
    /// way when the link dropped.
    pub fast: Duration,
    /// How long to keep trying at `fast`.
    pub fast_for: Duration,
    /// Then, until it has been gone `medium_for`.
    pub medium: Duration,
    /// How long to keep trying at `medium`.
    pub medium_for: Duration,
    /// After that.
    pub slow: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            fast: Duration::from_secs(5),
            fast_for: Duration::from_secs(60),
            medium: Duration::from_secs(30),
            medium_for: Duration::from_secs(600),
            slow: Duration::from_secs(120),
        }
    }
}

impl Retry {
    /// The wait before the next try, the device having been gone for `gone`.
    pub fn delay(&self, gone: Duration, recording: bool) -> Duration {
        if recording || gone < self.fast_for {
            self.fast
        } else if gone < self.medium_for {
            self.medium
        } else {
            self.slow
        }
    }
}

/// What the agent works with.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// The device's address.
    pub address: String,
    /// Its session key.
    pub key: SessionKey,
    /// Where recordings are saved.
    pub store: Store,
    /// Where live copies are written while recordings are made.
    pub live_dir: PathBuf,
    /// Delete recordings from the device once verified copies are saved.
    pub delete_after: bool,
    /// How downloads are retried.
    pub fetch: FetchOptions,
    /// How the device is listed before deleting.
    pub cleanup: CleanupOptions,
    /// Timings of the connection.
    pub timing: Timing,
    /// How long each look for the device lasts.
    pub find_timeout: Duration,
    /// How often the battery is asked while connected, as the vendor app does.
    pub heartbeat: Duration,
    /// Set the device clock when a new recording's name is this far off.
    pub drift: Duration,
    /// When to look again.
    pub retry: Retry,
    /// The device lock to hold while looking for the device and connected to it, so
    /// other processes do not connect meanwhile.
    pub lock_path: Option<PathBuf>,
}

impl AgentConfig {
    /// The defaults for the device at `address`.
    pub fn new(
        address: impl Into<String>,
        key: SessionKey,
        store: Store,
        live_dir: PathBuf,
    ) -> Self {
        Self {
            address: address.into(),
            key,
            store,
            live_dir,
            delete_after: false,
            fetch: FetchOptions::default(),
            cleanup: CleanupOptions::default(),
            timing: Timing::default(),
            find_timeout: Duration::from_secs(8),
            heartbeat: Duration::from_secs(30),
            drift: Duration::from_secs(60),
            retry: Retry::default(),
            lock_path: None,
        }
    }
}

/// The state of the connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum LinkStatus {
    /// Not tried yet.
    #[default]
    Starting,
    /// Not found; looking again at `next_try_at`.
    Searching {
        /// When the next look starts.
        next_try_at: Timestamp,
    },
    /// Found, connecting.
    Connecting,
    /// Connected and authenticated.
    Connected {
        /// Since when.
        since: Timestamp,
    },
    /// Let go on request, until asked to reconnect.
    Released,
    /// The device refused the session key.
    KeyRefused,
    /// Another process holds the device lock.
    Busy {
        /// Who, as its lock says.
        holder: String,
    },
}

/// What the device last reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// When it was last connected.
    pub seen_at: Timestamp,
    /// Battery, percent.
    pub battery: Option<u8>,
    /// Free storage, MB.
    pub free_mb: Option<u64>,
    /// Total storage, MB.
    pub total_mb: Option<u64>,
    /// Firmware version.
    pub firmware: Option<String>,
    /// USB mass storage.
    pub usb: Option<bool>,
    /// The side switch.
    pub mode: Option<Mode>,
    /// What it is doing.
    pub state: Option<DeviceState>,
}

impl DeviceInfo {
    fn seen_now() -> Self {
        Self {
            seen_at: Timestamp::now(),
            battery: None,
            free_mb: None,
            total_mb: None,
            firmware: None,
            usb: None,
            mode: None,
            state: None,
        }
    }
}

/// A recording under way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingStatus {
    /// The name it will be listed under.
    pub name: String,
    /// Paused.
    pub paused: bool,
    /// Seconds recorded at `as_of`.
    pub elapsed_s: u32,
    /// When `elapsed_s` was taken.
    pub as_of: Timestamp,
    /// Bytes of the live copy.
    pub live_bytes: u64,
    /// The live copy, if one is being written.
    pub live_path: Option<PathBuf>,
    /// The connection came up after the recording started, or dropped during it, so the
    /// live copy lacks part of it. The download afterwards has it all.
    pub partial: bool,
}

impl RecordingStatus {
    /// Seconds recorded by `now`.
    pub fn elapsed_at(&self, now: Timestamp) -> u32 {
        if self.paused {
            return self.elapsed_s;
        }
        let since = now.duration_since(self.as_of).as_secs().max(0);
        self.elapsed_s
            .saturating_add(u32::try_from(since).unwrap_or(u32::MAX))
    }
}

/// What the agent is busy with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Work {
    /// Nothing.
    #[default]
    Idle,
    /// Listing the device.
    Listing,
    /// Downloading.
    Downloading {
        /// Which, from 1.
        index: usize,
        /// Of how many.
        total: usize,
        /// Its name.
        name: String,
        /// Bytes so far.
        received: u64,
        /// Bytes in all, once announced.
        size: Option<u64>,
    },
    /// Deleting downloaded recordings from the device.
    Deleting,
}

/// How the last sync went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSummary {
    /// When it ended.
    pub at: Timestamp,
    /// Recordings saved.
    pub saved: usize,
    /// Recordings that failed.
    pub failed: usize,
    /// Recordings deleted from the device.
    pub deleted: usize,
    /// Why it stopped short, if it did.
    pub error: Option<String>,
}

/// A recording on the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnDevice {
    /// As listed.
    pub recording: Recording,
    /// A copy was saved (it may have been handed off since).
    pub downloaded: bool,
}

/// Everything the agent knows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    /// The connection.
    pub link: LinkStatus,
    /// The device as last seen.
    pub device: Option<DeviceInfo>,
    /// The recording under way.
    pub recording: Option<RecordingStatus>,
    /// What the agent is doing.
    pub work: Work,
    /// How the last sync went.
    pub last_sync: Option<SyncSummary>,
    /// What is on the device, as of the last sync.
    pub on_device: Option<Vec<OnDevice>>,
    /// Whether downloaded recordings are deleted from the device.
    pub delete_after: bool,
}

/// Something that happened, to tell the user about.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AgentEvent {
    /// The device reported something.
    Device(DeviceEvent),
    /// A recording was downloaded and saved.
    Saved {
        /// Its name.
        name: String,
        /// Where.
        path: PathBuf,
        /// Its length.
        duration_s: u32,
        /// Verified against the size the device announced.
        verified: bool,
    },
    /// Something went wrong that the user should know about.
    Problem(String),
    /// The battery fell below a warning level.
    LowBattery(u8),
}

#[derive(Debug)]
enum Control {
    SyncNow,
    Refresh,
    Release,
    Reconnect,
    /// Let go until the sender is dropped.
    Lease(oneshot::Receiver<()>),
    Quit,
}

struct Shared<L: Link> {
    config: AgentConfig,
    hub: Arc<Hub<L>>,
    status: watch::Sender<AgentStatus>,
    events: broadcast::Sender<AgentEvent>,
    control: mpsc::UnboundedSender<Control>,
    delete_after: AtomicBool,
}

impl<L: Link> Shared<L> {
    fn update(&self, change: impl FnOnce(&mut AgentStatus)) {
        self.status.send_if_modified(|status| {
            let before = status.clone();
            change(status);
            *status != before
        });
    }

    fn tell(&self, event: AgentEvent) {
        let _ = self.events.send(event);
    }

    fn device(&self, change: impl FnOnce(&mut DeviceInfo)) {
        self.update(|status| change(status.device.get_or_insert_with(DeviceInfo::seen_now)));
    }
}

/// A handle on a running [`Agent`]: what it knows, and what to ask of it. Cheap to clone.
pub struct AgentHandle<L: Link> {
    shared: Arc<Shared<L>>,
}

impl<L: Link> Clone for AgentHandle<L> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<L: Link> std::fmt::Debug for AgentHandle<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentHandle")
            .field("address", &self.shared.config.address)
            .finish_non_exhaustive()
    }
}

impl<L: Link> AgentHandle<L> {
    /// What the agent knows, kept current.
    pub fn status(&self) -> watch::Receiver<AgentStatus> {
        self.shared.status.subscribe()
    }

    /// What happens from now on.
    pub fn events(&self) -> broadcast::Receiver<AgentEvent> {
        self.shared.events.subscribe()
    }

    /// The agent's configuration.
    pub fn config(&self) -> &AgentConfig {
        &self.shared.config
    }

    /// A transport whose connections are shared with the agent's.
    pub fn transport(&self) -> HubTransport<L> {
        HubTransport::new(Arc::clone(&self.shared.hub))
    }

    /// A virtual connection, for a client that speaks the protocol itself.
    pub fn open(&self) -> Option<(VirtualLink<L>, crate::link::LinkEvents)> {
        self.shared.hub.open(TurnMode::Span)
    }

    /// Whether the device is connected.
    pub fn is_connected(&self) -> bool {
        self.shared.hub.is_up()
    }

    /// Waits until the device is connected, at most `timeout`; whether it is.
    pub async fn wait_connected(&self, timeout: Duration) -> bool {
        self.shared.hub.wait_up(timeout).await
    }

    /// An authenticated session through the agent's connection. It holds the device
    /// from its first command until it is closed, so close it promptly.
    pub async fn pocket(&self) -> Result<Pocket<VirtualLink<L>>> {
        let config = &self.shared.config;
        Pocket::connect_with(
            &self.transport(),
            &config.address,
            &config.key,
            config.timing.clone(),
        )
        .await
    }

    /// Downloads what is not downloaded yet, now.
    pub fn sync_now(&self) {
        let _ = self.shared.control.send(Control::SyncNow);
    }

    /// Asks the device about itself again (battery, storage, the side switch, USB), after
    /// a change made through [`pocket`](Self::pocket).
    pub fn refresh(&self) {
        let _ = self.shared.control.send(Control::Refresh);
    }

    /// Lets go of the device, so another app can connect, until [`reconnect`](Self::reconnect).
    pub fn release(&self) {
        let _ = self.shared.control.send(Control::Release);
    }

    /// Looks for the device again now, after a release or between tries.
    pub fn reconnect(&self) {
        let _ = self.shared.control.send(Control::Reconnect);
    }

    /// Lets go of the device until the returned guard is dropped, for a client that
    /// needs a connection of its own.
    pub fn lease(&self) -> Lease {
        let (guard, until) = oneshot::channel();
        let _ = self.shared.control.send(Control::Lease(until));
        Lease { _guard: guard }
    }

    /// Whether downloaded recordings are deleted from the device.
    pub fn set_delete_after(&self, delete_after: bool) {
        self.shared
            .delete_after
            .store(delete_after, Ordering::SeqCst);
        self.shared
            .update(|status| status.delete_after = delete_after);
    }

    /// Stops the agent.
    pub fn quit(&self) {
        let _ = self.shared.control.send(Control::Quit);
    }
}

/// Keeps the agent away from the device while held.
#[derive(Debug)]
pub struct Lease {
    _guard: oneshot::Sender<()>,
}

/// How a look for the device went.
enum Attempt {
    Ended(Ended),
    NotReached,
    Refused,
    Busy(String),
}

/// Why a connection ended.
enum Ended {
    Lost { recording: bool },
    Released,
    Lease(oneshot::Receiver<()>),
    Quit,
}

/// Keeps a connection to one Pocket; see the [module docs](self).
pub struct Agent<T: Transport> {
    transport: T,
    shared: Arc<Shared<T::Link>>,
    control: mpsc::UnboundedReceiver<Control>,
}

impl<T: Transport> std::fmt::Debug for Agent<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("address", &self.shared.config.address)
            .finish_non_exhaustive()
    }
}

impl<T: Transport> Agent<T> {
    /// An agent for `config`'s device, connecting through `transport`. Nothing happens
    /// until it [`run`](Self::run)s.
    pub fn new(transport: T, config: AgentConfig) -> (Self, AgentHandle<T::Link>) {
        let (control, receiver) = mpsc::unbounded_channel();
        let delete_after = config.delete_after;
        let shared = Arc::new(Shared {
            hub: Hub::new(config.address.clone(), config.key.clone()),
            config,
            status: watch::Sender::new(AgentStatus {
                delete_after,
                ..AgentStatus::default()
            }),
            events: broadcast::Sender::new(256),
            control,
            delete_after: AtomicBool::new(delete_after),
        });
        let handle = AgentHandle {
            shared: Arc::clone(&shared),
        };
        (
            Self {
                transport,
                shared,
                control: receiver,
            },
            handle,
        )
    }

    /// Runs until [`AgentHandle::quit`], or until every handle is gone.
    pub async fn run(mut self) {
        let retry = self.shared.config.retry.clone();
        let mut gone_since: Option<Instant> = None;
        let mut recording_dropped = false;
        let mut released = false;
        loop {
            if released {
                match self.control.recv().await {
                    Some(Control::Reconnect) => released = false,
                    Some(Control::Quit) | None => return,
                    Some(_) => continue,
                }
            }
            match self.attempt().await {
                Attempt::Ended(ended) => {
                    gone_since = None;
                    match ended {
                        Ended::Lost { recording } => recording_dropped = recording,
                        Ended::Released => {
                            self.shared.update(|s| s.link = LinkStatus::Released);
                            released = true;
                            continue;
                        }
                        Ended::Lease(until) => {
                            self.shared.update(|s| s.link = LinkStatus::Released);
                            let _ = until.await;
                            continue;
                        }
                        Ended::Quit => return,
                    }
                }
                Attempt::Refused => {
                    self.shared.update(|s| s.link = LinkStatus::KeyRefused);
                    self.shared.tell(AgentEvent::Problem(
                        "the Pocket refused the session key; run `pocket setup` or `pocket pair`"
                            .into(),
                    ));
                }
                Attempt::Busy(holder) => {
                    self.shared.update(|s| s.link = LinkStatus::Busy { holder });
                }
                Attempt::NotReached => {}
            }
            let gone = gone_since.get_or_insert_with(Instant::now).elapsed();
            let delay = retry.delay(gone, recording_dropped);
            if !matches!(
                self.shared.status.borrow().link,
                LinkStatus::KeyRefused | LinkStatus::Busy { .. }
            ) {
                let next_try_at = Timestamp::now()
                    .checked_add(delay)
                    .unwrap_or_else(|_| Timestamp::now());
                self.shared
                    .update(|s| s.link = LinkStatus::Searching { next_try_at });
            }
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                control = self.control.recv() => match control {
                    // Sync now, refresh and reconnect all mean: look for it now.
                    Some(Control::Reconnect | Control::SyncNow | Control::Refresh) => {}
                    Some(Control::Release) => {
                        released = true;
                        self.shared.update(|s| s.link = LinkStatus::Released);
                    }
                    Some(Control::Lease(until)) => {
                        let _ = until.await;
                    }
                    Some(Control::Quit) | None => return,
                },
            }
        }
    }

    /// One look for the device, and following it if found, with the device lock held.
    async fn attempt(&mut self) -> Attempt {
        let _lock = match &self.shared.config.lock_path {
            Some(path) => {
                let holder = format!("pid {} (agent)", std::process::id());
                match DeviceLock::acquire(path, &holder) {
                    Ok(lock) => Some(lock),
                    Err(Error::Locked { holder }) => return Attempt::Busy(holder),
                    Err(error) => {
                        tracing::warn!(%error, "could not take the device lock");
                        None
                    }
                }
            }
            None => None,
        };
        match self.connect_once().await {
            Ok(()) => Attempt::Ended(self.connected().await),
            Err(Error::KeyRejected) => Attempt::Refused,
            Err(error) => {
                tracing::debug!(%error, "the Pocket was not reached");
                Attempt::NotReached
            }
        }
    }

    async fn connect_once(&mut self) -> Result<()> {
        let config = &self.shared.config;
        let Some(advertisement) = self
            .transport
            .find(&config.address, config.find_timeout)
            .await?
        else {
            return Err(Error::DeviceNotFound {
                address: config.address.clone(),
            });
        };
        self.shared.update(|s| s.link = LinkStatus::Connecting);
        let (link, events) = self
            .transport
            .connect(&config.address, config.timing.connect)
            .await?;
        self.shared
            .hub
            .attach(link, events, advertisement, config.timing.reply)
            .await?;
        tracing::info!("connected to the Pocket");
        Ok(())
    }

    /// Follows the device until the connection ends.
    async fn connected(&mut self) -> Ended {
        let shared = Arc::clone(&self.shared);
        let config = &shared.config;
        let Some((link, events)) = shared.hub.open(TurnMode::PerWrite) else {
            return Ended::Lost { recording: false };
        };
        let monitor = match Connection::from_link(link, events, config.timing.clone())
            .authenticate(&config.key)
            .await
        {
            Ok(monitor) => monitor,
            Err(error) => {
                tracing::warn!(%error, "the agent's own session failed");
                shared.hub.detach().await;
                return Ended::Lost { recording: false };
            }
        };
        let mut events = monitor.events_since(Mark::START);
        let mut live = match monitor.live_audio().await {
            Ok(live) => Some(live),
            Err(error) => {
                tracing::warn!(%error, "no live audio");
                None
            }
        };
        let since = Timestamp::now();
        shared.update(|s| {
            s.link = LinkStatus::Connected { since };
            s.device.get_or_insert_with(DeviceInfo::seen_now).seen_at = since;
        });

        let mut session = Session {
            shared: Arc::clone(&shared),
            live: LiveCopy::new(config.live_dir.clone()),
            low_battery_told: None,
            sync: None,
            sync_again: false,
            last_live_update: Instant::now(),
        };
        let idle = session.refresh(&monitor).await;
        if idle {
            session.start_sync();
        }
        let mut heartbeat =
            tokio::time::interval_at(Instant::now() + config.heartbeat, config.heartbeat);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let ended = loop {
            tokio::select! {
                event = events.next() => match event {
                    Some(event) => session.on_event(event, &monitor),
                    None => break Ended::Lost { recording: session.recording() },
                },
                packet = async { live.as_mut()?.next().await }, if live.is_some() => match packet {
                    Some(LivePacket::Audio(bytes)) => session.on_audio(&bytes),
                    Some(LivePacket::Missed(packets)) => {
                        tracing::warn!(packets, "live audio was not read in time");
                        session.mark_partial();
                    }
                    None => live = None,
                },
                _ = heartbeat.tick() => {
                    let monitor = monitor.clone();
                    tokio::spawn(async move { let _ = monitor.battery().await; });
                }
                summary = async { session.sync.as_mut().expect("guarded").await }, if session.sync.is_some() => {
                    session.sync = None;
                    let failed = |error: String| SyncSummary {
                        at: Timestamp::now(), saved: 0, failed: 0, deleted: 0, error: Some(error),
                    };
                    session.finished_sync(match summary {
                        Ok(Ok(summary)) => summary,
                        Ok(Err(error)) => failed(error.to_string()),
                        Err(error) => failed(error.to_string()),
                    });
                }
                control = self.control.recv() => match control {
                    Some(Control::SyncNow) => session.start_sync(),
                    Some(Control::Refresh) => {
                        session.refresh(&monitor).await;
                    }
                    Some(Control::Reconnect) => {}
                    Some(Control::Release) => break Ended::Released,
                    Some(Control::Lease(until)) => break Ended::Lease(until),
                    Some(Control::Quit) | None => break Ended::Quit,
                },
            }
        };
        if let Some(sync) = session.sync.take() {
            sync.abort();
        }
        session.live.close();
        drop(monitor);
        shared.hub.detach().await;
        shared.update(|s| {
            s.work = Work::Idle;
            if let Some(recording) = &mut s.recording {
                recording.partial = true;
            }
        });
        if !matches!(ended, Ended::Lost { recording: true }) {
            shared.update(|s| s.recording = None);
        }
        ended
    }
}

/// One connection's worth of following the device.
struct Session<L: Link> {
    shared: Arc<Shared<L>>,
    live: LiveCopy,
    low_battery_told: Option<u8>,
    sync: Option<JoinHandle<Result<SyncSummary>>>,
    sync_again: bool,
    last_live_update: Instant,
}

/// Warn when the battery falls to these levels.
const LOW_BATTERY: [u8; 2] = [15, 5];

impl<L: Link> Session<L> {
    fn recording(&self) -> bool {
        self.shared.status.borrow().recording.is_some()
    }

    /// Asks the device about itself; true if it is idle.
    async fn refresh(&mut self, monitor: &Pocket<VirtualLink<L>>) -> bool {
        let status = monitor.status().await.ok();
        let usb = monitor.usb().await.ok().flatten();
        let mode = monitor.mode().await.ok();
        let state = status.as_ref().and_then(|s| s.state);
        if let Some(battery) = status.as_ref().and_then(|s| s.battery) {
            self.battery(battery);
        }
        self.shared.device(|device| {
            if let Some(status) = &status {
                device.firmware = status.firmware.as_ref().map(ToString::to_string);
                if let Some(storage) = status.storage {
                    device.free_mb = Some(storage.free_mb);
                    device.total_mb = Some(storage.total_mb);
                }
            }
            device.usb = usb.or(device.usb);
            device.mode = mode.or(device.mode.take());
            device.state = state.or(device.state);
        });
        if state == Some(DeviceState::Idle) {
            self.shared.update(|s| s.recording = None);
        }
        state == Some(DeviceState::Idle)
    }

    fn on_event(&mut self, event: DeviceEvent, monitor: &Pocket<VirtualLink<L>>) {
        self.shared.tell(AgentEvent::Device(event.clone()));
        let now = Timestamp::now();
        match event {
            DeviceEvent::Mode(mode) => self.shared.device(|d| d.mode = Some(mode)),
            DeviceEvent::Battery(percent) => self.battery(percent),
            DeviceEvent::State(state) => {
                self.shared.device(|d| d.state = Some(state));
                if state == DeviceState::Idle && self.recording() {
                    self.stopped();
                }
            }
            DeviceEvent::RecordingStarted { name } => {
                self.began(name.clone(), 0, false, now);
                self.check_clock(&name, monitor);
            }
            DeviceEvent::RecordingInProgress { name, elapsed_s } => {
                self.began(name, elapsed_s, true, now);
            }
            DeviceEvent::RecordingPaused => {
                self.shared.device(|d| d.state = Some(DeviceState::Paused));
                self.shared.update(|s| {
                    if let Some(r) = &mut s.recording {
                        r.elapsed_s = r.elapsed_at(now);
                        r.as_of = now;
                        r.paused = true;
                    }
                });
            }
            DeviceEvent::RecordingResumed => {
                self.shared
                    .device(|d| d.state = Some(DeviceState::Recording));
                self.shared.update(|s| {
                    if let Some(r) = &mut s.recording {
                        r.as_of = now;
                        r.paused = false;
                    }
                });
            }
            DeviceEvent::RecordingStopped => self.stopped(),
            _ => {}
        }
    }

    fn began(&mut self, name: String, elapsed_s: u32, joined: bool, now: Timestamp) {
        let path = self.live.open(&name, joined);
        let live_bytes = self.live.len();
        self.shared
            .device(|d| d.state = Some(DeviceState::Recording));
        self.shared.update(|s| {
            s.recording = Some(RecordingStatus {
                name,
                paused: false,
                elapsed_s,
                as_of: now,
                live_bytes,
                live_path: path,
                partial: joined,
            });
        });
    }

    fn stopped(&mut self) {
        self.live.close();
        self.shared.device(|d| d.state = Some(DeviceState::Idle));
        self.shared.update(|s| s.recording = None);
        self.start_sync();
    }

    fn on_audio(&mut self, bytes: &[u8]) {
        if !self.recording() {
            return;
        }
        self.live.write(bytes);
        if self.last_live_update.elapsed() >= Duration::from_secs(1) {
            self.last_live_update = Instant::now();
            let len = self.live.len();
            self.shared.update(|s| {
                if let Some(r) = &mut s.recording {
                    r.live_bytes = len;
                }
            });
        }
    }

    fn mark_partial(&self) {
        self.shared.update(|s| {
            if let Some(r) = &mut s.recording {
                r.partial = true;
            }
        });
    }

    fn battery(&mut self, percent: u8) {
        self.shared.device(|d| d.battery = Some(percent));
        if percent > LOW_BATTERY[0] + 5 {
            self.low_battery_told = None;
        }
        if let Some(level) = LOW_BATTERY
            .iter()
            .copied()
            .filter(|level| percent <= *level)
            .min()
            && self.low_battery_told.is_none_or(|told| level < told)
        {
            self.low_battery_told = Some(level);
            self.shared.tell(AgentEvent::LowBattery(percent));
        }
    }

    /// Sets the device clock if a recording just started under a name that is off.
    fn check_clock(&self, name: &str, monitor: &Pocket<VirtualLink<L>>) {
        let Some(named) = name
            .parse::<RecordingName>()
            .ok()
            .and_then(|n| n.started_at())
        else {
            return;
        };
        let now = Timestamp::now();
        let off = now.duration_since(named).unsigned_abs();
        if off <= self.shared.config.drift {
            return;
        }
        tracing::info!(
            off_s = off.as_secs(),
            "the Pocket's clock is off; setting it"
        );
        let monitor = monitor.clone();
        tokio::spawn(async move {
            if let Err(error) = monitor.set_time(Timestamp::now()).await {
                tracing::warn!(%error, "setting the clock failed");
            }
        });
    }

    fn start_sync(&mut self) {
        if self.recording() {
            return;
        }
        if self.sync.is_some() {
            self.sync_again = true;
            return;
        }
        self.sync = Some(tokio::spawn(sync(Arc::clone(&self.shared))));
    }

    fn finished_sync(&mut self, summary: SyncSummary) {
        if let Some(error) = &summary.error {
            tracing::warn!(error, "sync failed");
        }
        self.shared.update(|s| {
            s.work = Work::Idle;
            s.last_sync = Some(summary);
        });
        if std::mem::take(&mut self.sync_again) {
            self.start_sync();
        }
    }
}

/// Downloads what is not downloaded yet, deletes what was if asked, and lists what is
/// left, all through the hub.
async fn sync<L: Link>(shared: Arc<Shared<L>>) -> Result<SyncSummary> {
    let config = &shared.config;
    let transport = HubTransport::new(Arc::clone(&shared.hub));
    shared.update(|s| s.work = Work::Listing);
    let recordings = list(&transport, config).await?;
    let plan = Plan::new(&config.store, recordings, &Selection::default());
    let report = download_each(
        &transport,
        &config.address,
        &config.key,
        &config.store,
        &plan.todo,
        &config.fetch,
        |event| match event {
            SyncEvent::Started {
                index,
                total,
                recording,
            } => shared.update(|s| {
                s.work = Work::Downloading {
                    index,
                    total,
                    name: recording.id.name.to_string(),
                    received: 0,
                    size: None,
                };
            }),
            SyncEvent::Fetch(crate::download::FetchEvent::Progress(progress)) => {
                shared.update(|s| {
                    if let Work::Downloading { received, size, .. } = &mut s.work {
                        *received = progress.received;
                        *size = progress.total;
                    }
                });
            }
            _ => {}
        },
    )
    .await?;
    for saved in &report.saved {
        let name = saved
            .path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if saved.sidecar.verified {
            live::remove(&config.live_dir, &name);
        }
        shared.tell(AgentEvent::Saved {
            name,
            path: saved.path.clone(),
            duration_s: saved.sidecar.duration_s,
            verified: saved.sidecar.verified,
        });
    }
    for (recording, error) in &report.failed {
        let kept = live::path(&config.live_dir, recording.id.name.as_str());
        let note = if kept.exists() {
            format!("; its live copy is kept at {}", kept.display())
        } else {
            String::new()
        };
        shared.tell(AgentEvent::Problem(format!(
            "downloading {} failed: {error}{note}",
            recording.id
        )));
    }
    let mut deleted = 0;
    if shared.delete_after.load(Ordering::SeqCst) && report.failed.is_empty() && !report.link_lost {
        shared.update(|s| s.work = Work::Deleting);
        let candidates = find_downloaded(
            &transport,
            &config.address,
            &config.key,
            &config.store,
            &config.cleanup,
        )
        .await?;
        if !candidates.deletable.is_empty() {
            let deletion = delete_recordings(
                &transport,
                &config.address,
                &config.key,
                &candidates.deletable,
                &config.timing,
                |_, _| {},
            )
            .await?;
            deleted = deletion.deleted();
        }
    }
    shared.update(|s| s.work = Work::Listing);
    let left = list(&transport, config).await?;
    let pocket = Pocket::connect_with(
        &transport,
        &config.address,
        &config.key,
        config.timing.clone(),
    )
    .await?;
    let storage = pocket.storage().await.ok();
    pocket.close().await;
    shared.update(|s| {
        s.on_device = Some(
            left.into_iter()
                .map(|recording| OnDevice {
                    downloaded: !config.store.needs_download(&recording.id),
                    recording,
                })
                .collect(),
        );
        if let (Some(storage), Some(device)) = (storage, &mut s.device) {
            device.free_mb = Some(storage.free_mb);
            device.total_mb = Some(storage.total_mb);
        }
    });
    Ok(SyncSummary {
        at: Timestamp::now(),
        saved: report.saved.len(),
        failed: report.failed.len(),
        deleted,
        error: report
            .link_lost
            .then(|| "the connection dropped during a download".to_owned()),
    })
}

async fn list<L: Link>(
    transport: &HubTransport<L>,
    config: &AgentConfig,
) -> Result<Vec<Recording>> {
    let pocket = Pocket::connect_with(
        transport,
        &config.address,
        &config.key,
        config.timing.clone(),
    )
    .await?;
    let recordings = pocket.recordings().await;
    pocket.close().await;
    recordings
}

#[cfg(test)]
mod tests;
