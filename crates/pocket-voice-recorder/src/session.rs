//! A connection to a Pocket: [`Connection`] until a session key is accepted, [`Pocket`]
//! after.
//!
//! Every reply received is kept, in order, with its arrival time. A command records a
//! [`Mark`] before it is sent and then looks only at what arrived after it, so replies
//! that come on their own schedule (`WIFIS` changes, `MCU&OFF`) can be waited for, and
//! a late answer to an earlier command is never taken for the answer to a new one.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use jiff::Timestamp;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::ble_download::AudioSink;
use crate::error::{Error, Result};
use crate::link::{Link, LinkEvent, LinkEvents, Transport};
use crate::listing::{DatesBuilder, Listing, ListingBuilder, Step};
use crate::protocol::{Command, Message, split_messages};
use crate::types::{
    DeviceState, Firmware, Recording, RecordingDate, SessionKey, Storage, sort_chronologically,
};

/// How long to wait for what. The defaults follow upstream's observed timings.
#[derive(Debug, Clone)]
pub struct Timing {
    /// Finding the device and connecting.
    pub connect: Duration,
    /// A reply to a simple query.
    pub reply: Duration,
    /// After the last entry of a listing that has not sent its end yet, how long to wait
    /// for more.
    pub listing_quiet: Duration,
    /// A whole listing, at most.
    pub listing: Duration,
    /// Before asking for an incomplete listing again, so late replies to the first ask
    /// arrive before the second one starts.
    pub listing_retry_pause: Duration,
    /// Between the listings of several dates, not to overwhelm the device.
    pub between_dates: Duration,
    /// With no audio arriving for this long, a Bluetooth transfer has stalled.
    pub transfer_stall: Duration,
    /// After `MCU&OFF`, how long notifications still in flight may take.
    pub transfer_end_grace: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(20),
            reply: Duration::from_secs(5),
            listing_quiet: Duration::from_millis(1500),
            listing: Duration::from_secs(10),
            listing_retry_pause: Duration::from_secs(1),
            between_dates: Duration::from_millis(200),
            transfer_stall: Duration::from_secs(25),
            transfer_end_grace: Duration::from_secs(1),
        }
    }
}

/// A position in the stream of received messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark(usize);

impl Mark {
    /// Before the first message of a connection, or the oldest still kept.
    pub const START: Self = Self(0);
}

/// A message and when it arrived.
#[derive(Debug, Clone)]
pub struct Received {
    /// When it arrived.
    pub at: Instant,
    /// What it was.
    pub message: Message,
}

/// The messages of a connection. A connection can last for weeks, so only the latest
/// are kept; a [`Mark`] counts every message there has been.
#[derive(Debug, Default)]
struct Log {
    forgotten: usize,
    kept: VecDeque<Received>,
}

/// Far more than a listing of a full device, the longest thing read in one go.
const LOG_LIMIT: usize = 16_384;

impl Log {
    fn push(&mut self, received: Received) {
        if self.kept.len() == LOG_LIMIT {
            self.kept.pop_front();
            self.forgotten += 1;
        }
        self.kept.push_back(received);
    }

    fn end(&self) -> Mark {
        Mark(self.forgotten + self.kept.len())
    }

    /// The first message at or after `mark`, and the mark after it.
    fn next(&self, mark: Mark) -> Option<(&Received, Mark)> {
        let index = mark.0.saturating_sub(self.forgotten);
        let received = self.kept.get(index)?;
        Some((received, Mark(self.forgotten + index + 1)))
    }
}

/// What the event pump shares with the session.
#[derive(Debug)]
pub(crate) struct Mailbox {
    messages: Mutex<Log>,
    pub(crate) audio: Mutex<AudioSink>,
    /// Audio that no download takes: a recording, streamed live as it is made. Taken on
    /// disconnect, which ends every [`LiveAudio`](crate::recording::LiveAudio).
    live: Mutex<Option<broadcast::Sender<Vec<u8>>>>,
    /// Stay subscribed to audio after a download, for the live stream.
    keep_audio: AtomicBool,
    /// Whether a recording is under way (paused or not), as last reported.
    recording: Mutex<Option<DeviceState>>,
    disconnected: AtomicBool,
    changed: watch::Sender<u64>,
}

