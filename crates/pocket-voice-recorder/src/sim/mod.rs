//! An in-memory Pocket that speaks the protocol, for testing code built on this crate
//! without hardware. Enable the `simulator` feature to use it outside this crate.
//!
//! [`SimulatedPocket`] is the device: its session key, firmware, recordings and access
//! point. It is a [`Transport`], so it plugs in wherever the Bluetooth transport does,
//! and its [`dialer`](SimulatedPocket::dialer) and [`host_wifi`](SimulatedPocket::host_wifi)
//! stand in for the WiFi transfer socket and this machine's WiFi. Everything it does with
//! time goes through tokio's clock, so tests can run on a paused clock.
//!
//! [`Faults`] scripts the misbehaviour seen on real devices: links that drop mid-transfer,
//! firmware 1.8.9's duplicate notifications, listings that arrive incomplete, access
//! points that ignore `WIFIO`, transfer connections reset before any data.
//!
//! What the simulator assumes where the real device is unknown: commands other than
//! `SK` get no answer before a key is accepted; a transfer of a recording that does not
//! exist is answered `MCU&U&0` and `MCU&OFF`.

mod audio;
mod gatt;
mod recorder;
mod wifi;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::mpsc;

pub use audio::mp3_audio;
pub use gatt::SimGatt;
pub use wifi::{SimDialer, SimHostWifi, SimStream};

use crate::error::{Error, LinkError, Result};
use crate::link::{Link, LinkEvent, LinkEvents, Transport};
use crate::protocol::{BLE_BLOCK_SIZE, BYTES_PER_SECOND, COMMAND_PREFIX, WifiStatus};
use crate::types::{Advertisement, Mode};

/// The pause after each 4096-byte block over Bluetooth: about 64 KB/s, as the real
/// device manages to a phone.
const BLE_BLOCK_INTERVAL: Duration = Duration::from_millis(64);

/// Misbehaviour to script. Counters apply to the next occurrences and count down.
#[derive(Debug, Clone, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent faults, each on or off"
)]
#[non_exhaustive]
pub struct Faults {
    /// Firmware 1.8.9: every block's closing notification is sent twice (upstream #42).
    pub duplicate_block_tails: bool,
    /// For each of the next Bluetooth transfers, drop the link after this many bytes.
    pub drop_link_after: VecDeque<u64>,
    /// For each of the next Bluetooth transfers, stop sending (without `OFF`) after this
    /// many bytes.
    pub stall_after: VecDeque<u64>,
    /// The next transfers do not announce their size.
    pub unannounced_transfers: u32,
    /// The next listings (`LIST&`) end without their `MCU&LIST&<n>` line.
    pub truncated_listings: u32,
    /// Listings answered in full before `truncated_listings` starts.
    pub complete_listings_first: u32,
    /// The next session keys get no answer.
    pub silent_logins: u32,
    /// The next deletes are answered but not carried out.
    pub ignored_deletes: u32,
    /// The next connection attempts fail.
    pub failed_connects: u32,
    /// How long each connection takes to come up (a real one takes a second or two).
    pub connect_delay: Duration,
    /// Every reply notification is delivered this many times (BlueZ tends to deliver
    /// each about four times). 0 counts as 1.
    pub reply_copies: u32,
    /// Keep the link after pairing, instead of dropping it about a second later as the
    /// real device does.
    pub keep_link_after_pairing: bool,
    /// The next `APP&WIFIO` commands are ignored.
    pub ignored_wifi_ups: u32,
    /// The next `APP&WIFIO` commands that follow an `APP&WIFIC` are ignored, as a 1.8
    /// device did after a reset transfer.
    pub ignored_wifi_ups_after_restart: u32,
    /// For each of the next WiFi transfers, end the connection after this many bytes.
    pub wifi_resets: VecDeque<WifiReset>,
    /// For each of the next WiFi transfers, lose this many bytes from the middle of the
    /// file and hold the connection open after the end marker, as a 1.8 device did.
    pub lost_wifi_bytes: VecDeque<usize>,
    /// The next WiFi transfers end without the end marker.
    pub missing_end_markers: u32,
    /// The next switches to WiFi are acknowledged, but nothing is ever sent on the open
    /// connection.
    pub silent_wifi_transfers: u32,
    /// The next USB switches are carried out, but answered without a state (`MCU&USB`).
    pub stateless_usb_replies: u32,
    /// USB switches are answered with the current state but never carried out.
    pub stuck_usb: bool,
    /// The next `APP&GET&USB` queries get no answer.
    pub silent_usb_queries: u32,
    /// The device answers nothing, though the link stays up.
    pub mute: bool,
    /// Looking for the device fails, as with Bluetooth off.
    pub adapter_off: bool,
    /// The next command that starts with this never goes out, and writing it fails after
    /// 10 s, as over Bluetooth.
    pub stuck_command: Option<String>,
    /// The next lists of dates (`LIST_DIRS`) end without their `MCU&DIRS_SUM&<n>` line.
    pub truncated_dates: u32,
}

