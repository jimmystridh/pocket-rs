//! The agent's connection, served to other processes over a Unix socket.
//!
//! [`serve`] listens; [`SocketTransport`] is the other end, a [`Transport`] whose
//! connections are virtual connections of the agent's, so a `pocket` command runs
//! unchanged while the agent holds the device. [`SocketTransport::request`] asks the
//! agent itself: its status, a sync, to let go.
//!
//! Each message is a frame: its kind (one byte), its length (four bytes, big-endian)
//! and its payload. Device traffic travels as it is; requests and answers as JSON.

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::{AgentHandle, AgentStatus, Lease};
use crate::error::{Error, LinkError, Result};
use crate::link::{Link, LinkEvent, LinkEvents, Transport};
use crate::types::Advertisement;

const CONNECT: u8 = 0x01;
const WRITE: u8 = 0x02;
const END: u8 = 0x03;
const REQUEST: u8 = 0x04;
const CONNECTED: u8 = 0x81;
const REPLY: u8 = 0x82;
const AUDIO: u8 = 0x83;
const DISCONNECTED: u8 = 0x84;
const ACK: u8 = 0x85;
const ANSWER: u8 = 0x86;

/// Frames larger than this are refused.
const MAX_FRAME: usize = 1 << 20;

/// Something to ask the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Request {
    /// What it knows.
    Status,
    /// The device, if it is connected (or becomes so within `timeout_ms`).
    Find {
        /// Its address.
        address: String,
        /// How long to wait for it.
        timeout_ms: u64,
    },
    /// Download what is new now.
    SyncNow,
    /// Let go of the device until [`Request::Reconnect`].
    Release,
    /// Look for the device now.
    Reconnect,
    /// Let go of the device until this connection closes.
    Lease,
    /// Delete downloaded recordings from the device, or not.
    DeleteAfter(bool),
    /// The device as it advertised, if it is connected.
    Scan,
    /// Wait until this connection has the device to itself, which it keeps until it ends.
    Turn,
}

/// The agent's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Answer {
    /// Its status.
    Status(Box<AgentStatus>),
    /// The device, if found.
    Found(Option<Advertisement>),
    /// Done.
    Done,
    /// It could not.
    Failed(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct Connect {
    address: String,
    timeout_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Outcome {
    error: Option<String>,
}

async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0; 5];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("a frame of {len} bytes"),
        ));
    }
    let mut payload = vec![0; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some((header[0], payload)))
}

async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    kind: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(kind);
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(payload);
    writer.write_all(&frame).await
}

fn json<T: Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

fn socket_error(what: &str, path: &Path, error: std::io::Error) -> Error {
    Error::io(
        format!("could not {what} the agent's socket {}", path.display()),
        error,
    )
}

/// Serves `handle`'s agent at `path` until dropped. Fails only if it cannot listen there.
///
/// A socket left by an agent that is gone, or that no longer answers, is replaced; one
/// that still answers is [`Error::Locked`]. The socket is readable by this user only.
pub async fn serve<L: Link>(handle: AgentHandle<L>, path: &Path) -> Result<()> {
    if path.exists() {
        let answers = tokio::time::timeout(LIVE_PROBE, SocketTransport::probe(path)).await;
        if matches!(answers, Ok(Some(_))) {
            return Err(Error::Locked {
                holder: format!("an agent at {}", path.display()),
            });
        }
        std::fs::remove_file(path).map_err(|e| socket_error("replace", path, e))?;
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| socket_error("make the folder of", path, e))?;
    }
    let listener = listen(path)?;
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // Such as too many open files: it passes.
                tracing::warn!(%error, "accepting an agent client failed");
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            }
        };
        let handle = handle.clone();
        tokio::spawn(async move {
            if let Err(error) = client(handle, stream).await {
                tracing::debug!(%error, "an agent client failed");
            }
        });
    }
}

