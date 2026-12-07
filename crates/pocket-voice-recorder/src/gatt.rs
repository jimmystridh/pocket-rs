//! Raw GATT access, for finding out what a device does: list its services
//! ([`explore`]), watch everything it notifies ([`sniff`]), and write to a
//! characteristic to see what comes back ([`probe`]).
//!
//! These bypass the protocol layer entirely. [`GattTransport`] is implemented by the
//! Bluetooth transport and the simulator.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;
use uuid::Uuid;

use crate::error::{LinkError, Result};
use crate::protocol::{MP3_SYNC_WORD, uuids};

/// What a characteristic supports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "these are the GATT property flags, independent of each other"
)]
pub struct Properties {
    /// It can be read.
    pub read: bool,
    /// It can be written, with a response.
    pub write: bool,
    /// It can be written without a response.
    pub write_without_response: bool,
    /// It sends notifications.
    pub notify: bool,
    /// It sends indications.
    pub indicate: bool,
    /// It can broadcast.
    pub broadcast: bool,
}

impl Properties {
    /// The properties' names, as Bluetooth tools print them.
    pub fn names(self) -> Vec<&'static str> {
        [
            (self.read, "read"),
            (self.write, "write"),
            (self.write_without_response, "write-without-response"),
            (self.notify, "notify"),
            (self.indicate, "indicate"),
            (self.broadcast, "broadcast"),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect()
    }

    /// Whether it can be written either way.
    pub fn writable(self) -> bool {
        self.write || self.write_without_response
    }

    /// Whether it notifies or indicates.
    pub fn notifies(self) -> bool {
        self.notify || self.indicate
    }

    /// A guess at what it is for, from its properties alone.
    pub fn hint(self) -> Option<&'static str> {
        match (self.notifies(), self.writable(), self.write) {
            (true, false, _) => Some("possible audio stream"),
            (true, true, _) => Some("bidirectional (control?)"),
            (false, _, true) => Some("write-only (command?)"),
            _ => None,
        }
    }
}

/// Short forms: `R W Wn N I B`.
impl fmt::Display for Properties {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let short: Vec<&str> = self
            .names()
            .into_iter()
            .map(|name| match name {
                "read" => "R",
                "write" => "W",
                "write-without-response" => "Wn",
                "notify" => "N",
                "indicate" => "I",
                _ => "B",
            })
            .collect();
        f.write_str(&short.join(" "))
    }
}

/// A characteristic of a [`Service`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Characteristic {
    /// Its UUID.
    pub uuid: Uuid,
    /// What it supports.
    pub properties: Properties,
    /// Its descriptors' UUIDs.
    pub descriptors: Vec<Uuid>,
}

/// A GATT service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Its UUID.
    pub uuid: Uuid,
    /// Its characteristics.
    pub characteristics: Vec<Characteristic>,
}

/// A notification (or indication) the device sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// The characteristic it came on.
    pub characteristic: Uuid,
    /// What it carried.
    pub data: Vec<u8>,
}

/// The notifications of one connection, in order. The channel closes when the
/// connection does.
pub type Notifications = mpsc::UnboundedReceiver<Notification>;

/// A connection with raw GATT access.
pub trait GattLink: Send + Sync {
    /// The services found when the connection was opened.
    fn services(&self) -> Vec<Service>;

    /// Reads a characteristic.
    fn read(&self, characteristic: Uuid)
    -> impl Future<Output = Result<Vec<u8>, LinkError>> + Send;

    /// Writes to a characteristic.
    fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        with_response: bool,
    ) -> impl Future<Output = Result<(), LinkError>> + Send;

    /// Subscribes to a characteristic's notifications.
    fn subscribe(&self, characteristic: Uuid)
    -> impl Future<Output = Result<(), LinkError>> + Send;

    /// Closes the connection.
    fn disconnect(&self) -> impl Future<Output = Result<(), LinkError>> + Send;
}

/// Opens connections with raw GATT access.
pub trait GattTransport: Send + Sync {
    /// The connections it opens.
    type Gatt: GattLink;

    /// Connects to `address` and discovers its services, without subscribing to anything.
    fn open_gatt(
        &self,
        address: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<(Self::Gatt, Notifications)>> + Send;
}

/// The name of a well-known or Pocket service.
pub fn service_name(uuid: Uuid) -> Option<&'static str> {
    Some(match uuid {
        u if u == uuids::POCKET_SERVICE => "Pocket",
        u if u == uuids::BATTERY_SERVICE => "Battery Service",
        u if u == uuids::UART_SERVICE => "UART (unused by the vendor app)",
        u if u == uuids::CUSTOM1_SERVICE || u == uuids::CUSTOM2_SERVICE => {
            "custom (unused by the vendor app)"
        }
        u => match standard(u)? {
            0x1800 => "Generic Access",
            0x1801 => "Generic Attribute",
            0x180a => "Device Information",
            0x181c => "User Data",
            _ => return None,
        },
    })
}