/// How a scripted WiFi transfer ends early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WifiReset {
    /// Bytes of the file sent first.
    pub after_bytes: u64,
    /// A reset (an error on read) rather than a clean close.
    pub abort: bool,
}

#[derive(Debug, Clone)]
struct SimRecording {
    data: Vec<u8>,
    duration_s: u32,
}

#[derive(Debug)]
struct ConnState {
    id: u64,
    events: mpsc::UnboundedSender<LinkEvent>,
    authenticated: bool,
    audio_subscribed: bool,
}

#[derive(Debug, Default)]
struct Transfer {
    id: u64,
    data: Vec<u8>,
    switched: bool,
}

#[derive(Debug)]
struct State {
    address: String,
    name: String,
    key: Option<String>,
    firmware: String,
    wifi_firmware: String,
    battery: u8,
    free_mb: u64,
    total_mb: u64,
    usb: bool,
    clock: Option<String>,
    device_clock: recorder::Clock,
    mode: Mode,
    recorder: Option<recorder::Recorder>,
    advertising: bool,
    rssi: i16,
    neighbours: Vec<Advertisement>,
    recordings: BTreeMap<(String, String), SimRecording>,
    conn: Option<ConnState>,
    next_id: u64,
    commands: Vec<String>,
    faults: Faults,
    transfer: Option<Transfer>,
    wifi: wifi::ApState,
}

impl State {
    fn reply(&self, text: &str) {
        if let Some(conn) = &self.conn {
            for _ in 0..self.faults.reply_copies.max(1) {
                let _ = conn.events.send(LinkEvent::Reply(text.as_bytes().to_vec()));
            }
        }
    }

    fn audio(&self, packet: Vec<u8>) {
        if let Some(conn) = &self.conn {
            let _ = conn.events.send(LinkEvent::Audio(packet));
        }
    }