/// Listens at `path`, which appears there only once it is readable by this user alone.
fn listen(path: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    // Short, as the path of a Unix socket has to be.
    let unprotected = path.with_file_name(format!(".{}", std::process::id()));
    let _ = std::fs::remove_file(&unprotected);
    let listener =
        UnixListener::bind(&unprotected).map_err(|e| socket_error("open", &unprotected, e))?;
    std::fs::set_permissions(&unprotected, std::fs::Permissions::from_mode(0o600))
        .and_then(|()| std::fs::rename(&unprotected, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&unprotected);
            socket_error("protect", path, e)
        })?;
    Ok(listener)
}

/// The wait after a failure to accept a client.
const ACCEPT_RETRY: Duration = Duration::from_millis(200);

/// How long an agent already at the socket has to answer before it counts as gone.
const LIVE_PROBE: Duration = Duration::from_secs(1);

/// How long a client may leave the device's traffic unread, e.g. suspended with Ctrl-Z,
/// before it is let go: it could be holding the device from everyone else.
const UNREAD_LIMIT: Duration = Duration::from_secs(30);

type Writer = Arc<tokio::sync::Mutex<OwnedWriteHalf>>;

/// A client's virtual connection, and the task that sends it the device's traffic.
struct Shared<L: Link> {
    link: super::hub::VirtualLink<L>,
    forward: JoinHandle<()>,
}

/// What a client sends. A task of its own reads it, so that a client that leaves while
/// it waits for the device is noticed.
struct Frames {
    receiver: mpsc::Receiver<(u8, Vec<u8>)>,
    /// Read while waiting for something else.
    early: Option<(u8, Vec<u8>)>,
}

impl Frames {
    fn read(mut reader: OwnedReadHalf) -> Self {
        let (sender, receiver) = mpsc::channel(16);
        tokio::spawn(async move {
            loop {
                match read_frame(&mut reader).await {
                    Ok(Some(frame)) => {
                        if sender.send(frame).await.is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(error) => {
                        tracing::debug!(%error, "reading from an agent client failed");
                        return;
                    }
                }
            }
        });
        Self {
            receiver,
            early: None,
        }
    }

    async fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        match self.early.take() {
            Some(frame) => Some(frame),
            None => self.receiver.recv().await,
        }
    }

    /// The outcome of `work`, or `None` if the client ends its connection first.
    async fn unless_ended<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(work);
        if self.early.is_none() {
            tokio::select! {
                biased;
                done = &mut work => return Some(done),
                frame = self.receiver.recv() => match frame {
                    None | Some((END, _)) => return None,
                    other => self.early = other,
                },
            }
        }
        Some(work.await)
    }
}

/// One process talking to the agent.
async fn client<L: Link>(handle: AgentHandle<L>, stream: UnixStream) -> std::io::Result<()> {
    let (reader, writer) = stream.into_split();
    let writer: Writer = Arc::new(tokio::sync::Mutex::new(writer));
    let mut frames = Frames::read(reader);
    let mut shared: Option<Shared<L>> = None;
    let result = serve_client(&handle, &mut frames, &writer, &mut shared).await;
    if let Some(shared) = shared {
        shared.end().await;
    }
    result
}

impl<L: Link> Shared<L> {
    async fn end(self) {
        let _ = self.link.disconnect().await;
        self.forward.abort();
    }
}