/// Live audio packets buffered for a slow listener: about two minutes.
const LIVE_BUFFER: usize = 4096;

impl Mailbox {
    fn new() -> Self {
        Self {
            messages: Mutex::default(),
            audio: Mutex::new(AudioSink::Off),
            live: Mutex::new(Some(broadcast::Sender::new(LIVE_BUFFER))),
            keep_audio: AtomicBool::new(false),
            recording: Mutex::new(None),
            disconnected: AtomicBool::new(false),
            changed: watch::Sender::new(0),
        }
    }

    fn live(&self) -> MutexGuard<'_, Option<broadcast::Sender<Vec<u8>>>> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A receiver of live audio, unless the connection is gone.
    pub(crate) fn listen(&self) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.live().as_ref().map(broadcast::Sender::subscribe)
    }

    pub(crate) fn keep_audio(&self) {
        self.keep_audio.store(true, Ordering::SeqCst);
    }

    pub(crate) fn keeps_audio(&self) -> bool {
        self.keep_audio.load(Ordering::SeqCst)
    }

    /// What the device was last known to be doing, from its events and `STE` answers.
    pub(crate) fn recording(&self) -> Option<DeviceState> {
        *self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn track(&self, message: &Message) {
        let state = match message {
            Message::RecordingStarted(_)
            | Message::RecordingResumed
            | Message::RecordingInProgress { .. } => DeviceState::Recording,
            Message::RecordingPaused => DeviceState::Paused,
            Message::RecordingStopped => DeviceState::Idle,
            Message::State(code) => DeviceState::from(*code),
            _ => return,
        };
        *self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn messages(&self) -> MutexGuard<'_, Log> {
        self.messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn audio(&self) -> MutexGuard<'_, AudioSink> {
        self.audio
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub(crate) fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::SeqCst)
    }

    fn deliver(&self, event: LinkEvent) -> bool {
        match event {
            LinkEvent::Reply(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let now = Instant::now();
                let mut messages = self.messages();
                for part in split_messages(&text) {
                    let message = Message::parse(part);
                    if let Message::WifiCredentials { ssid, .. } = &message {
                        tracing::trace!(ssid, "received WiFi credentials");
                    } else {
                        tracing::trace!(reply = part, "received");
                    }
                    self.track(&message);
                    messages.push(Received { at: now, message });
                }
            }
            LinkEvent::Audio(bytes) => {
                // After `MCU&STO`, audio is a download, if another client of the
                // agent's connection runs one; a recording's audio is all here by then.
                // Paused still streams: audio resumes before `MCU&RESU`.
                let stopped = self.recording() == Some(DeviceState::Idle);
                if !self.audio().feed(&bytes)
                    && !stopped
                    && let Some(live) = self.live().as_ref()
                {
                    // No listener is not an error: the audio is just not wanted.
                    let _ = live.send(bytes);
                }
            }
            LinkEvent::Disconnected => {
                tracing::debug!("the device disconnected");
                self.live().take();
                self.disconnected.store(true, Ordering::SeqCst);
                self.bump();
                return false;
            }
        }
        self.bump();
        true
    }
}

async fn pump(mailbox: Arc<Mailbox>, mut events: LinkEvents) {
    while let Some(event) = events.recv().await {
        if !mailbox.deliver(event) {
            return;
        }
    }
    mailbox.live().take();
    mailbox.disconnected.store(true, Ordering::SeqCst);
    mailbox.bump();
}

/// The parts of a session shared by [`Connection`] and [`Pocket`] handles.
#[derive(Debug)]
pub(crate) struct Core<L: Link> {
    link: Arc<L>,
    pub(crate) mailbox: Arc<Mailbox>,
    pub(crate) timing: Timing,
    write_lock: tokio::sync::Mutex<()>,
    pump: JoinHandle<()>,
    closed: AtomicBool,
}

