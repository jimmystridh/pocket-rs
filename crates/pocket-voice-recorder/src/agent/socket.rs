//! The agent's connection, served to other processes over a Unix socket.
//!
//! [`serve`] listens; [`SocketTransport`] is the other end, a [`Transport`] whose
//! connections are virtual connections of the agent's, so a `pocket` command runs
//! unchanged while the agent holds the device. [`SocketTransport::request`] asks the
//! agent itself: its status, a sync, to let go.
//!
//! Each message is a frame: its kind (one byte), its length (four bytes, big-endian)
//! and its payload. Device traffic travels as it is; requests and answers as JSON.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::unix::OwnedWriteHalf;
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

/// Serves `handle`'s agent at `path` until the listener fails.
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
    let listener = UnixListener::bind(path).map_err(|e| socket_error("open", path, e))?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| socket_error("protect", path, e))?;
    }
    loop {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|e| socket_error("accept on", path, e))?;
        let handle = handle.clone();
        tokio::spawn(async move {
            if let Err(error) = client(handle, stream).await {
                tracing::debug!(%error, "an agent client failed");
            }
        });
    }
}

/// How long an agent already at the socket has to answer before it counts as gone.
const LIVE_PROBE: Duration = Duration::from_secs(1);

/// One process talking to the agent.
async fn client<L: Link>(handle: AgentHandle<L>, stream: UnixStream) -> std::io::Result<()> {
    let (mut reader, writer) = stream.into_split();
    let writer = Arc::new(tokio::sync::Mutex::new(writer));
    let mut link: Option<(super::hub::VirtualLink<L>, JoinHandle<()>)> = None;
    let mut _lease: Option<Lease> = None;
    let result = async {
        while let Some((kind, payload)) = read_frame(&mut reader).await? {
            match kind {
                CONNECT => {
                    let outcome = match serde_json::from_slice::<Connect>(&payload) {
                        Ok(connect) => {
                            match handle
                                .transport()
                                .connect(
                                    &connect.address,
                                    Duration::from_millis(connect.timeout_ms),
                                )
                                .await
                            {
                                Ok((virtual_link, events)) => {
                                    let forward =
                                        tokio::spawn(forward(events, Arc::clone(&writer)));
                                    link = Some((virtual_link, forward));
                                    Outcome { error: None }
                                }
                                Err(error) => Outcome {
                                    error: Some(error.to_string()),
                                },
                            }
                        }
                        Err(error) => Outcome {
                            error: Some(error.to_string()),
                        },
                    };
                    write_frame(&mut *writer.lock().await, CONNECTED, &json(&outcome)).await?;
                }
                WRITE => {
                    let error = match &link {
                        Some((virtual_link, _)) => virtual_link
                            .write_command(&payload)
                            .await
                            .err()
                            .map(|e| e.to_string()),
                        None => Some("not connected".to_owned()),
                    };
                    write_frame(&mut *writer.lock().await, ACK, &json(&Outcome { error })).await?;
                }
                END => {
                    if let Some((virtual_link, forward)) = link.take() {
                        let _ = virtual_link.disconnect().await;
                        forward.abort();
                    }
                }
                REQUEST => {
                    let answer = match serde_json::from_slice::<Request>(&payload) {
                        Ok(Request::Lease) => {
                            _lease = Some(handle.lease());
                            Answer::Done
                        }
                        Ok(request) => answer(&handle, request).await,
                        Err(error) => Answer::Failed(error.to_string()),
                    };
                    write_frame(&mut *writer.lock().await, ANSWER, &json(&answer)).await?;
                }
                other => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("an unknown frame kind {other:#04x}"),
                    ));
                }
            }
        }
        Ok(())
    }
    .await;
    if let Some((virtual_link, forward)) = link.take() {
        let _ = virtual_link.disconnect().await;
        forward.abort();
    }
    result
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
        Request::Lease => Answer::Failed("a lease needs a connection of its own".into()),
    }
}

/// Sends the device's traffic to the client.
async fn forward(mut events: LinkEvents, writer: Arc<tokio::sync::Mutex<OwnedWriteHalf>>) {
    while let Some(event) = events.recv().await {
        let (kind, payload) = match &event {
            LinkEvent::Reply(bytes) => (REPLY, bytes.as_slice()),
            LinkEvent::Audio(bytes) => (AUDIO, bytes.as_slice()),
            LinkEvent::Disconnected => (DISCONNECTED, &[][..]),
        };
        if write_frame(&mut *writer.lock().await, kind, payload)
            .await
            .is_err()
            || event == LinkEvent::Disconnected
        {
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
        match self.request(Request::Status).await? {
            Answer::Status(_) => {}
            other => {
                return Err(Error::Invalid {
                    what: "answer to a status request",
                    value: format!("{other:?}"),
                });
            }
        }
        Ok(Vec::new())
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
        let acks: Arc<Mutex<Option<oneshot::Sender<Option<String>>>>> = Arc::default();
        let reading = tokio::spawn(read_events(reader, events, Arc::clone(&acks)));
        Ok((
            SocketLink {
                writer: tokio::sync::Mutex::new(writer),
                acks,
                reading,
            },
            receiver,
        ))
    }
}

async fn read_events(
    mut reader: tokio::net::unix::OwnedReadHalf,
    events: mpsc::UnboundedSender<LinkEvent>,
    acks: Arc<Mutex<Option<oneshot::Sender<Option<String>>>>>,
) {
    loop {
        let event = match read_frame(&mut reader).await {
            Ok(Some((REPLY, payload))) => LinkEvent::Reply(payload),
            Ok(Some((AUDIO, payload))) => LinkEvent::Audio(payload),
            Ok(Some((ACK, payload))) => {
                let error = serde_json::from_slice::<Outcome>(&payload)
                    .map_or_else(|e| Some(e.to_string()), |o| o.error);
                if let Some(ack) = acks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    let _ = ack.send(error);
                }
                continue;
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => LinkEvent::Disconnected,
        };
        let last = event == LinkEvent::Disconnected;
        if events.send(event).is_err() || last {
            return;
        }
    }
}

/// A connection through the agent.
#[derive(Debug)]
pub struct SocketLink {
    writer: tokio::sync::Mutex<OwnedWriteHalf>,
    acks: Arc<Mutex<Option<oneshot::Sender<Option<String>>>>>,
    reading: JoinHandle<()>,
}

impl Link for SocketLink {
    /// Sends the command and waits for the agent to have written it, which waits for
    /// the device's turn.
    async fn write_command(&self, payload: &[u8]) -> std::result::Result<(), LinkError> {
        let mut writer = self.writer.lock().await;
        let (ack, acked) = oneshot::channel();
        *self
            .acks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ack);
        write_frame(&mut *writer, WRITE, payload)
            .await
            .map_err(|e| LinkError::with_source("writing to the agent", e))?;
        match acked.await {
            Ok(None) => Ok(()),
            Ok(Some(error)) => Err(LinkError::new(error)),
            Err(_) => Err(LinkError::new("the agent went away")),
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

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lease_keeps_the_agent_away_until_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let (transport, handle) = serving(&sim, dir.path()).await;
        let lease = transport.lease().await.unwrap();
        for _ in 0..500 {
            if !sim.is_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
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