async fn serve_client<L: Link>(
    handle: &AgentHandle<L>,
    frames: &mut Frames,
    writer: &Writer,
    shared: &mut Option<Shared<L>>,
) -> std::io::Result<()> {
    let mut _lease: Option<Lease> = None;
    loop {
        let frame = tokio::select! {
            frame = frames.next() => frame,
            // Nothing more can reach the client.
            _ = async { (&mut shared.as_mut().expect("guarded").forward).await }, if shared.is_some() => {
                return Ok(());
            }
        };
        let Some((kind, payload)) = frame else {
            return Ok(());
        };
        match kind {
            CONNECT => {
                let error = match open(handle, &payload, writer).await {
                    Ok(opened) => {
                        *shared = Some(opened);
                        None
                    }
                    Err(error) => Some(error),
                };
                reply(writer, CONNECTED, &Outcome { error }).await?;
            }
            WRITE => {
                let error = match shared {
                    Some(Shared { link, .. }) => {
                        // The wait can be long, and a client that left in it must not
                        // have its command carried out.
                        let turn = async {
                            if payload.starts_with(b"APP&SK&") {
                                Ok(())
                            } else {
                                link.take_turn().await
                            }
                        };
                        match frames.unless_ended(turn).await {
                            None => return Ok(()),
                            Some(Err(error)) => Some(error.to_string()),
                            Some(Ok(())) => link
                                .write_command(&payload)
                                .await
                                .err()
                                .map(|e| e.to_string()),
                        }
                    }
                    None => Some("not connected".to_owned()),
                };
                reply(writer, ACK, &Outcome { error }).await?;
            }
            END => {
                if let Some(shared) = shared.take() {
                    shared.end().await;
                }
            }
            REQUEST => {
                let answer = match serde_json::from_slice::<Request>(&payload) {
                    Ok(Request::Lease) => {
                        _lease = Some(handle.lease());
                        Answer::Done
                    }
                    Ok(Request::Turn) => match shared {
                        Some(Shared { link, .. }) => {
                            match frames.unless_ended(link.take_turn()).await {
                                None => return Ok(()),
                                Some(Ok(())) => Answer::Done,
                                Some(Err(error)) => Answer::Failed(error.to_string()),
                            }
                        }
                        None => Answer::Failed("not connected".into()),
                    },
                    Ok(request) => answer(handle, request).await,
                    Err(error) => Answer::Failed(error.to_string()),
                };
                reply(writer, ANSWER, &answer).await?;
            }
            other => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("an unknown frame kind {other:#04x}"),
                ));
            }
        }
    }
}

async fn reply(writer: &Writer, kind: u8, value: &impl Serialize) -> std::io::Result<()> {
    tokio::time::timeout(UNREAD_LIMIT, async {
        write_frame(&mut *writer.lock().await, kind, &json(value)).await
    })
    .await?
}

async fn open<L: Link>(
    handle: &AgentHandle<L>,
    payload: &[u8],
    writer: &Writer,
) -> std::result::Result<Shared<L>, String> {
    let connect: Connect = serde_json::from_slice(payload).map_err(|e| e.to_string())?;
    let (link, events) = handle
        .transport()
        .connect(&connect.address, Duration::from_millis(connect.timeout_ms))
        .await
        .map_err(|e| e.to_string())?;
    Ok(Shared {
        link,
        forward: tokio::spawn(forward(events, Arc::clone(writer))),
    })
}

async fn answer<L: Link>(handle: &AgentHandle<L>, request: Request) -> Answer {
    match request {
        Request::Status => Answer::Status(Box::new(handle.status().borrow().clone())),
        Request::Find {
            address,
            timeout_ms,
        } => match handle
            .transport()
            .find(&address, Duration::from_millis(timeout_ms))
            .await
        {
            Ok(found) => Answer::Found(found),
            Err(error) => Answer::Failed(error.to_string()),
        },
        Request::SyncNow => {
            handle.sync_now();
            Answer::Done
        }
        Request::Release => {
            handle.release();
            Answer::Done
        }
        Request::Reconnect => {
            handle.reconnect();
            Answer::Done
        }
        Request::DeleteAfter(on) => {
            handle.set_delete_after(on);
            Answer::Done
        }
        Request::Scan => match handle.transport().scan(Duration::ZERO).await {
            Ok(found) => Answer::Found(found.into_iter().next()),
            Err(error) => Answer::Failed(error.to_string()),
        },
        Request::Lease | Request::Turn => {
            Answer::Failed("this needs a connection of its own".into())
        }
    }
}