impl<L: Link> Core<L> {
    fn start(link: L, events: LinkEvents, timing: Timing) -> Self {
        let mailbox = Arc::new(Mailbox::new());
        let pump = tokio::spawn(pump(Arc::clone(&mailbox), events));
        Self {
            link: Arc::new(link),
            mailbox,
            timing,
            write_lock: tokio::sync::Mutex::new(()),
            pump,
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn link(&self) -> &L {
        &self.link
    }

    pub(crate) fn mark(&self) -> Mark {
        self.mailbox.messages().end()
    }

    pub(crate) fn is_connected(&self) -> bool {
        !self.mailbox.is_disconnected() && !self.closed.load(Ordering::SeqCst)
    }

    /// The message at `mark`, if it has arrived, and the mark after it.
    pub(crate) fn message_after(&self, mark: Mark) -> Option<(Message, Mark)> {
        let messages = self.mailbox.messages();
        messages
            .next(mark)
            .map(|(received, next)| (received.message.clone(), next))
    }

    /// Sends a command without waiting for anything. Returns the mark before it.
    pub(crate) async fn send(&self, command: &Command) -> Result<Mark> {
        if !self.is_connected() {
            return Err(Error::Disconnected);
        }
        let _guard = self.write_lock.lock().await;
        // An agent answers a session key itself, whoever has the device.
        if !matches!(command, Command::SessionKey(_)) {
            self.link.take_turn().await?;
        }
        let mark = self.mark();
        tracing::debug!(%command, "send");
        self.link.write_command(&command.encode()).await?;
        Ok(mark)
    }

    /// The first message after `mark` that `select` picks, or `None` on timeout or
    /// disconnect.
    pub(crate) async fn wait_for<T>(
        &self,
        mark: Mark,
        timeout: Duration,
        mut select: impl FnMut(&Message) -> Option<T>,
    ) -> Option<T> {
        let deadline = Instant::now() + timeout;
        let mut changed = self.mailbox.subscribe();
        let mut position = mark;
        loop {
            {
                let messages = self.mailbox.messages();
                while let Some((received, next)) = messages.next(position) {
                    position = next;
                    if let Some(value) = select(&received.message) {
                        return Some(value);
                    }
                }
            }
            if !self.is_connected() {
                return None;
            }
            match tokio::time::timeout_at(deadline, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => return None,
            }
        }
    }

    /// Sends `command` and waits for the reply `select` picks.
    pub(crate) async fn request<T>(
        &self,
        command: &Command,
        timeout: Duration,
        select: impl FnMut(&Message) -> Option<T>,
    ) -> Result<Option<T>> {
        let mark = self.send(command).await?;
        Ok(self.wait_for(mark, timeout, select).await)
    }

    /// Like [`request`](Self::request), but no answer is an error.
    pub(crate) async fn query<T>(
        &self,
        command: &Command,
        select: impl FnMut(&Message) -> Option<T>,
    ) -> Result<T> {
        match self.request(command, self.timing.reply, select).await? {
            Some(value) => Ok(value),
            None if !self.is_connected() => Err(Error::Disconnected),
            None => Err(Error::NoReply {
                command: command.to_string(),
            }),
        }
    }

    /// Sends `command` and feeds what follows to `step` until it reports
    /// [`Step::Done`], nothing relevant has arrived for `quiet` (once something has),
    /// or `limit` has passed. Returns whether it was done.
    async fn collect(
        &self,
        command: &Command,
        quiet: Duration,
        limit: Duration,
        mut step: impl FnMut(&Message) -> Step,
    ) -> Result<bool> {
        let mark = self.send(command).await?;
        let started = Instant::now();
        let mut changed = self.mailbox.subscribe();
        let mut position = mark;
        let mut last_progress: Option<Instant> = None;
        loop {
            {
                let messages = self.mailbox.messages();
                while let Some((received, next)) = messages.next(position) {
                    position = next;
                    match step(&received.message) {
                        Step::Ignore => {}
                        Step::Progress => last_progress = Some(received.at),
                        Step::Done => return Ok(true),
                    }
                }
            }
            if !self.is_connected() {
                return Err(Error::Disconnected);
            }
            let deadline = match last_progress {
                Some(at) => (at + quiet).min(started + limit),
                None => started + limit,
            };
            match tokio::time::timeout_at(deadline, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(Error::Disconnected),
                Err(_) => return Ok(false),
            }
        }
    }

    async fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Err(error) = self.link.disconnect().await {
            tracing::debug!(%error, "disconnecting failed");
        }
        self.pump.abort();
    }
}

impl<L: Link> Drop for Core<L> {
    fn drop(&mut self) {
        self.pump.abort();
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // A dropped session still has to let go of the device, which takes one
        // connection at a time.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let link = Arc::clone(&self.link);
            runtime.spawn(async move {
                let _ = link.disconnect().await;
            });
        }
    }
}

