//! The Bluetooth LE transport, on [btleplug](https://docs.rs/btleplug): CoreBluetooth on
//! macOS, BlueZ on Linux, WinRT on Windows.
//!
//! Addresses are what the platform identifies devices by: a MAC address
//! (`AA:BB:CC:DD:EE:FF`) on Linux and Windows, a CoreBluetooth UUID on macOS, which
//! hides MAC addresses.

mod gatt;

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use btleplug::api::{
    Central, CentralEvent, CentralState, Characteristic, Manager as _, Peripheral as _, ScanFilter,
    WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt as _;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::error::{Error, LinkError, Result};
use crate::link::{Link, LinkEvent, LinkEvents, Transport};
use crate::protocol::uuids;
use crate::types::{Advertisement, same_address};

pub use gatt::BleGatt;

/// How long a write may wait for the system to take it, longer than it takes to notice
/// that a device is gone. CoreBluetooth sometimes never says it is ready for the next one,
/// though the connection stays up; only a new connection helps then.
const WRITE_LIMIT: Duration = Duration::from_secs(10);

fn link_error(context: &str) -> impl FnOnce(btleplug::Error) -> LinkError + '_ {
    move |error| LinkError::with_source(context, error)
}

/// Finds and connects to Pockets over Bluetooth, through the first adapter.
#[derive(Debug, Clone)]
pub struct BleTransport {
    adapter: Adapter,
}

impl BleTransport {
    /// Uses the first Bluetooth adapter.
    ///
    /// On macOS the terminal running this needs Bluetooth permission (System Settings,
    /// Privacy & Security, Bluetooth).
    pub async fn new() -> Result<Self> {
        let manager = Manager::new()
            .await
            .map_err(|e| Error::NoAdapter(e.to_string()))?;
        let adapter = manager
            .adapters()
            .await
            .map_err(|e| Error::NoAdapter(e.to_string()))?
            .into_iter()
            .next()
            .ok_or_else(|| Error::NoAdapter("no Bluetooth adapter found".into()))?;
        Ok(Self { adapter })
    }

    /// The adapter in use, for direct access to btleplug.
    pub fn adapter(&self) -> &Adapter {
        &self.adapter
    }

    async fn advertisement(peripheral: &Peripheral) -> Advertisement {
        let properties = peripheral.properties().await.ok().flatten();
        Advertisement {
            address: address_of(peripheral),
            name: properties.as_ref().and_then(|p| {
                p.local_name
                    .clone()
                    .or_else(|| p.advertisement_name.clone())
            }),
            rssi: properties.and_then(|p| p.rssi),
        }
    }

    /// The peripheral with `address`, once it advertises during a scan started now,
    /// waiting up to `timeout`.
    ///
    /// btleplug keeps every peripheral it has seen, and CoreBluetooth's handle for one
    /// that just disconnected fails to connect ("Peripheral no longer available") until
    /// the device has advertised again. So a cached entry is not enough: wait for an
    /// advertisement.
    pub async fn peripheral(&self, address: &str, timeout: Duration) -> Result<Peripheral> {
        self.advertising(address, timeout)
            .await?
            .ok_or_else(|| Error::DeviceNotFound {
                address: address.to_owned(),
            })
    }

    async fn advertising(&self, address: &str, timeout: Duration) -> Result<Option<Peripheral>> {
        let mut events = self
            .adapter
            .events()
            .await
            .map_err(link_error("watching the adapter"))?;
        let scanning = self.start_scan().await?;
        let deadline = Instant::now() + timeout;
        let mut found = None;
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.next()).await {
            let (CentralEvent::DeviceDiscovered(id)
            | CentralEvent::DeviceUpdated(id)
            | CentralEvent::RssiUpdate { id, .. }
            | CentralEvent::ManufacturerDataAdvertisement { id, .. }
            | CentralEvent::ServiceDataAdvertisement { id, .. }
            | CentralEvent::ServicesAdvertisement { id, .. }) = event
            else {
                continue;
            };
            if let Ok(peripheral) = self.adapter.peripheral(&id).await
                && same_address(&address_of(&peripheral), address)
            {
                found = Some(peripheral);
                break;
            }
        }
        self.stop_scan(scanning).await;
        Ok(found)
    }

    async fn stop_scan(&self, scanning: OnDrop<impl FnOnce()>) {
        let _ = self.adapter.stop_scan().await;
        scanning.disarm();
    }

    /// Scans until [`stop_scan`](Self::stop_scan), or until the guard is dropped, for a
    /// search given up on part-way.
    async fn start_scan(&self) -> Result<OnDrop<impl FnOnce()>> {
        if let Ok(CentralState::PoweredOff) = self.adapter.adapter_state().await {
            return Err(Error::NoAdapter("Bluetooth is off".into()));
        }
        self.adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(link_error("starting a scan"))?;
        let adapter = self.adapter.clone();
        Ok(OnDrop::new(move || {
            spawn_cleanup(async move {
                let _ = adapter.stop_scan().await;
            });
        }))
    }
}

