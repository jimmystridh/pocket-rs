//! One real connection to the device, shared as any number of virtual ones.
//!
//! The device takes one connection at a time, so the [`Hub`] holds it and hands out
//! [`VirtualLink`]s through its [`HubTransport`]. Everything the device sends goes to
//! every virtual connection. Writes take turns: a virtual connection holds the device
//! from its first write until it disconnects, so a listing or a transfer never
//! interleaves with another client's; a [`TurnMode::PerWrite`] connection, the agent's
//! own monitor, takes the turn for one write at a time.
//!
//! The hub sends the session key itself when it connects. A virtual connection's key is
//! answered by the hub (`MCU&SK&OK` if it matches, followed by `MCU&RT&…` if a recording
//! is under way, as the device would) and never reaches the device.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{OwnedMutexGuard, mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::error::{Error, LinkError, Result};
use crate::link::{Link, LinkEvent, LinkEvents, Transport};
use crate::protocol::{Command, Message, split_messages};
use crate::types::{Advertisement, SessionKey, same_address};

/// `MCU&STE&2`: a recording is paused. A client that connects meanwhile is told of the
/// recording as if it ran, and of the pause only when it asks.
const PAUSED: i64 = 2;

/// How a virtual connection takes its turn with the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnMode {
    /// From the first write until it disconnects.
    Span,
    /// For each write alone.
    PerWrite,
}

/// A recording the hub knows to be under way, to tell connections that arrive later.
#[derive(Debug, Clone)]
struct Running {
    name: String,
    /// Seconds recorded before `since`.
    seconds: u32,
    /// When it last started or resumed; `None` while paused.
    since: Option<Instant>,
}

impl Running {
    fn seconds_now(&self) -> u32 {
        let running = self.since.map_or(0, |since| {
            Instant::now().saturating_duration_since(since).as_secs()
        });
        self.seconds
            .saturating_add(u32::try_from(running).unwrap_or(u32::MAX))
    }
}

#[derive(Debug)]
struct Up<L> {
    link: Arc<L>,
    /// Counts connections, so a virtual link of an earlier one is never used on a later.
    generation: u64,
    advertisement: Advertisement,
}

/// Which device the hub connects to, and the key it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    /// The device's address.
    pub address: String,
    /// Its session key.
    pub key: SessionKey,
}

#[derive(Debug)]
struct State<L> {
    credentials: Credentials,
    up: Option<Up<L>>,
    /// The latest connection that ended.
    ended: Option<u64>,
    subscribers: Vec<(u64, mpsc::UnboundedSender<LinkEvent>)>,
    next_id: u64,
    generation: u64,
    running: Option<Running>,
    key_answer: Option<oneshot::Sender<bool>>,
}

/// A connection being authenticated, disconnected if that is given up on: the device
/// takes one connection at a time.
struct Unshared<L: Link>(Option<Arc<L>>);

impl<L: Link> Unshared<L> {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl<L: Link> Drop for Unshared<L> {
    fn drop(&mut self) {
        if let Some(link) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = link.disconnect().await;
            });
        }
    }
}

/// The shared connection.
#[derive(Debug)]
pub struct Hub<L: Link> {
    state: Mutex<State<L>>,
    turn: Arc<tokio::sync::Mutex<()>>,
    /// Bumped whenever the connection comes up or goes.
    changed: watch::Sender<u64>,
}