/// The answer to a session key.
#[derive(Debug)]
pub enum LoginOutcome<L: Link> {
    /// `MCU&SK&OK`: the session is authenticated.
    Accepted(Pocket<L>),
    /// `MCU&SK&ERR`: the device has another key, and drops the connection.
    Rejected,
    /// No answer in time, which is not a refusal: a reset device may have taken the key.
    NoAnswer(Connection<L>),
}

/// A connected Pocket that has not accepted a session key yet.
#[derive(Debug)]
pub struct Connection<L: Link> {
    core: Arc<Core<L>>,
}

impl<L: Link> Connection<L> {
    /// Connects to the device at `address` through `transport`, with default timings.
    pub async fn open<T>(transport: &T, address: &str) -> Result<Self>
    where
        T: Transport<Link = L>,
    {
        Self::open_with(transport, address, Timing::default()).await
    }

    /// Connects with the given timings.
    pub async fn open_with<T>(transport: &T, address: &str, timing: Timing) -> Result<Self>
    where
        T: Transport<Link = L>,
    {
        let (link, events) = transport.connect(address, timing.connect).await?;
        Ok(Self::from_link(link, events, timing))
    }

    /// Wraps an already open link.
    pub fn from_link(link: L, events: LinkEvents, timing: Timing) -> Self {
        Self {
            core: Arc::new(Core::start(link, events, timing)),
        }
    }

    /// Sends the session key (`APP&SK&<key>`) and reports what the device made of it.
    ///
    /// After a hardware reset the device takes the first key it is sent; this is how
    /// pairing works. It then drops the connection about a second later.
    pub async fn login(self, key: &SessionKey) -> Result<LoginOutcome<L>> {
        let answer = self
            .core
            .request(
                &Command::SessionKey(key.clone()),
                self.core.timing.reply,
                |m| match m {
                    Message::KeyAccepted => Some(true),
                    Message::KeyRejected => Some(false),
                    _ => None,
                },
            )
            .await?;
        Ok(match answer {
            Some(true) => LoginOutcome::Accepted(Pocket { core: self.core }),
            Some(false) => {
                self.core.close().await;
                LoginOutcome::Rejected
            }
            None if !self.core.is_connected() => return Err(Error::Disconnected),
            None => LoginOutcome::NoAnswer(self),
        })
    }

    /// Authenticates with `key`; a refusal or no answer is an error.
    pub async fn authenticate(self, key: &SessionKey) -> Result<Pocket<L>> {
        match self.login(key).await? {
            LoginOutcome::Accepted(pocket) => Ok(pocket),
            LoginOutcome::Rejected => Err(Error::KeyRejected),
            LoginOutcome::NoAnswer(connection) => {
                connection.close().await;
                Err(Error::NoReply {
                    command: "APP&SK&****".into(),
                })
            }
        }
    }

    /// Disconnects.
    pub async fn close(self) {
        self.core.close().await;
    }
}

/// Everything the device reports about itself; a field is `None` when it did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStatus {
    /// Battery, percent.
    pub battery: Option<u8>,
    /// Firmware version.
    pub firmware: Option<Firmware>,
    /// Storage.
    pub storage: Option<Storage>,
    /// What it is doing.
    pub state: Option<DeviceState>,
}

/// What became of a deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// A complete listing of its date no longer has it.
    Deleted,
    /// A complete listing of its date still has it.
    StillListed,
    /// No complete listing came back, so it is unknown. `APP&D` is answered by a bare
    /// `MCU&D` without a status, so the listing is the only confirmation.
    Unconfirmed,
}

/// An authenticated session with a Pocket.
///
/// Handles are cheap to clone and share one connection; it closes when the last handle
/// is dropped or [`close`](Self::close)d.
#[derive(Debug)]
pub struct Pocket<L: Link> {
    pub(crate) core: Arc<Core<L>>,
}

impl<L: Link> Clone for Pocket<L> {
    fn clone(&self) -> Self {
        Self {
            core: Arc::clone(&self.core),
        }
    }
}

impl<L: Link> Pocket<L> {
    /// Connects to `address` and authenticates with `key`.
    pub async fn connect<T>(transport: &T, address: &str, key: &SessionKey) -> Result<Self>
    where
        T: Transport<Link = L>,
    {
        Connection::open(transport, address)
            .await?
            .authenticate(key)
            .await
    }