    fn drop_link(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.events.send(LinkEvent::Disconnected);
        }
        self.transfer = None;
    }

    fn conn_id(&self) -> Option<u64> {
        self.conn.as_ref().map(|c| c.id)
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

/// A simulated Pocket. Cheap to clone; clones share the device.
#[derive(Debug, Clone)]
pub struct SimulatedPocket {
    state: Arc<Mutex<State>>,
}

impl Default for SimulatedPocket {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedPocket {
    /// The address the simulated device advertises under.
    pub const ADDRESS: &'static str = "SIM-POCKET-0001";
    /// The session key a new simulator is paired with.
    pub const KEY: &'static str = "SIMKEY0123456789";

    /// A device on firmware 1.8.9, paired with [`KEY`](Self::KEY), with no recordings.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                address: Self::ADDRESS.to_owned(),
                name: "PKT01_GREY_SIM00001".to_owned(),
                key: Some(Self::KEY.to_owned()),
                firmware: "1.8.9".to_owned(),
                wifi_firmware: "V9".to_owned(),
                battery: 80,
                free_mb: 60_846,
                total_mb: 61_032,
                usb: false,
                clock: None,
                device_clock: recorder::Clock::default(),
                mode: Mode::Conversation,
                recorder: None,
                advertising: true,
                rssi: -60,
                neighbours: Vec::new(),
                recordings: BTreeMap::new(),
                conn: None,
                next_id: 0,
                commands: Vec::new(),
                faults: Faults::default(),
                transfer: None,
                wifi: wifi::ApState::default(),
            })),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Sets the firmware version.
    #[must_use]
    pub fn with_firmware(self, firmware: &str) -> Self {
        firmware.clone_into(&mut self.state().firmware);
        self
    }

    /// Sets the battery percentage.
    #[must_use]
    pub fn with_battery(self, percent: u8) -> Self {
        self.state().battery = percent;
        self
    }

    /// Another device advertising nearby, seen by scans but never connected to.
    #[must_use]
    pub fn with_neighbour(self, advertisement: Advertisement) -> Self {
        self.state().neighbours.push(advertisement);
        self
    }

    /// A device fresh from a hardware reset: it takes the first key it is sent.
    #[must_use]
    pub fn reset(self) -> Self {
        self.state().key = None;
        self
    }

    /// Pairs the device with `key`.
    #[must_use]
    pub fn with_key(self, key: &str) -> Self {
        self.state().key = Some(key.to_owned());
        self
    }

    /// Pairs the device with `key` from now on, as another app would.
    pub fn set_key(&self, key: &str) {
        self.state().key = Some(key.to_owned());
    }

    /// Adds a recording of `seconds` of generated MP3 audio.
    #[must_use]
    pub fn with_recording(self, date: &str, name: &str, seconds: u32) -> Self {
        self.add_recording(date, name, mp3_audio(seconds));
        self
    }

    /// Adds a recording with the given file contents; its listed duration is the size at
    /// 4000 bytes per second, rounded down.
    pub fn add_recording(&self, date: &str, name: &str, data: Vec<u8>) {
        let duration_s = (data.len() as u64 / BYTES_PER_SECOND) as u32;
        self.add_recording_listed_as(date, name, data, duration_s);
    }

    /// Adds a recording listed with `duration_s`, whatever its size. Names are not
    /// validated, so unsafe ones can be tested.
    pub fn add_recording_listed_as(&self, date: &str, name: &str, data: Vec<u8>, duration_s: u32) {
        self.state().recordings.insert(
            (date.to_owned(), name.to_owned()),
            SimRecording { data, duration_s },
        );
    }

    /// The contents of a recording on the device.
    pub fn recording(&self, date: &str, name: &str) -> Option<Vec<u8>> {
        self.state()
            .recordings
            .get(&(date.to_owned(), name.to_owned()))
            .map(|r| r.data.clone())
    }

    /// `date/name` of every recording on the device.
    pub fn recording_ids(&self) -> Vec<String> {
        self.state()
            .recordings
            .keys()
            .map(|(d, n)| format!("{d}/{n}"))
            .collect()
    }

    /// The key the device accepts, if it has one.
    pub fn key(&self) -> Option<String> {
        self.state().key.clone()
    }

    /// What the clock was last set to (`YYYYMMDDHHmmss`).
    pub fn clock(&self) -> Option<String> {
        self.state().clock.clone()
    }

    /// Whether USB mass storage is on.
    pub fn usb(&self) -> bool {
        self.state().usb
    }

    /// Whether the device advertises (it stops while connected, or out of range).
    pub fn set_advertising(&self, advertising: bool) {
        self.state().advertising = advertising;
    }

    /// Sets the signal strength scans report, in dBm (-60 unless set).
    pub fn set_rssi(&self, dbm: i16) {
        self.state().rssi = dbm;
    }

    /// Every command received, in order, as written (`APP&…`).
    pub fn commands(&self) -> Vec<String> {
        self.state().commands.clone()
    }

    /// True while something is connected.
    pub fn is_connected(&self) -> bool {
        self.state().conn.is_some()
    }

    /// Changes the scripted faults.
    pub fn faults(&self, change: impl FnOnce(&mut Faults)) {
        change(&mut self.state().faults);
    }

    /// Drops the current connection, as walking out of range would.
    pub fn drop_link(&self) {
        self.state().drop_link();
    }

    /// The access point's current status code.
    pub fn wifi_status(&self) -> WifiStatus {
        self.state().wifi.status
    }

    /// How many times the access point was raised.
    pub fn ap_starts(&self) -> u32 {
        self.state().wifi.starts
    }

    /// The WiFi transfer socket of this device.
    pub fn dialer(&self) -> SimDialer {
        SimDialer::new(self.clone())
    }

    /// This machine's WiFi, joining this device's access point.
    pub fn host_wifi(&self) -> SimHostWifi {
        SimHostWifi::new(self.clone())
    }

    fn advertisement(state: &State) -> Advertisement {
        Advertisement {
            address: state.address.clone(),
            name: Some(state.name.clone()),
            rssi: Some(state.rssi),
        }
    }

    fn handle(&self, conn_id: u64, payload: &[u8]) -> std::result::Result<(), LinkError> {
        let text = String::from_utf8_lossy(payload).into_owned();
        let mut state = self.state();
        if state.conn_id() != Some(conn_id) {
            return Err(LinkError::new("not connected"));
        }
        state.commands.push(text.clone());
        let Some(command) = text.strip_prefix(COMMAND_PREFIX) else {
            return Ok(());
        };
        let authenticated = state.conn.as_ref().is_some_and(|c| c.authenticated);
        if let Some(key) = command.strip_prefix("SK&") {
            self.login(&mut state, conn_id, key);
        } else if authenticated && !state.faults.mute {
            self.command(&mut state, conn_id, command);
        }
        Ok(())
    }

    fn login(&self, state: &mut State, conn_id: u64, key: &str) {
        if state.faults.silent_logins > 0 {
            state.faults.silent_logins -= 1;
            return;
        }
        match state.key.clone() {
            None => {
                state.key = Some(key.to_owned());
                if let Some(conn) = &mut state.conn {
                    conn.authenticated = true;
                }
                state.reply("MCU&SK&OK");
                state.reply("MCU&WIFIO");
                if !state.faults.keep_link_after_pairing {
                    let sim = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        let mut state = sim.state();
                        if state.conn_id() == Some(conn_id) {
                            state.drop_link();
                        }
                    });
                }
            }
            Some(expected) if expected == key => {
                if let Some(conn) = &mut state.conn {
                    conn.authenticated = true;
                }
                state.reply("MCU&SK&OK");
                state.announce_recording();
            }
            Some(_) => {
                state.reply("MCU&SK&ERR");
                state.drop_link();
            }
        }
    }

    fn command(&self, state: &mut State, conn_id: u64, command: &str) {
        let (name, rest) = command.split_once('&').unwrap_or((command, ""));
        match (name, rest) {
            ("BAT", _) => state.reply(&format!("MCU&BAT&{}", state.battery)),
            ("FW", _) => state.reply(&format!("MCU&FW&{}", state.firmware)),
            ("WF", _) => state.reply(&format!("MCU&WF&{}", state.wifi_firmware)),
            ("SPACE", _) => {
                state.reply(&format!(
                    "MCU&SPA&{:06}&{:06}",
                    state.free_mb, state.total_mb
                ));
            }
            ("STE", _) => {
                let code = match state.device_state() {
                    crate::types::DeviceState::Recording => 1,
                    crate::types::DeviceState::Paused => 2,
                    _ => 0,
                };
                state.reply(&format!("MCU&STE&{code}"));
            }
            ("MAC", _) => state.reply("MCU&MAC&A1B2C3D4E5F6"),
            ("REC", _) => state.reply(&format!("MCU&REC&{}", state.mode.code())),
            ("STA", _) => self.start_recording(state),
            ("PAU", _) => Self::pause_recording(state),
            ("RESU", _) => Self::resume_recording(state),
            ("STO", _) => Self::stop_recording(state),
            ("VER" | "FEAT", _) => state.reply("MCU&UNKNOWN"),
            ("T", when) => {
                if let Ok(civil) = jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", when)
                    && let Ok(at) = civil.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                {
                    state.device_clock = recorder::Clock::new(at.timestamp());
                }
                state.clock = Some(when.to_owned());
                state.reply("MCU&T&OK");
            }
            ("GET", "USB") => {
                if state.faults.silent_usb_queries > 0 {
                    state.faults.silent_usb_queries -= 1;
                } else {
                    state.reply(&format!("MCU&USB&{}", u8::from(state.usb)));
                }
            }
            ("USB", flag) => {
                if !state.faults.stuck_usb {
                    state.usb = flag == "1";
                }
                if state.faults.stateless_usb_replies > 0 {
                    state.faults.stateless_usb_replies -= 1;
                    state.reply("MCU&USB");
                } else {
                    state.reply(&format!("MCU&USB&{}", u8::from(state.usb)));
                }
            }
            ("LIST_DIRS", _) => {
                let mut dates: Vec<&String> = state.recordings.keys().map(|(d, _)| d).collect();
                dates.dedup();
                let lines: Vec<String> = dates.iter().map(|d| format!("MCU&DIRS&{d}")).collect();
                let count = lines.len();
                for line in lines {
                    state.reply(&line);
                }
                if state.faults.truncated_dates > 0 {
                    state.faults.truncated_dates -= 1;
                } else {
                    state.reply(&format!("MCU&DIRS_SUM&{count:03}"));
                }
            }
            ("LIST", date) => {
                let lines: Vec<String> = state
                    .recordings
                    .iter()
                    .filter(|((d, _), _)| d == date)
                    .map(|((d, n), r)| format!("MCU&F&{d}&{n}&{}", r.duration_s))
                    .collect();
                let count = lines.len();
                for line in lines {
                    state.reply(&line);
                }
                if state.faults.complete_listings_first > 0 {
                    state.faults.complete_listings_first -= 1;
                    state.reply(&format!("MCU&LIST&{count:03}"));
                } else if state.faults.truncated_listings > 0 {
                    state.faults.truncated_listings -= 1;
                } else {
                    state.reply(&format!("MCU&LIST&{count:03}"));
                }
            }
            ("D", id) => {
                if state.faults.ignored_deletes > 0 {
                    state.faults.ignored_deletes -= 1;
                } else if let Some((date, name)) = id.split_once('&') {
                    state.recordings.remove(&(date.to_owned(), name.to_owned()));
                }
                state.reply("MCU&D");
            }
            ("U", "WIFI") => wifi::switch_to_wifi(self, state, conn_id),
            ("U", id) => self.start_transfer(state, conn_id, id),
            ("WIFIO", _) => wifi::raise_ap(self, state),
            ("WIFIC", _) => wifi::lower_ap(state),
            ("WIFI", _) => {
                let password: String = state
                    .key
                    .clone()
                    .unwrap_or_default()
                    .chars()
                    .take(8)
                    .collect();
                state.reply(&format!("MCU&WIFI&{}&{password}", state.name));
            }
            ("WIFIS", _) => state.reply(&format!("MCU&WIFIS&{}", u8::from(state.wifi.status))),
            ("WPING", _) => state.reply("MCU&WPING"),
            _ => {}
        }
    }

    fn start_transfer(&self, state: &mut State, conn_id: u64, id: &str) {
        let data = id
            .split_once('&')
            .and_then(|(d, n)| state.recordings.get(&(d.to_owned(), n.to_owned())))
            .map(|r| r.data.clone())
            .unwrap_or_default();
        if state.faults.unannounced_transfers > 0 {
            state.faults.unannounced_transfers -= 1;
        } else {
            // Firmware 1.8.9 counts the duplicated closing notifications in the size.
            let duplicates = if state.faults.duplicate_block_tails {
                data.len() / BLE_BLOCK_SIZE * (BLE_BLOCK_SIZE % 244)
            } else {
                0
            };
            state.reply(&format!("MCU&U&{}", data.len() + duplicates));
        }
        let subscribed = state.conn.as_ref().is_some_and(|c| c.audio_subscribed);
        if data.is_empty() || !subscribed {
            state.reply("MCU&OFF");
            return;
        }
        let transfer_id = state.next_id();
        state.transfer = Some(Transfer {
            id: transfer_id,
            data: data.clone(),
            switched: false,
        });
        let drop_after = state.faults.drop_link_after.pop_front();
        let stall_after = state.faults.stall_after.pop_front();
        let duplicate = state.faults.duplicate_block_tails;
        let sim = self.clone();
        tokio::spawn(async move {
            sim.stream_ble(
                conn_id,
                transfer_id,
                &data,
                duplicate,
                drop_after,
                stall_after,
            )
            .await;
        });
    }

    async fn stream_ble(
        &self,
        conn_id: u64,
        transfer_id: u64,
        data: &[u8],
        duplicate: bool,
        drop_after: Option<u64>,
        stall_after: Option<u64>,
    ) {
        let mut sent = 0u64;
        for block in data.chunks(BLE_BLOCK_SIZE) {
            let mut packets: Vec<&[u8]> = block.chunks(244).collect();
            if duplicate
                && block.len() == BLE_BLOCK_SIZE
                && let Some(last) = packets.last().copied()
            {
                packets.push(last);
            }
            for packet in packets {
                {
                    let mut state = self.state();
                    let current = state.transfer.as_ref().map(|t| (t.id, t.switched));
                    if state.conn_id() != Some(conn_id) || current != Some((transfer_id, false)) {
                        return;
                    }
                    if drop_after.is_some_and(|limit| sent >= limit) {
                        state.drop_link();
                        return;
                    }
                    if stall_after.is_some_and(|limit| sent >= limit) {
                        return;
                    }
                    state.audio(packet.to_vec());
                }
                sent += packet.len() as u64;
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(BLE_BLOCK_INTERVAL).await;
        }
        let mut state = self.state();
        if state.conn_id() == Some(conn_id)
            && state.transfer.as_ref().map(|t| (t.id, t.switched)) == Some((transfer_id, false))
        {
            state.transfer = None;
            state.reply("MCU&OFF");
        }
    }
}

