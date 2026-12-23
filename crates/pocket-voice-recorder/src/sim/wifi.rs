//! The simulated access point, transfer socket and host WiFi.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::time::Instant;

use super::{SimulatedPocket, State, WifiReset};
use crate::protocol::{END_MARKER, WifiStatus};
use crate::types::Firmware;
use crate::wifi::{Dialer, HostWifi, HostWifiError};

/// How long the access point takes from `WIFIO` to accepting a client.
const AP_STARTUP: Duration = Duration::from_secs(1);
/// After a transfer connection closes, the device refuses new ones for a while.
const RELISTEN: Duration = Duration::from_secs(2);
/// After the switch, the device repeats the size over Bluetooth.
const SIZE_ECHO: Duration = Duration::from_millis(1200);
/// `APP&U&WIFI` without a connection open hangs the device until it reports `SHUT`.
const SHUT_AFTER: Duration = Duration::from_secs(14);

#[derive(Debug)]
struct DeviceSocket {
    half: DuplexStream,
    reset: Arc<AtomicBool>,
}

#[derive(Debug)]
pub(super) struct ApState {
    pub(super) status: WifiStatus,
    pub(super) starts: u32,
    up: bool,
    generation: u64,
    restarted: bool,
    client_joined: bool,
    connections_left: usize,
    listen_again_at: Option<Instant>,
    socket: Option<DeviceSocket>,
}

impl Default for ApState {
    fn default() -> Self {
        Self {
            status: WifiStatus::Off,
            starts: 0,
            up: false,
            generation: 0,
            restarted: false,
            client_joined: false,
            connections_left: 0,
            listen_again_at: None,
            socket: None,
        }
    }
}

pub(super) fn raise_ap(sim: &SimulatedPocket, state: &mut State) {
    if state.faults.ignored_wifi_ups > 0 {
        state.faults.ignored_wifi_ups -= 1;
        return;
    }
    if state.wifi.restarted && state.faults.ignored_wifi_ups_after_restart > 0 {
        state.faults.ignored_wifi_ups_after_restart -= 1;
        return;
    }
    let ap = &mut state.wifi;
    ap.up = true;
    ap.restarted = false;
    ap.generation += 1;
    ap.starts += 1;
    ap.status = WifiStatus::Starting;
    ap.client_joined = false;
    ap.connections_left = Firmware::new(state.firmware.as_str()).files_per_ap_session();
    ap.listen_again_at = None;
    let generation = ap.generation;
    state.reply("MCU&WIFIO");
    let sim = sim.clone();
    tokio::spawn(async move {
        tokio::time::sleep(AP_STARTUP).await;
        let mut state = sim.state();
        let ap = &mut state.wifi;
        if ap.up && ap.generation == generation {
            ap.status = if ap.client_joined {
                WifiStatus::ClientJoined
            } else {
                WifiStatus::WaitingForClient
            };
        }
    });
}

pub(super) fn lower_ap(state: &mut State) {
    let ap = &mut state.wifi;
    ap.up = false;
    ap.restarted = true;
    ap.status = WifiStatus::Off;
    ap.client_joined = false;
    ap.socket = None;
    state.reply("MCU&WIFIC");
}

pub(super) fn switch_to_wifi(sim: &SimulatedPocket, state: &mut State, conn_id: u64) {
    let Some(transfer) = state.transfer.as_mut().filter(|t| !t.switched) else {
        return;
    };
    transfer.switched = true;
    let data = transfer.data.clone();
    state.reply("MCU&U&WIFI");
    let Some(socket) = state.wifi.socket.take() else {
        let sim = sim.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SHUT_AFTER).await;
            let state = sim.state();
            if state.conn_id() == Some(conn_id) {
                state.reply("MCU&SHUT");
            }
        });
        return;
    };
    if state.faults.silent_wifi_transfers > 0 {
        state.faults.silent_wifi_transfers -= 1;
        tokio::spawn(async move {
            let _held_open = socket;
            std::future::pending::<()>().await;
        });
        return;
    }
    let reset = state.faults.wifi_resets.pop_front();
    let lost = state.faults.lost_wifi_bytes.pop_front();
    let marker = if state.faults.missing_end_markers > 0 {
        state.faults.missing_end_markers -= 1;
        false
    } else {
        true
    };
    let sim = sim.clone();
    tokio::spawn(async move {
        tokio::time::sleep(SIZE_ECHO).await;
        sim.state().reply(&format!("MCU&U&{}", data.len()));
        let held_open = if let Some(lost) = lost {
            send_with_a_gap(socket, &data, lost).await
        } else {
            send_file(socket, &data, reset, marker).await;
            None
        };
        {
            let mut state = sim.state();
            state.wifi.listen_again_at = Some(Instant::now() + RELISTEN);
            state.transfer = None;
            if state.conn_id() == Some(conn_id) {
                state.reply("MCU&OFF");
            }
        }
        if let Some(_socket) = held_open {
            std::future::pending::<()>().await;
        }
    });
}