/// The name of a well-known or Pocket characteristic.
pub fn characteristic_name(uuid: Uuid) -> Option<&'static str> {
    Some(match uuid {
        u if u == uuids::COMMAND => "Pocket commands and replies",
        u if u == uuids::APP_COMMAND => "Pocket commands (the vendor app's)",
        u if u == uuids::AUDIO => "Pocket audio",
        u if u == uuids::UART_RX => "UART RX (subscribing drops the connection on 1.8)",
        u => match standard(u)? {
            0x2a00 => "Device Name",
            0x2a01 => "Appearance",
            0x2a19 => "Battery Level",
            0x2a24 => "Model Number",
            0x2a25 => "Serial Number",
            0x2a26 => "Firmware Revision",
            0x2a27 => "Hardware Revision",
            0x2a28 => "Software Revision",
            0x2a29 => "Manufacturer Name",
            _ => return None,
        },
    })
}

/// The 16-bit number of a UUID in the Bluetooth base range.
fn standard(uuid: Uuid) -> Option<u16> {
    const BASE: u128 = 0x0000_0000_0000_1000_8000_0080_5f9b_34fb;
    let value = uuid.as_u128();
    let short = u16::try_from(value >> 96).ok()?;
    (value & !(0xffff_u128 << 96) == BASE).then_some(short)
}

/// `2A19` for a standard UUID, the first group otherwise (`001120A3`).
pub fn short_uuid(uuid: Uuid) -> String {
    match standard(uuid) {
        Some(short) => format!("{short:04X}"),
        None => uuid.simple().to_string()[..8].to_uppercase(),
    }
}

/// Hex and printable ASCII of at most `max` bytes: `4d 43 55  [MCU]`.
pub fn describe_bytes(data: &[u8], max: usize) -> String {
    let shown = &data[..data.len().min(max)];
    let more = if data.len() > max { "..." } else { "" };
    let hex: Vec<String> = shown.iter().map(|b| format!("{b:02x}")).collect();
    let ascii: String = shown
        .iter()
        .map(|&b| {
            if (32..127).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    format!("{}{more}  [{ascii}{more}]", hex.join(" "))
}

/// A value as text, if it is printable UTF-8 (trailing NULs dropped).
pub fn as_text(value: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(value).ok()?.trim_end_matches('\0');
    (!text.is_empty() && text.chars().all(|c| !c.is_control())).then(|| text.to_owned())
}

/// A characteristic with what reading it gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explored {
    /// The characteristic.
    pub characteristic: Characteristic,
    /// Its value, if it is readable.
    pub value: Option<Result<Vec<u8>, String>>,
}

/// A service with its characteristics read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExploredService {
    /// The service.
    pub uuid: Uuid,
    /// Its characteristics.
    pub characteristics: Vec<Explored>,
}

/// Lists `link`'s services and reads every readable characteristic.
pub async fn explore<G: GattLink>(link: &G) -> Vec<ExploredService> {
    let mut explored = Vec::new();
    for service in link.services() {
        let mut characteristics = Vec::new();
        for characteristic in service.characteristics {
            let value = if characteristic.properties.read {
                Some(
                    link.read(characteristic.uuid)
                        .await
                        .map_err(|e| e.to_string()),
                )
            } else {
                None
            };
            characteristics.push(Explored {
                characteristic,
                value,
            });
        }
        explored.push(ExploredService {
            uuid: service.uuid,
            characteristics,
        });
    }
    explored
}

/// What arrived on one characteristic during a [`sniff`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stream {
    /// Notifications.
    pub packets: u64,
    /// Everything they carried, in order.
    pub data: Vec<u8>,
    /// The last one.
    pub last: Vec<u8>,
}

/// What a [`sniff`] saw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sniffed {
    /// The characteristics subscribed to.
    pub subscribed: Vec<Uuid>,
    /// Those that could not be, with why.
    pub refused: Vec<(Uuid, String)>,
    /// What arrived, per characteristic.
    pub streams: BTreeMap<Uuid, Stream>,
    /// How long it listened.
    pub elapsed: Duration,
    /// The connection ended before the time was up.
    pub disconnected: bool,
}

impl Sniffed {
    /// The characteristic that sent the most, with what it sent, if anything arrived.
    pub fn busiest(&self) -> Option<(Uuid, &Stream)> {
        self.streams
            .iter()
            .max_by_key(|(_, s)| s.data.len())
            .map(|(uuid, stream)| (*uuid, stream))
    }
}