/// Sends the device's traffic to the client.
async fn forward(mut events: LinkEvents, writer: Writer) {
    while let Some(event) = events.recv().await {
        let (kind, payload) = match &event {
            LinkEvent::Reply(bytes) => (REPLY, bytes.as_slice()),
            LinkEvent::Audio(bytes) => (AUDIO, bytes.as_slice()),
            LinkEvent::Disconnected => (DISCONNECTED, &[][..]),
        };
        let sent = tokio::time::timeout(UNREAD_LIMIT, async {
            write_frame(&mut *writer.lock().await, kind, payload).await
        })
        .await;
        if !matches!(sent, Ok(Ok(()))) || event == LinkEvent::Disconnected {
            return;
        }
    }
}

/// The agent at a socket, as a transport and as something to ask.
#[derive(Debug, Clone)]
pub struct SocketTransport {
    path: PathBuf,
}

impl SocketTransport {
    /// The agent at `path`, whether or not one is there.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The agent at `path`, if one answers.
    pub async fn probe(path: impl Into<PathBuf>) -> Option<Self> {
        let transport = Self::new(path);
        match transport.request(Request::Status).await {
            Ok(Answer::Status(_)) => Some(transport),
            _ => None,
        }
    }

    /// Where it listens.
    pub fn path(&self) -> &Path {
        &self.path
    }

    async fn open(&self) -> Result<UnixStream> {
        UnixStream::connect(&self.path)
            .await
            .map_err(|e| socket_error("connect to", &self.path, e))
    }

    /// Asks the agent something.
    pub async fn request(&self, request: Request) -> Result<Answer> {
        let mut stream = self.open().await?;
        Self::ask(&mut stream, &request, &self.path).await
    }

    async fn ask(stream: &mut UnixStream, request: &Request, path: &Path) -> Result<Answer> {
        write_frame(stream, REQUEST, &json(request))
            .await
            .map_err(|e| socket_error("write to", path, e))?;
        loop {
            match read_frame(stream)
                .await
                .map_err(|e| socket_error("read from", path, e))?
            {
                Some((ANSWER, payload)) => {
                    return serde_json::from_slice(&payload).map_err(|e| Error::Invalid {
                        what: "answer from the agent",
                        value: e.to_string(),
                    });
                }
                Some(_) => {}
                None => return Err(Error::Disconnected),
            }
        }
    }

    /// Asks the agent to let go of the device until the returned lease is dropped.
    pub async fn lease(&self) -> Result<SocketLease> {
        let mut stream = self.open().await?;
        match Self::ask(&mut stream, &Request::Lease, &self.path).await? {
            Answer::Done => Ok(SocketLease { _stream: stream }),
            other => Err(Error::Invalid {
                what: "answer to a lease",
                value: format!("{other:?}"),
            }),
        }
    }
}

/// Keeps the agent away from the device while held.
#[derive(Debug)]
pub struct SocketLease {
    _stream: UnixStream,
}

impl Transport for SocketTransport {
    type Link = SocketLink;

    /// The agent's device, if it is connected: the only one it sees.
    async fn scan(&self, _duration: Duration) -> Result<Vec<Advertisement>> {
        match self.request(Request::Scan).await? {
            Answer::Found(found) => Ok(found.into_iter().collect()),
            Answer::Failed(error) => Err(Error::Link(LinkError::new(error))),
            other => Err(Error::Invalid {
                what: "answer to a scan",
                value: format!("{other:?}"),
            }),
        }
    }

    async fn find(&self, address: &str, timeout: Duration) -> Result<Option<Advertisement>> {
        let request = Request::Find {
            address: address.to_owned(),
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        };
        match self.request(request).await? {
            Answer::Found(found) => Ok(found),
            Answer::Failed(error) => Err(Error::Link(LinkError::new(error))),
            other => Err(Error::Invalid {
                what: "answer to a find",
                value: format!("{other:?}"),
            }),
        }
    }