    /// Like [`connect`](Self::connect), with the given timings.
    pub async fn connect_with<T>(
        transport: &T,
        address: &str,
        key: &SessionKey,
        timing: Timing,
    ) -> Result<Self>
    where
        T: Transport<Link = L>,
    {
        Connection::open_with(transport, address, timing)
            .await?
            .authenticate(key)
            .await
    }

    /// True until the connection drops or is closed.
    pub fn is_connected(&self) -> bool {
        self.core.is_connected()
    }

    /// The timings this session uses.
    pub fn timing(&self) -> &Timing {
        &self.core.timing
    }

    /// Disconnects (for every handle of this session).
    pub async fn close(self) {
        self.core.close().await;
    }

    /// A position in the stream of received messages, to read [`events`](Self::events)
    /// from.
    pub fn mark(&self) -> Mark {
        self.core.mark()
    }

    /// Battery percentage.
    pub async fn battery(&self) -> Result<u8> {
        self.core
            .query(&Command::Battery, |m| match m {
                Message::Battery(n) => Some(*n),
                _ => None,
            })
            .await
    }

    /// Firmware version.
    pub async fn firmware(&self) -> Result<Firmware> {
        self.core
            .query(&Command::Firmware, |m| match m {
                Message::Firmware(v) => Some(Firmware::new(v.as_str())),
                _ => None,
            })
            .await
    }

    /// The WiFi module's firmware version, e.g. `V9`.
    pub async fn wifi_firmware(&self) -> Result<String> {
        self.core
            .query(&Command::WifiFirmware, |m| match m {
                Message::WifiFirmware(v) => Some(v.clone()),
                _ => None,
            })
            .await
    }

    /// Free and total storage.
    pub async fn storage(&self) -> Result<Storage> {
        self.core
            .query(&Command::Space, |m| match m {
                Message::Space { free_mb, total_mb } => Some(Storage {
                    free_mb: *free_mb,
                    total_mb: *total_mb,
                }),
                _ => None,
            })
            .await
    }

    /// What the device is doing.
    pub async fn state(&self) -> Result<DeviceState> {
        self.core
            .query(&Command::State, |m| match m {
                Message::State(n) => Some(DeviceState::from(*n)),
                _ => None,
            })
            .await
    }

    /// The device's MAC address, as 12 hex digits.
    pub async fn mac(&self) -> Result<String> {
        self.core
            .query(&Command::Mac, |m| match m {
                Message::Mac(v) => Some(v.clone()),
                _ => None,
            })
            .await
    }

    /// Battery, firmware, storage and state, asking each in turn. A query the device does
    /// not answer leaves its field `None`; a lost connection is an error.
    pub async fn status(&self) -> Result<DeviceStatus> {
        fn optional<T>(result: Result<T>) -> Result<Option<T>> {
            match result {
                Ok(value) => Ok(Some(value)),
                Err(Error::NoReply { .. }) => Ok(None),
                Err(error) => Err(error),
            }
        }
        Ok(DeviceStatus {
            battery: optional(self.battery().await)?,
            firmware: optional(self.firmware().await)?,
            storage: optional(self.storage().await)?,
            state: optional(self.state().await)?,
        })
    }

    /// Sets the device clock to `when`, sent in UTC as the vendor app does. Recordings
    /// are named after this clock, so sending local time would leave names in whichever
    /// zone was set last.
    pub async fn set_time(&self, when: Timestamp) -> Result<()> {
        self.core
            .query(&Command::SetTime(when), |m| {
                matches!(m, Message::TimeSet).then_some(())
            })
            .await
    }

    /// Whether the device exposes its storage as a USB drive; `None` if it did not say.
    pub async fn usb(&self) -> Result<Option<bool>> {
        self.usb_reply(Command::GetUsb).await
    }

    /// Switches USB mass storage, returning the state the device then reports (`None`
    /// if its reply carried none; ask [`usb`](Self::usb) then).
    pub async fn set_usb(&self, enabled: bool) -> Result<Option<bool>> {
        self.usb_reply(Command::SetUsb(enabled)).await
    }