impl Transport for SimulatedPocket {
    type Link = SimLink;

    async fn scan(&self, duration: Duration) -> Result<Vec<Advertisement>> {
        tokio::time::sleep(duration).await;
        let state = self.state();
        let mut found = state.neighbours.clone();
        if state.advertising && state.conn.is_none() {
            found.insert(0, Self::advertisement(&state));
        }
        Ok(found)
    }

    async fn find(&self, address: &str, _timeout: Duration) -> Result<Option<Advertisement>> {
        let state = self.state();
        if state.faults.adapter_off {
            return Err(crate::Error::NoAdapter("Bluetooth is off".into()));
        }
        let visible = state.advertising && state.conn.is_none();
        Ok((visible && state.address.eq_ignore_ascii_case(address))
            .then(|| Self::advertisement(&state)))
    }

    async fn connect(&self, address: &str, _timeout: Duration) -> Result<(SimLink, LinkEvents)> {
        let delay = self.state().faults.connect_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let mut state = self.state();
        if state.faults.failed_connects > 0 {
            state.faults.failed_connects -= 1;
            return Err(LinkError::new("simulated connection failure").into());
        }
        if !state.advertising
            || state.conn.is_some()
            || !state.address.eq_ignore_ascii_case(address)
        {
            return Err(Error::DeviceNotFound {
                address: address.to_owned(),
            });
        }
        let (events, receiver) = mpsc::unbounded_channel();
        let id = state.next_id();
        state.conn = Some(ConnState {
            id,
            events,
            authenticated: false,
            audio_subscribed: false,
        });
        Ok((
            SimLink {
                sim: self.clone(),
                id,
            },
            receiver,
        ))
    }
}

/// One connection to a [`SimulatedPocket`].
#[derive(Debug)]
pub struct SimLink {
    sim: SimulatedPocket,
    id: u64,
}

impl Link for SimLink {
    async fn write_command(&self, payload: &[u8]) -> std::result::Result<(), LinkError> {
        let stuck = self
            .sim
            .state()
            .faults
            .stuck_command
            .take_if(|command| payload.starts_with(command.as_bytes()));
        if stuck.is_some() {
            tokio::time::sleep(Duration::from_secs(10)).await;
            return Err(LinkError::new("a command did not go out within 10s"));
        }
        self.sim.handle(self.id, payload)
    }

    async fn set_audio_subscription(&self, subscribed: bool) -> std::result::Result<(), LinkError> {
        let mut state = self.sim.state();
        match &mut state.conn {
            Some(conn) if conn.id == self.id => {
                conn.audio_subscribed = subscribed;
                Ok(())
            }
            _ => Err(LinkError::new("not connected")),
        }
    }

    async fn disconnect(&self) -> std::result::Result<(), LinkError> {
        let mut state = self.sim.state();
        if state.conn_id() == Some(self.id) {
            state.conn = None;
            state.transfer = None;
        }
        Ok(())
    }
}