    async fn connect(&self, address: &str, timeout: Duration) -> Result<(SocketLink, LinkEvents)> {
        let stream = self.open().await?;
        let (mut reader, mut writer) = stream.into_split();
        let connect = Connect {
            address: address.to_owned(),
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        };
        write_frame(&mut writer, CONNECT, &json(&connect))
            .await
            .map_err(|e| socket_error("write to", &self.path, e))?;
        let outcome = match read_frame(&mut reader)
            .await
            .map_err(|e| socket_error("read from", &self.path, e))?
        {
            Some((CONNECTED, payload)) => serde_json::from_slice::<Outcome>(&payload).ok(),
            _ => None,
        };
        match outcome {
            Some(Outcome { error: None }) => {}
            Some(Outcome { error: Some(_) }) => {
                return Err(Error::DeviceNotFound {
                    address: address.to_owned(),
                });
            }
            None => return Err(Error::Disconnected),
        }
        let (events, receiver) = mpsc::unbounded_channel();
        let waiting = Waiting::default();
        let reading = tokio::spawn(read_events(reader, events, waiting.clone()));
        Ok((
            SocketLink {
                writer: tokio::sync::Mutex::new(writer),
                waiting,
                reading,
            },
            receiver,
        ))
    }
}

/// Those waiting for the agent to answer a frame, in the order the frames were sent,
/// which is the order it answers in. `None` once it cannot answer any more.
#[derive(Debug, Clone)]
struct Waiting(Arc<Mutex<Option<Queue>>>);

type Queue = VecDeque<oneshot::Sender<Vec<u8>>>;

impl Default for Waiting {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Some(VecDeque::new()))))
    }
}

impl Waiting {
    fn queue(&self) -> std::sync::MutexGuard<'_, Option<Queue>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn join(&self) -> std::result::Result<oneshot::Receiver<Vec<u8>>, LinkError> {
        let (sender, receiver) = oneshot::channel();
        self.queue()
            .as_mut()
            .ok_or_else(|| LinkError::new(GONE))?
            .push_back(sender);
        Ok(receiver)
    }

    fn answer(&self, payload: Vec<u8>) {
        if let Some(sender) = self.queue().as_mut().and_then(VecDeque::pop_front) {
            let _ = sender.send(payload);
        }
    }

    fn end(&self) {
        self.queue().take();
    }
}

const GONE: &str = "the agent went away";

async fn read_events(
    mut reader: OwnedReadHalf,
    events: mpsc::UnboundedSender<LinkEvent>,
    waiting: Waiting,
) {
    loop {
        let event = match read_frame(&mut reader).await {
            Ok(Some((REPLY, payload))) => LinkEvent::Reply(payload),
            Ok(Some((AUDIO, payload))) => LinkEvent::Audio(payload),
            Ok(Some((ACK | ANSWER, payload))) => {
                waiting.answer(payload);
                continue;
            }
            Ok(Some((DISCONNECTED, _)) | None) | Err(_) => LinkEvent::Disconnected,
            Ok(Some(_)) => continue,
        };
        let last = event == LinkEvent::Disconnected;
        if events.send(event).is_err() || last {
            break;
        }
    }
    waiting.end();
}

/// A connection through the agent.
#[derive(Debug)]
pub struct SocketLink {
    writer: tokio::sync::Mutex<OwnedWriteHalf>,
    waiting: Waiting,
    reading: JoinHandle<()>,
}

impl SocketLink {
    /// Sends a frame and waits for the agent to answer it.
    async fn ask(&self, kind: u8, payload: &[u8]) -> std::result::Result<Vec<u8>, LinkError> {
        let answer = {
            let mut writer = self.writer.lock().await;
            let answer = self.waiting.join()?;
            write_frame(&mut *writer, kind, payload)
                .await
                .map_err(|e| LinkError::with_source("writing to the agent", e))?;
            answer
        };
        answer.await.map_err(|_| LinkError::new(GONE))
    }
}

impl Link for SocketLink {
    async fn take_turn(&self) -> std::result::Result<(), LinkError> {
        let answer = self.ask(REQUEST, &json(&Request::Turn)).await?;
        // An agent from before this request refuses it, and waits when written to instead.
        if let Ok(Answer::Failed(reason)) = serde_json::from_slice(&answer) {
            tracing::debug!(reason, "the agent gave no turn");
        }
        Ok(())
    }