impl<L: Link> Hub<L> {
    /// A hub for the device at `address`, which accepts `key`.
    pub fn new(address: impl Into<String>, key: SessionKey) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                credentials: Credentials {
                    address: address.into(),
                    key,
                },
                up: None,
                ended: None,
                subscribers: Vec::new(),
                next_id: 0,
                generation: 0,
                running: None,
                key_answer: None,
            }),
            turn: Arc::new(tokio::sync::Mutex::new(())),
            changed: watch::Sender::new(0),
        })
    }

    fn state(&self) -> MutexGuard<'_, State<L>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The device and its key.
    pub fn credentials(&self) -> Credentials {
        self.state().credentials.clone()
    }

    /// Changes the device or its key, from the next connection on.
    pub fn set_credentials(&self, credentials: Credentials) {
        self.state().credentials = credentials;
    }

    /// Whether the device is connected and authenticated.
    pub fn is_up(&self) -> bool {
        self.state().up.is_some()
    }

    /// Takes over a fresh connection: authenticates it, subscribes to audio for good,
    /// and shares it. A refused key is [`Error::KeyRejected`].
    pub async fn attach(
        self: &Arc<Self>,
        link: L,
        events: LinkEvents,
        advertisement: Advertisement,
        reply_timeout: Duration,
    ) -> Result<()> {
        let link = Arc::new(link);
        let unshared = Unshared(Some(Arc::clone(&link)));
        let key = self.credentials().key;
        let (answer_tx, answer_rx) = oneshot::channel();
        let generation = {
            let mut state = self.state();
            state.generation += 1;
            state.key_answer = Some(answer_tx);
            state.running = None;
            state.generation
        };
        tokio::spawn(Arc::clone(self).pump(events, generation));
        let login = async {
            link.write_command(&Command::SessionKey(key).encode())
                .await?;
            match tokio::time::timeout(reply_timeout, answer_rx).await {
                Ok(Ok(true)) => Ok(()),
                Ok(Ok(false)) => Err(Error::KeyRejected),
                Ok(Err(_)) => Err(Error::Disconnected),
                Err(_) => Err(Error::NoReply {
                    command: "APP&SK&****".into(),
                }),
            }
        };
        let subscribed = async {
            login.await?;
            link.set_audio_subscription(true).await.map_err(Error::from)
        };
        let subscribed = subscribed.await;
        unshared.disarm();
        if let Err(error) = subscribed {
            let _ = link.disconnect().await;
            self.state().key_answer = None;
            return Err(error);
        }
        let mut state = self.state();
        if state.generation != generation || state.ended == Some(generation) {
            return Err(Error::Disconnected);
        }
        state.up = Some(Up {
            link,
            generation,
            advertisement,
        });
        drop(state);
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }

    /// Hands every event of the real connection to every virtual one.
    async fn pump(self: Arc<Self>, mut events: LinkEvents, generation: u64) {
        while let Some(event) = events.recv().await {
            let last = event == LinkEvent::Disconnected;
            if let LinkEvent::Reply(bytes) = &event {
                self.track(bytes);
            }
            self.forward(&event, generation);
            if last {
                break;
            }
        }
        self.lost(generation);
    }

    fn track(&self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let mut state = self.state();
        for part in split_messages(&text) {
            match Message::parse(part) {
                Message::KeyAccepted => {
                    if let Some(answer) = state.key_answer.take() {
                        let _ = answer.send(true);
                    }
                }
                Message::KeyRejected => {
                    if let Some(answer) = state.key_answer.take() {
                        let _ = answer.send(false);
                    }
                }
                Message::RecordingStarted(name) => {
                    state.running = Some(Running {
                        name,
                        seconds: 0,
                        since: Some(Instant::now()),
                    });
                }
                Message::RecordingInProgress { name, elapsed_s } => {
                    state.running = Some(Running {
                        name,
                        seconds: elapsed_s,
                        since: Some(Instant::now()),
                    });
                }
                Message::RecordingPaused | Message::State(PAUSED) => {
                    if let Some(running) = &mut state.running {
                        running.seconds = running.seconds_now();
                        running.since = None;
                    }
                }
                Message::RecordingResumed => {
                    if let Some(running) = &mut state.running {
                        running.since = Some(Instant::now());
                    }
                }
                Message::RecordingStopped | Message::State(0) => state.running = None,
                _ => {}
            }
        }
    }

    fn forward(&self, event: &LinkEvent, generation: u64) {
        let mut state = self.state();
        if state.generation != generation {
            return;
        }
        state
            .subscribers
            .retain(|(_, sender)| sender.send(event.clone()).is_ok());
    }

    fn lost(&self, generation: u64) {
        let mut state = self.state();
        if state.generation != generation {
            return;
        }
        state.ended = Some(generation);
        if state.up.take().is_some() {
            tracing::info!("the Pocket disconnected");
        }
        state.key_answer = None;
        for (_, sender) in state.subscribers.drain(..) {
            let _ = sender.send(LinkEvent::Disconnected);
        }
        drop(state);
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Drops the real connection, ending every virtual one.
    pub async fn detach(&self) {
        let (up, generation) = {
            let state = self.state();
            (
                state.up.as_ref().map(|up| Arc::clone(&up.link)),
                state.generation,
            )
        };
        if let Some(link) = up {
            let _ = link.disconnect().await;
        }
        self.lost(generation);
    }

    /// Waits until the device is up, at most `timeout`.
    pub async fn wait_up(&self, timeout: Duration) -> bool {
        let mut changed = self.changed.subscribe();
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_up() {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed.changed())
                .await
                .is_err()
            {
                return self.is_up();
            }
        }
    }

    /// A watch that changes whenever the connection comes up or goes.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// A new virtual connection, if the device is up.
    pub fn open(self: &Arc<Self>, mode: TurnMode) -> Option<(VirtualLink<L>, LinkEvents)> {
        let mut state = self.state();
        let up = state.up.as_ref()?;
        let (link, generation) = (Arc::clone(&up.link), up.generation);
        state.next_id += 1;
        let id = state.next_id;
        let (sender, receiver) = mpsc::unbounded_channel();
        state.subscribers.push((id, sender.clone()));
        Some((
            VirtualLink {
                hub: Arc::clone(self),
                id,
                link,
                generation,
                mode,
                turn: tokio::sync::Mutex::new(None),
                own: sender,
            },
            receiver,
        ))
    }

    fn close(&self, id: u64) {
        self.state().subscribers.retain(|(other, _)| *other != id);
    }

    fn is_current(&self, generation: u64) -> bool {
        self.state()
            .up
            .as_ref()
            .is_some_and(|up| up.generation == generation)
    }

    fn running(&self) -> Option<Running> {
        self.state().running.clone()
    }

    /// The connected device as it advertised, while it is up.
    pub fn advertisement(&self) -> Option<Advertisement> {
        self.state().up.as_ref().map(|up| up.advertisement.clone())
    }
}