/// Runs its closure when dropped, unless disarmed.
struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnDrop<F> {
    fn new(run: F) -> Self {
        Self(Some(run))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(run) = self.0.take() {
            run();
        }
    }
}

fn spawn_cleanup(work: impl Future<Output = ()> + Send + 'static) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(work);
    }
}

/// Connects `peripheral` and opens it with `open`, disconnecting if either fails, times
/// out or is given up on: the attempt could still succeed later, and would then hold the
/// device, which takes one connection at a time.
async fn connect_and<T>(
    peripheral: &Peripheral,
    timeout: Duration,
    open: impl Future<Output = Result<T>>,
) -> Result<T> {
    let abandoned = peripheral.clone();
    let guard = OnDrop::new(move || {
        spawn_cleanup(async move {
            let _ = abandoned.disconnect().await;
        });
    });
    let connected = async {
        tokio::time::timeout(timeout, peripheral.connect())
            .await
            .map_err(|_| LinkError::new(format!("connecting timed out after {timeout:?}")))?
            .map_err(link_error("connecting"))?;
        open.await
    }
    .await;
    if connected.is_err() {
        let _ = peripheral.disconnect().await;
    }
    guard.disarm();
    connected
}

impl Transport for BleTransport {
    type Link = BleLink;

    async fn scan(&self, duration: Duration) -> Result<Vec<Advertisement>> {
        let scanning = self.start_scan().await?;
        tokio::time::sleep(duration).await;
        let peripherals = self
            .adapter
            .peripherals()
            .await
            .map_err(link_error("listing devices"));
        self.stop_scan(scanning).await;
        let mut found = Vec::new();
        for peripheral in peripherals? {
            found.push(Self::advertisement(&peripheral).await);
        }
        found.sort_by_key(|a| std::cmp::Reverse(a.rssi.unwrap_or(i16::MIN)));
        Ok(found)
    }

    /// Present only if it advertises during this scan: devices seen earlier stay in
    /// btleplug's list after they have gone.
    async fn find(&self, address: &str, timeout: Duration) -> Result<Option<Advertisement>> {
        match self.advertising(address, timeout).await? {
            Some(peripheral) => Ok(Some(Self::advertisement(&peripheral).await)),
            None => Ok(None),
        }
    }

    async fn connect(&self, address: &str, timeout: Duration) -> Result<(BleLink, LinkEvents)> {
        prefer_le_bearer(address).await;
        let peripheral = self.peripheral(address, timeout).await?;
        let open = BleLink::open(&self.adapter, peripheral.clone(), timeout);
        connect_and(&peripheral, timeout, open).await
    }
}

/// One Bluetooth connection to a Pocket.
#[derive(Debug)]
pub struct BleLink {
    peripheral: Peripheral,
    command: Characteristic,
    audio: Characteristic,
    /// Whether audio is subscribed: BlueZ refuses to start notifying twice.
    audio_subscribed: tokio::sync::Mutex<bool>,
    forwarder: JoinHandle<()>,
}

impl BleLink {
    async fn open(
        adapter: &Adapter,
        peripheral: Peripheral,
        timeout: Duration,
    ) -> Result<(Self, LinkEvents)> {
        peripheral
            .discover_services_with_timeout(timeout)
            .await
            .map_err(link_error("discovering services"))?;
        let characteristic = |uuid| {
            peripheral
                .characteristics()
                .into_iter()
                .find(|c| c.uuid == uuid)
                .ok_or_else(|| {
                    LinkError::new(format!(
                        "characteristic {uuid} not found; is this a Pocket?"
                    ))
                })
        };
        let command = characteristic(uuids::COMMAND)?;
        let audio = characteristic(uuids::AUDIO)?;

        // Both streams are opened before subscribing, so no early reply is missed.
        let mut notifications = peripheral
            .notifications()
            .await
            .map_err(link_error("opening notifications"))?;
        let mut central = adapter
            .events()
            .await
            .map_err(link_error("watching the adapter"))?;
        peripheral
            .subscribe(&command)
            .await
            .map_err(link_error("subscribing to replies"))?;

        let (sender, receiver) = mpsc::unbounded_channel();
        let id = peripheral.id();
        let forwarder = tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    notification = notifications.next() => match notification {
                        Some(n) if n.uuid == uuids::COMMAND => LinkEvent::Reply(n.value),
                        Some(n) if n.uuid == uuids::AUDIO => LinkEvent::Audio(n.value),
                        Some(_) => continue,
                        None => LinkEvent::Disconnected,
                    },
                    central_event = central.next() => match central_event {
                        Some(CentralEvent::DeviceDisconnected(gone)) if gone == id => {
                            LinkEvent::Disconnected
                        }
                        Some(_) => continue,
                        None => LinkEvent::Disconnected,
                    },
                };
                let last = event == LinkEvent::Disconnected;
                if sender.send(event).is_err() || last {
                    return;
                }
            }
        });
        Ok((
            Self {
                peripheral,
                command,
                audio,
                audio_subscribed: tokio::sync::Mutex::new(false),
                forwarder,
            },
            receiver,
        ))
    }

    /// The connected peripheral, for direct access to btleplug.
    pub fn peripheral(&self) -> &Peripheral {
        &self.peripheral
    }
}