/// The audio in `data`, from the first MP3 sync word, if one is near the start.
pub fn mp3_from(data: &[u8]) -> Option<&[u8]> {
    let head = &data[..data.len().min(256)];
    let at = head.windows(2).position(|w| w == MP3_SYNC_WORD)?;
    Some(&data[at..])
}

/// Subscribes to every characteristic that notifies and collects what arrives for
/// `duration`, or until `stop` resolves, calling `on_packet` for each notification.
///
/// `skip` names characteristics not to subscribe to; on firmware 1.8, subscribing to
/// [`uuids::UART_RX`] drops the connection.
pub async fn sniff<G: GattLink>(
    link: &G,
    notifications: &mut Notifications,
    duration: Duration,
    skip: &[Uuid],
    stop: impl Future<Output = ()>,
    mut on_packet: impl FnMut(&Notification),
) -> Sniffed {
    let mut sniffed = Sniffed::default();
    for characteristic in link.services().into_iter().flat_map(|s| s.characteristics) {
        if !characteristic.properties.notifies() || skip.contains(&characteristic.uuid) {
            continue;
        }
        match link.subscribe(characteristic.uuid).await {
            Ok(()) => sniffed.subscribed.push(characteristic.uuid),
            Err(error) => sniffed
                .refused
                .push((characteristic.uuid, error.to_string())),
        }
    }
    let started = Instant::now();
    let deadline = started + duration;
    let mut stop = std::pin::pin!(stop);
    loop {
        let next = tokio::select! {
            next = tokio::time::timeout_at(deadline, notifications.recv()) => next,
            () = &mut stop => break,
        };
        match next {
            Ok(Some(notification)) => {
                on_packet(&notification);
                let stream = sniffed
                    .streams
                    .entry(notification.characteristic)
                    .or_default();
                stream.packets += 1;
                stream.data.extend_from_slice(&notification.data);
                stream.last = notification.data;
            }
            Ok(None) => {
                sniffed.disconnected = true;
                break;
            }
            Err(_) => break,
        }
    }
    sniffed.elapsed = started.elapsed();
    sniffed
}

/// A notification during a [`probe`], with when it came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// How long after the write.
    pub after: Duration,
    /// What came.
    pub notification: Notification,
}

/// Payloads upstream's prober tries when none is given.
pub const DEFAULT_PROBES: &[&[u8]] = &[
    b"\x00",
    b"\x01",
    b"\x02",
    b"\x03",
    b"\x04",
    b"\x05",
    b"\xff",
    b"\x01\x00",
    b"\x01\x01",
    b"\x02\x00",
    b"\x00\x01",
    b"AT\r\n",
    b"MCU\r\n",
    b"STA\r\n",
    b"LIST\r\n",
    b"WIFI\r\n",
];

/// Subscribes to every characteristic that notifies (but `skip`), returning those it
/// subscribed to.
pub async fn subscribe_all<G: GattLink>(link: &G, skip: &[Uuid]) -> Vec<Uuid> {
    let mut subscribed = Vec::new();
    for characteristic in link.services().into_iter().flat_map(|s| s.characteristics) {
        if characteristic.properties.notifies()
            && !skip.contains(&characteristic.uuid)
            && link.subscribe(characteristic.uuid).await.is_ok()
        {
            subscribed.push(characteristic.uuid);
        }
    }
    subscribed
}

/// Writes `payload` to `characteristic` and collects the notifications that arrive
/// within `wait`. Notifications already queued are dropped first. Subscribe first
/// ([`subscribe_all`]).
pub async fn probe<G: GattLink>(
    link: &G,
    notifications: &mut Notifications,
    characteristic: &Characteristic,
    payload: &[u8],
    wait: Duration,
) -> Result<Vec<Response>, LinkError> {
    while notifications.try_recv().is_ok() {}
    let with_response = !characteristic.properties.write_without_response;
    let sent = Instant::now();
    link.write(characteristic.uuid, payload, with_response)
        .await?;
    let deadline = sent + wait;
    let mut responses = Vec::new();
    while let Ok(Some(notification)) = tokio::time::timeout_at(deadline, notifications.recv()).await
    {
        responses.push(Response {
            after: sent.elapsed(),
            notification,
        });
    }
    Ok(responses)
}

/// Every characteristic of `link` that can be written.
pub fn writable<G: GattLink>(link: &G) -> Vec<Characteristic> {
    link.services()
        .into_iter()
        .flat_map(|s| s.characteristics)
        .filter(|c| c.properties.writable())
        .collect()
}

#[cfg(test)]
mod tests;