/// One client's view of the shared connection.
#[derive(Debug)]
pub struct VirtualLink<L: Link> {
    hub: Arc<Hub<L>>,
    id: u64,
    link: Arc<L>,
    generation: u64,
    mode: TurnMode,
    turn: tokio::sync::Mutex<Option<OwnedMutexGuard<()>>>,
    /// Where the hub's own answers to this connection go.
    own: mpsc::UnboundedSender<LinkEvent>,
}

impl<L: Link> VirtualLink<L> {
    fn answer(&self, text: &str) {
        let _ = self.own.send(LinkEvent::Reply(text.as_bytes().to_vec()));
    }

    fn login(&self, key: &[u8]) {
        if key == self.hub.credentials().key.expose().as_bytes() {
            self.answer("MCU&SK&OK");
            if let Some(running) = self.hub.running() {
                self.answer(&format!(
                    "MCU&RT&{}&{:05}",
                    running.name,
                    running.seconds_now()
                ));
            }
        } else {
            self.answer("MCU&SK&ERR");
            let _ = self.own.send(LinkEvent::Disconnected);
            self.hub.close(self.id);
        }
    }

    async fn write(&self, payload: &[u8]) -> std::result::Result<(), LinkError> {
        if !self.hub.is_current(self.generation) {
            return Err(LinkError::new("not connected"));
        }
        let written = self.link.write_command(payload).await;
        if let Err(error) = &written
            && self.hub.is_current(self.generation)
        {
            tracing::warn!(%error, "the connection takes no more commands; dropping it");
            self.hub.detach().await;
        }
        written
    }
}

impl<L: Link> Link for VirtualLink<L> {
    /// Takes the device until this disconnects. A [`TurnMode::PerWrite`] connection
    /// takes it for each write instead.
    async fn take_turn(&self) -> std::result::Result<(), LinkError> {
        if self.mode == TurnMode::Span {
            let mut turn = self.turn.lock().await;
            if turn.is_none() {
                *turn = Some(Arc::clone(&self.hub.turn).lock_owned().await);
            }
        }
        if self.hub.is_current(self.generation) {
            Ok(())
        } else {
            Err(LinkError::new("not connected"))
        }
    }

    async fn write_command(&self, payload: &[u8]) -> std::result::Result<(), LinkError> {
        if let Some(key) = payload.strip_prefix(b"APP&SK&") {
            self.login(key);
            return Ok(());
        }
        match self.mode {
            TurnMode::PerWrite => {
                let _turn = self.hub.turn.lock().await;
                self.write(payload).await
            }
            TurnMode::Span => {
                self.take_turn().await?;
                self.write(payload).await
            }
        }
    }

    /// The hub keeps audio subscribed for the live stream, so there is nothing to do.
    async fn set_audio_subscription(
        &self,
        _subscribed: bool,
    ) -> std::result::Result<(), LinkError> {
        if self.hub.is_current(self.generation) {
            Ok(())
        } else {
            Err(LinkError::new("not connected"))
        }
    }

    async fn disconnect(&self) -> std::result::Result<(), LinkError> {
        self.turn.lock().await.take();
        self.hub.close(self.id);
        Ok(())
    }
}

impl<L: Link> Drop for VirtualLink<L> {
    fn drop(&mut self) {
        self.hub.close(self.id);
    }
}

/// Opens virtual connections to the hub's device, as a [`Transport`], so everything
/// built on one works through the hub.
#[derive(Debug)]
pub struct HubTransport<L: Link> {
    hub: Arc<Hub<L>>,
}

impl<L: Link> Clone for HubTransport<L> {
    fn clone(&self) -> Self {
        Self {
            hub: Arc::clone(&self.hub),
        }
    }
}

impl<L: Link> HubTransport<L> {
    /// The transport of `hub`.
    pub fn new(hub: Arc<Hub<L>>) -> Self {
        Self { hub }
    }
}

impl<L: Link> Transport for HubTransport<L> {
    type Link = VirtualLink<L>;

    /// The connected device, the only one the hub sees.
    async fn scan(&self, _duration: Duration) -> Result<Vec<Advertisement>> {
        Ok(self.hub.advertisement().into_iter().collect())
    }

    async fn find(&self, address: &str, timeout: Duration) -> Result<Option<Advertisement>> {
        if !same_address(address, &self.hub.credentials().address) {
            return Ok(None);
        }
        self.hub.wait_up(timeout).await;
        Ok(self.hub.advertisement())
    }

    async fn connect(
        &self,
        address: &str,
        timeout: Duration,
    ) -> Result<(VirtualLink<L>, LinkEvents)> {
        let not_found = || Error::DeviceNotFound {
            address: address.to_owned(),
        };
        if !same_address(address, &self.hub.credentials().address)
            || !self.hub.wait_up(timeout).await
        {
            return Err(not_found());
        }
        self.hub.open(TurnMode::Span).ok_or_else(not_found)
    }
}