    async fn usb_reply(&self, command: Command) -> Result<Option<bool>> {
        self.core
            .request(&command, self.core.timing.reply, |m| match m {
                Message::Usb(on) => Some(*on),
                _ => None,
            })
            .await
    }

    /// The dates that have recordings. Dates with unsafe names are left out.
    pub async fn list_dates(&self) -> Result<Vec<RecordingDate>> {
        Ok(self.ask_dates().await?.0)
    }

    /// The dates, and whether the answer was complete.
    async fn ask_dates(&self) -> Result<(Vec<RecordingDate>, bool)> {
        let mut dates = DatesBuilder::default();
        let timing = &self.core.timing;
        let complete = self
            .core
            .collect(
                &Command::ListDates,
                timing.listing_quiet,
                timing.listing,
                |m| dates.accept(m),
            )
            .await?;
        Ok((dates.finish(), complete))
    }

    /// One answer to `LIST&<date>`, complete or not.
    pub async fn list(&self, date: &RecordingDate) -> Result<Listing> {
        let mut listing = ListingBuilder::new(date.clone());
        let timing = &self.core.timing;
        self.core
            .collect(
                &Command::List(date.clone()),
                timing.listing_quiet,
                timing.listing,
                |m| listing.accept(m),
            )
            .await?;
        Ok(listing.finish())
    }

    /// The recordings of `date` from a complete listing, asking up to `tries` times; `None`
    /// if no complete listing came back.
    pub async fn list_complete(
        &self,
        date: &RecordingDate,
        tries: u32,
    ) -> Result<Option<Vec<Recording>>> {
        for attempt in 0..tries {
            if attempt > 0 {
                // Let a late answer to the last ask arrive before the next one starts.
                tokio::time::sleep(self.core.timing.listing_retry_pause).await;
            }
            let listing = self.list(date).await?;
            if listing.complete {
                return Ok(Some(listing.recordings));
            }
            tracing::debug!(%date, attempt, "incomplete listing");
        }
        Ok(None)
    }

    /// Every recording on the device, oldest first, whatever order the device lists them in.
    ///
    /// A listing that stops short is asked for once more. If that does too, the fuller of
    /// the two counts, with a warning in the log.
    pub async fn recordings(&self) -> Result<Vec<Recording>> {
        let (mut dates, complete) = self.ask_dates().await?;
        if !complete {
            tokio::time::sleep(self.core.timing.listing_retry_pause).await;
            let (again, complete) = self.ask_dates().await?;
            if !complete {
                tracing::warn!("the list of dates did not finish; recordings may be missing");
            }
            if complete || again.len() > dates.len() {
                dates = again;
            }
        }
        let mut all = Vec::new();
        for (i, date) in dates.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(self.core.timing.between_dates).await;
            }
            let mut listing = self.list(date).await?;
            if !listing.complete {
                tokio::time::sleep(self.core.timing.listing_retry_pause).await;
                let again = self.list(date).await?;
                if !again.complete {
                    tracing::warn!(%date, "the listing did not finish; recordings may be missing");
                }
                if again.complete || again.recordings.len() > listing.recordings.len() {
                    listing = again;
                }
            }
            all.extend(listing.recordings);
        }
        sort_chronologically(&mut all);
        Ok(all)
    }

    /// Deletes a recording, confirming it by listing its date again. Cannot be undone.
    pub async fn delete(&self, recording: &Recording) -> Result<DeleteOutcome> {
        Ok(self.delete_and_list(recording).await?.0)
    }

    /// [`delete`](Self::delete), plus the complete listing of the date it was checked
    /// against, for a caller deleting several on one date.
    pub async fn delete_and_list(
        &self,
        recording: &Recording,
    ) -> Result<(DeleteOutcome, Option<Vec<Recording>>)> {
        let command = Command::Delete(recording.id.clone());
        self.core
            .request(&command, self.core.timing.reply, |m| {
                matches!(m, Message::Deleted).then_some(())
            })
            .await?;
        let Some(remaining) = self.list_complete(recording.date(), 2).await? else {
            return Ok((DeleteOutcome::Unconfirmed, None));
        };
        let outcome = if remaining.iter().any(|r| r.id == recording.id) {
            DeleteOutcome::StillListed
        } else {
            DeleteOutcome::Deleted
        };
        Ok((outcome, Some(remaining)))
    }
}

#[cfg(test)]
mod tests;