    /// Sends the command and waits for the agent to have written it, which waits for
    /// the device's turn.
    async fn write_command(&self, payload: &[u8]) -> std::result::Result<(), LinkError> {
        let answer = self.ask(WRITE, payload).await?;
        match serde_json::from_slice::<Outcome>(&answer) {
            Ok(Outcome { error: None }) => Ok(()),
            Ok(Outcome { error: Some(error) }) => Err(LinkError::new(error)),
            Err(error) => Err(LinkError::with_source("reading the agent's answer", error)),
        }
    }

    /// The agent keeps audio subscribed.
    async fn set_audio_subscription(
        &self,
        _subscribed: bool,
    ) -> std::result::Result<(), LinkError> {
        Ok(())
    }

    async fn disconnect(&self) -> std::result::Result<(), LinkError> {
        let mut writer = self.writer.lock().await;
        let _ = write_frame(&mut *writer, END, &[]).await;
        let _ = writer.shutdown().await;
        Ok(())
    }
}

impl Drop for SocketLink {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Agent, AgentConfig, LinkStatus};
    use crate::session::Pocket;
    use crate::sim::SimulatedPocket;
    use crate::store::Store;
    use crate::types::SessionKey;

    fn key() -> SessionKey {
        SimulatedPocket::KEY.parse().unwrap()
    }

    async fn serving(
        sim: &SimulatedPocket,
        dir: &Path,
    ) -> (SocketTransport, AgentHandle<crate::sim::SimLink>) {
        let config = AgentConfig::new(
            SimulatedPocket::ADDRESS,
            key(),
            Store::new(dir.join("rec")),
            dir.join("live"),
        );
        let (agent, handle) = Agent::new(sim.clone(), config);
        tokio::spawn(agent.run());
        let path = dir.join("agent.sock");
        let server = handle.clone();
        let at = path.clone();
        tokio::spawn(async move { serve(server, &at).await });
        for _ in 0..500 {
            if let Some(transport) = SocketTransport::probe(&path).await {
                assert!(handle.wait_connected(Duration::from_secs(30)).await);
                return (transport, handle);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the agent never answered");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_process_works_the_device_through_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, handle) = serving(&sim, dir.path()).await;

        let found = transport
            .find(SimulatedPocket::ADDRESS, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(found.unwrap().address, SimulatedPocket::ADDRESS);

        let pocket = Pocket::connect(&transport, SimulatedPocket::ADDRESS, &key())
            .await
            .unwrap();
        assert_eq!(pocket.battery().await.unwrap(), 80);
        let mut events = pocket.events();
        let started = pocket.start_recording().await.unwrap();
        assert_eq!(sim.current_recording().unwrap().0, started.name);
        let mut live = pocket.live_audio().await.unwrap();
        let Some(crate::recording::LivePacket::Audio(bytes)) = live.next().await else {
            panic!("live audio through the agent");
        };
        assert_eq!(bytes.len(), 144, "one frame");
        pocket.stop_recording().await.unwrap();
        let mut seen = Vec::new();
        while let Some(event) = events.next().await {
            let stop = event == crate::recording::DeviceEvent::RecordingStopped;
            seen.push(event);
            if stop {
                break;
            }
        }
        assert!(
            seen.contains(&crate::recording::DeviceEvent::RecordingStarted {
                name: started.name.clone()
            })
        );
        pocket.close().await;
        assert!(sim.is_connected(), "the agent keeps the device");

        let Answer::Status(status) = transport.request(Request::Status).await.unwrap() else {
            panic!("a status");
        };
        assert!(matches!(status.link, LinkStatus::Connected { .. }));
        drop(handle);
    }

    async fn eventually(what: &str, done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {what}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_is_told_when_the_device_goes() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, _handle) = serving(&sim, dir.path()).await;
        let pocket = Pocket::connect(&transport, SimulatedPocket::ADDRESS, &key())
            .await
            .unwrap();
        let mut events = pocket.events();
        sim.set_advertising(false);
        sim.drop_link();
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            while events.next().await.is_some() {}
        });
        assert!(ended.await.is_ok(), "the events never ended");
        assert!(!pocket.is_connected());
    }

    #[tokio::test]
    async fn a_command_fails_when_the_agent_goes_before_answering_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_frame(&mut stream).await.unwrap();
            write_frame(&mut stream, CONNECTED, &json(&Outcome { error: None }))
                .await
                .unwrap();
            read_frame(&mut stream).await.unwrap();
        });
        let (link, _events) = SocketTransport::new(&path)
            .connect("any", Duration::from_secs(1))
            .await
            .unwrap();
        for _ in 0..2 {
            let written =
                tokio::time::timeout(Duration::from_secs(5), link.write_command(b"APP&BAT")).await;
            assert!(written.expect("an answer in time").is_err());
        }
    }

    #[tokio::test]
    async fn an_agent_without_turns_is_still_written_to() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            while let Some((kind, _)) = read_frame(&mut stream).await.unwrap() {
                let (kind, answer) = match kind {
                    CONNECT => (CONNECTED, json(&Outcome { error: None })),
                    REQUEST => (ANSWER, json(&Answer::Failed("unknown variant".into()))),
                    _ => (ACK, json(&Outcome { error: None })),
                };
                write_frame(&mut stream, kind, &answer).await.unwrap();
            }
        });
        let (link, _events) = SocketTransport::new(&path)
            .connect("any", Duration::from_secs(1))
            .await
            .unwrap();
        link.take_turn().await.unwrap();
        link.write_command(b"APP&BAT").await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_that_leaves_while_it_waits_has_nothing_carried_out() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, handle) = serving(&sim, dir.path()).await;
        let holder = handle.pocket().await.unwrap();
        holder.battery().await.unwrap();

        let waiting = Pocket::connect(&transport, SimulatedPocket::ADDRESS, &key())
            .await
            .unwrap();
        let given_up =
            tokio::time::timeout(Duration::from_millis(200), waiting.set_usb(true)).await;
        assert!(given_up.is_err(), "it was not its turn");
        drop(waiting);
        tokio::time::sleep(Duration::from_millis(200)).await;
        holder.close().await;

        let next = handle.pocket().await.unwrap();
        next.battery().await.unwrap();
        next.close().await;
        assert!(!sim.usb(), "the command of a client that left was sent");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_scan_through_the_agent_finds_its_device() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, _handle) = serving(&sim, dir.path()).await;
        let found = transport.scan(Duration::from_secs(1)).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].address, SimulatedPocket::ADDRESS);
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            let metadata = std::fs::metadata(transport.path()).unwrap();
            metadata.permissions().mode() & 0o777
        };
        assert_eq!(mode, 0o600);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lease_keeps_the_agent_away_until_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, handle) = serving(&sim, dir.path()).await;
        let lease = transport.lease().await.unwrap();
        eventually("let go", || !sim.is_connected()).await;
        let direct = Pocket::connect(&sim, SimulatedPocket::ADDRESS, &key())
            .await
            .unwrap();
        direct.close().await;
        drop(lease);
        assert!(handle.wait_connected(Duration::from_secs(30)).await);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_agent_is_refused_and_a_stale_socket_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, handle) = serving(&sim, dir.path()).await;
        let error = serve(handle.clone(), transport.path()).await.unwrap_err();
        assert!(matches!(error, Error::Locked { .. }), "{error}");

        let stale = dir.path().join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        assert!(stale.exists());
        let at = stale.clone();
        let replacing = tokio::spawn(async move { serve(handle, &at).await });
        for _ in 0..500 {
            if SocketTransport::probe(&stale).await.is_some() {
                return;
            }
            assert!(
                !replacing.is_finished(),
                "serving stopped: {:?}",
                replacing.await
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the stale socket was not replaced");
    }
}