async fn send_with_a_gap(
    mut socket: DeviceSocket,
    data: &[u8],
    lost: usize,
) -> Option<DeviceSocket> {
    let gap = data.len() / 2;
    for part in [
        &data[..gap],
        &data[(gap + lost).min(data.len())..],
        &END_MARKER,
    ] {
        socket.half.write_all(part).await.ok()?;
    }
    Some(socket)
}

async fn send_file(mut socket: DeviceSocket, data: &[u8], reset: Option<WifiReset>, marker: bool) {
    let limit = reset.map_or(data.len(), |r| (r.after_bytes as usize).min(data.len()));
    for chunk in data[..limit].chunks(16 * 1024) {
        if socket.half.write_all(chunk).await.is_err() {
            return;
        }
    }
    if let Some(reset) = reset {
        let _ = socket.half.flush().await;
        if reset.abort {
            socket.reset.store(true, Ordering::SeqCst);
        }
        return;
    }
    if marker {
        let _ = socket.half.write_all(&END_MARKER).await;
    }
    let _ = socket.half.shutdown().await;
}

/// The client end of a simulated transfer connection.
#[derive(Debug)]
pub struct SimStream {
    inner: DuplexStream,
    reset: Arc<AtomicBool>,
}

impl AsyncRead for SimStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // What arrived before the reset is still delivered; the reset shows once the
        // buffer is drained.
        let before = buf.filled().len();
        let reset = self.reset.load(Ordering::SeqCst);
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) if reset && buf.filled().len() == before => {
                Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
            }
            Poll::Pending if reset => Poll::Ready(Err(io::ErrorKind::ConnectionReset.into())),
            other => other,
        }
    }
}

impl AsyncWrite for SimStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Opens transfer connections to a [`SimulatedPocket`].
#[derive(Debug, Clone)]
pub struct SimDialer {
    sim: SimulatedPocket,
    dials: Arc<Mutex<u32>>,
}

impl SimDialer {
    pub(super) fn new(sim: SimulatedPocket) -> Self {
        Self {
            sim,
            dials: Arc::default(),
        }
    }

    /// How many connections were attempted.
    pub fn attempts(&self) -> u32 {
        *self
            .dials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Dialer for SimDialer {
    type Stream = SimStream;

    async fn dial(&self) -> io::Result<SimStream> {
        *self
            .dials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        let mut state = self.sim.state();
        let ap = &mut state.wifi;
        let listening = ap.up
            && ap.client_joined
            && ap.connections_left > 0
            && ap.listen_again_at.is_none_or(|at| Instant::now() >= at);
        if !listening {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        ap.connections_left -= 1;
        let (client, device) = tokio::io::duplex(64 * 1024);
        let reset = Arc::new(AtomicBool::new(false));
        ap.socket = Some(DeviceSocket {
            half: device,
            reset: Arc::clone(&reset),
        });
        Ok(SimStream {
            inner: client,
            reset,
        })
    }
}

/// This machine's WiFi, as far as joining a [`SimulatedPocket`]'s access point goes.
#[derive(Debug, Clone)]
pub struct SimHostWifi {
    sim: SimulatedPocket,
    calls: Arc<Mutex<Vec<String>>>,
}

impl SimHostWifi {
    pub(super) fn new(sim: SimulatedPocket) -> Self {
        Self {
            sim,
            calls: Arc::default(),
        }
    }

    /// Every call made, in order: `setup`, `prepare <ssid> <password>`, `join`, `leave`,
    /// `restore`.
    pub fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn record(&self, call: String) {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(call);
    }
}

impl HostWifi for SimHostWifi {
    fn name(&self) -> &'static str {
        "simulated"
    }

    async fn setup(&mut self) -> Result<(), HostWifiError> {
        self.record("setup".into());
        Ok(())
    }

    async fn prepare(&mut self, ssid: &str, password: &str) -> Result<(), HostWifiError> {
        self.record(format!("prepare {ssid} {password}"));
        Ok(())
    }

    async fn join(&mut self, _ssid: &str, deadline: Instant) -> Result<bool, HostWifiError> {
        self.record("join".into());
        loop {
            {
                let mut state = self.sim.state();
                let ap = &mut state.wifi;
                if ap.up && ap.status == WifiStatus::WaitingForClient {
                    ap.client_joined = true;
                    ap.status = WifiStatus::ClientJoined;
                    return Ok(true);
                }
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn leave(&mut self) -> Result<(), HostWifiError> {
        self.record("leave".into());
        let mut state = self.sim.state();
        let ap = &mut state.wifi;
        ap.client_joined = false;
        if ap.up {
            ap.status = WifiStatus::WaitingForClient;
        }
        Ok(())
    }

    async fn restore(&mut self) -> Result<(), HostWifiError> {
        self.record("restore".into());
        self.sim.state().wifi.client_joined = false;
        Ok(())
    }
}