impl Link for BleLink {
    async fn write_command(&self, payload: &[u8]) -> Result<(), LinkError> {
        let write = self
            .peripheral
            .write(&self.command, payload, WriteType::WithoutResponse);
        tokio::time::timeout(WRITE_LIMIT, write)
            .await
            .map_err(|_| {
                LinkError::new(format!(
                    "a command did not go out within {}s",
                    WRITE_LIMIT.as_secs()
                ))
            })?
            .map_err(link_error("writing a command"))
    }

    async fn set_audio_subscription(&self, subscribed: bool) -> Result<(), LinkError> {
        let mut current = self.audio_subscribed.lock().await;
        if *current == subscribed {
            return Ok(());
        }
        if subscribed {
            self.peripheral.subscribe(&self.audio).await
        } else {
            self.peripheral.unsubscribe(&self.audio).await
        }
        .map_err(link_error("changing the audio subscription"))?;
        *current = subscribed;
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), LinkError> {
        let _ = self.peripheral.unsubscribe(&self.command).await;
        let result = self
            .peripheral
            .disconnect()
            .await
            .map_err(link_error("disconnecting"));
        self.forwarder.abort();
        result
    }
}

impl Drop for BleLink {
    fn drop(&mut self) {
        self.forwarder.abort();
    }
}

/// The address the user knows a device by on this platform.
pub fn address_of(peripheral: &Peripheral) -> String {
    if cfg!(target_os = "macos") {
        peripheral.id().to_string().to_uppercase()
    } else {
        peripheral.address().to_string()
    }
}

/// Tells BlueZ to use the LE bearer instead of trying BR/EDR first (Linux only).
///
/// BlueZ can choose Classic Bluetooth for a device whose cached record has both bearers,
/// which ends in a page timeout: the Pocket is LE only. This changes BlueZ's per-device
/// preference without pairing. Best effort, once per address per process: older BlueZ
/// versions lack the setting (upstream #38, #41).
async fn prefer_le_bearer(address: &str) {
    if cfg!(target_os = "linux") && first_time_for(address) {
        run_bounded(
            "bluetoothctl",
            &["--timeout", "5", "bearer", address, "le"],
            Duration::from_secs(6),
        )
        .await;
    }
}

/// True the first time this process asks about `address` (in any letter case).
fn first_time_for(address: &str) -> bool {
    static DONE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    DONE.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(address.to_uppercase())
}

/// Runs `program` silently, killing it if it is still running after `limit`. Whether it
/// ran, and how it ended, does not matter to the caller.
async fn run_bounded(program: &str, args: &[&str], limit: Duration) {
    let child = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn();
    if let Ok(mut child) = child {
        let _ = tokio::time::timeout(limit, child.wait()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_address_is_asked_about_once() {
        assert!(first_time_for("aa:bb:cc:dd:ee:01"));
        assert!(!first_time_for("AA:BB:CC:DD:EE:01"));
        assert!(first_time_for("AA:BB:CC:DD:EE:02"));
    }

    #[tokio::test]
    async fn a_program_that_never_exits_is_given_up_on() {
        let started = std::time::Instant::now();
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            ("ping", &["-n", "60", "127.0.0.1"])
        } else {
            ("sleep", &["60"])
        };
        run_bounded(program, args, Duration::from_millis(200)).await;
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_missing_program_is_not_an_error() {
        run_bounded("no-such-program-for-pocket", &[], Duration::from_secs(1)).await;
    }
}
