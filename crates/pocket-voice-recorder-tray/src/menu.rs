//! The words in the menu and what it lets you do, from a [`Snapshot`].

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};
use pocket_voice_recorder::agent::{
    AgentStatus, DeviceInfo, LinkStatus, OnDevice, RecordingStatus, Work,
};

use pocket_voice_recorder::{Firmware, Mode, Recording};

use crate::history::{self, Entry};
use crate::icon::{Face, Look};

/// Seconds of audio waiting on the Pocket from which WiFi is offered in a notification:
/// an hour takes Bluetooth over five minutes.
const BIG_S: u64 = 3600;
/// Bytes per second over Bluetooth and over WiFi, as measured on firmware 1.8 with a Mac.
const BLUETOOTH_RATE: u64 = 44_000;
const WIFI_RATE: u64 = 800_000;
/// Seconds it takes to move this Mac onto the Pocket's network and back.
const WIFI_SWITCH_S: u64 = 35;

/// Everything the menu shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// What the agent knows.
    pub status: AgentStatus,
    /// The device as last seen in an earlier run, until the agent sees it.
    pub remembered: Option<DeviceInfo>,
    /// What came in recently.
    pub history: Vec<Entry>,
    /// Why the agent is not running, if it is not.
    pub problem: Option<String>,
}

impl Snapshot {
    /// The device as last seen, in this run or before.
    pub fn device(&self) -> Option<&DeviceInfo> {
        self.status.device.as_ref().or(self.remembered.as_ref())
    }

    pub fn connected(&self) -> bool {
        matches!(self.status.link, LinkStatus::Connected { .. })
    }

    /// The recording under way, while connected.
    pub fn recording(&self) -> Option<&RecordingStatus> {
        self.status.recording.as_ref()
    }
}

/// The recordings on the Pocket not downloaded yet.
fn waiting(status: &AgentStatus) -> Vec<&Recording> {
    status
        .on_device
        .iter()
        .flatten()
        .filter(|listed| !listed.downloaded)
        .map(|listed| &listed.recording)
        .collect()
}

/// What waits on the Pocket, if it can be downloaded over WiFi now.
fn waiting_for_wifi(status: &AgentStatus) -> Option<Vec<&Recording>> {
    let can = matches!(status.link, LinkStatus::Connected { .. })
        && status.recording.is_none()
        && status
            .device
            .as_ref()
            .and_then(|device| device.firmware.as_deref())
            .is_some_and(|firmware| Firmware::new(firmware).wifi_transfer_known());
    let waiting = waiting(status);
    (can && !waiting.is_empty()).then_some(waiting)
}

fn bytes_of(recordings: &[&Recording]) -> u64 {
    recordings.iter().map(|r| r.estimated_bytes()).sum()
}

/// `about 2 min`, never less than one.
fn about_minutes(seconds: u64) -> String {
    format!("about {} min", (seconds + 30).div_euclid(60).max(1))
}

fn wifi_minutes(recordings: &[&Recording]) -> String {
    about_minutes(WIFI_SWITCH_S + bytes_of(recordings) / WIFI_RATE)
}

/// The WiFi item's text, and whether it can be clicked.
pub fn wifi_item(status: &AgentStatus) -> (String, bool) {
    match waiting_for_wifi(status) {
        Some(waiting) => (
            format!(
                "Download {} over WiFi ({} offline)",
                waiting.len(),
                wifi_minutes(&waiting)
            ),
            true,
        ),
        None => ("Download over WiFi".into(), false),
    }
}

/// An offer to download over WiFi what would take Bluetooth long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiOffer {
    pub title: String,
    pub body: String,
    /// The recordings it is about.
    pub names: Vec<String>,
}

pub fn wifi_offer(status: &AgentStatus) -> Option<WifiOffer> {
    let waiting = waiting_for_wifi(status)?;
    let seconds: u64 = waiting.iter().map(|r| u64::from(r.duration_s)).sum();
    if seconds < BIG_S {
        return None;
    }
    let audio = clock(u32::try_from(seconds).unwrap_or(u32::MAX));
    Some(WifiOffer {
        title: match waiting.len() {
            1 => format!("A long recording is on the Pocket ({audio})"),
            n => format!("{n} recordings are on the Pocket ({audio})"),
        },
        body: format!(
            "Click to download over WiFi: {}, with this Mac offline meanwhile. Otherwise \
             Bluetooth takes {}.",
            wifi_minutes(&waiting),
            about_minutes(bytes_of(&waiting) / BLUETOOTH_RATE)
        ),
        names: waiting.iter().map(|r| r.name().to_string()).collect(),
    })
}

/// The icon for what is known.
pub fn face(snapshot: &Snapshot) -> Face {
    let level = snapshot.device().and_then(|d| d.battery);
    let look = match snapshot.recording() {
        Some(recording) if recording.paused => Look::Paused,
        Some(_) => Look::Recording,
        None if snapshot.connected() => Look::Idle,
        None => Look::Offline,
    };
    Face { level, look }
}

/// The text beside the icon: the recording's time.
pub fn title(snapshot: &Snapshot, now: Timestamp) -> Option<String> {
    let recording = snapshot.recording()?;
    let time = clock(recording.elapsed_at(now));
    Some(if recording.paused {
        format!("\u{275a}\u{275a} {time}")
    } else {
        time
    })
}

/// The menu's first line.
pub fn headline(snapshot: &Snapshot, now: Timestamp) -> String {
    if let Some(problem) = &snapshot.problem {
        return format!("Pocket: {}", shorten(problem, 60));
    }
    if let Some(recording) = snapshot.recording() {
        let time = clock(recording.elapsed_at(now));
        return if recording.paused {
            format!("Paused at {time}")
        } else {
            format!("Recording {time}")
        };
    }
    if snapshot.status.work.is_over_wifi() {
        return "Pocket: downloading over its WiFi".into();
    }
    match &snapshot.status.link {
        LinkStatus::Starting | LinkStatus::Connecting => "Pocket: connecting...".into(),
        LinkStatus::Connected { .. } => "Pocket: connected".into(),
        LinkStatus::Searching { .. } => "Pocket: not in range".into(),
        LinkStatus::Released => "Pocket: disconnected, the phone app can connect".into(),
        LinkStatus::KeyRefused => "Pocket: the session key was refused".into(),
        LinkStatus::Busy { holder } => format!("Pocket: in use by {}", shorten(holder, 40)),
        LinkStatus::Unavailable { reason } => format!("Pocket: {}", shorten(reason, 60)),
        other => format!("Pocket: {other:?}"),
    }
}

/// The recording under way: its name and mode, and its live copy.
pub fn recording_lines(snapshot: &Snapshot) -> Option<(String, String)> {
    let recording = snapshot.recording()?;
    let mode = match snapshot.device().and_then(|d| d.mode.as_ref()) {
        Some(Mode::Call) => ", call",
        Some(Mode::Conversation) => ", conversation",
        _ => "",
    };
    let name = format!("{}{mode}", recording.name);
    let mut live = match recording.live_bytes {
        0 => "Live copy: nothing yet".to_owned(),
        bytes => format!("Live copy: {}", size_bytes(bytes)),
    };
    if recording.partial {
        live.push_str(", from partway through");
    }
    Some((name, live))
}

/// Battery and free space, e.g. `Battery 82%, 58.2 GB free of 59.6 GB`.
pub fn battery_and_storage(device: &DeviceInfo) -> String {
    let battery = device
        .battery
        .map_or_else(|| "Battery unknown".to_owned(), |b| format!("Battery {b}%"));
    match (device.free_mb, device.total_mb) {
        (Some(free), Some(total)) => {
            format!("{battery}, {} free of {}", size_mb(free), size_mb(total))
        }
        _ => battery,
    }
}

/// The side switch, USB and firmware.
pub fn details(device: &DeviceInfo) -> Option<String> {
    let parts: Vec<String> = [
        device.mode.as_ref().map(|m| format!("{m} mode")),
        device
            .usb
            .map(|on| format!("USB storage {}", if on { "on" } else { "off" })),
        device.firmware.as_ref().map(|f| format!("firmware {f}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        return None;
    }
    let mut line = parts.join(", ");
    line[..1].make_ascii_uppercase();
    Some(line)
}

/// How long it has been connected, or when it was last around.
pub fn seen(snapshot: &Snapshot, now: Timestamp) -> String {
    match (&snapshot.status.link, snapshot.device()) {
        (LinkStatus::Connected { since }, _) => format!("Connected for {}", duration(*since, now)),
        (LinkStatus::Searching { next_try_at }, device) => {
            let wait = next_try_at.duration_since(now).as_secs().max(0);
            let seen = device.map_or_else(
                || "never seen".to_owned(),
                |d| format!("last seen {}", ago(d.seen_at, now)),
            );
            format!("Looking again in {wait}s, {seen}")
        }
        (_, Some(device)) => format!("Last seen {}", ago(device.seen_at, now)),
        (_, None) => "Never seen".into(),
    }
}

fn percent(received: u64, size: Option<u64>) -> String {
    match size {
        Some(size) if size > 0 => format!(", {}%", received * 100 / size),
        _ => String::new(),
    }
}

/// What the agent is doing, or how the last sync went.
pub fn activity(snapshot: &Snapshot, now: Timestamp) -> String {
    match &snapshot.status.work {
        Work::Listing => return "Reading the Pocket...".into(),
        Work::Downloading {
            index,
            total,
            received,
            size,
            ..
        } => {
            let progress = percent(*received, *size);
            return format!("Downloading {index} of {total}{progress}...");
        }
        Work::JoiningWifi => return "Joining the Pocket's WiFi...".into(),
        Work::DownloadingOverWifi {
            index,
            total,
            received,
            size,
            ..
        } => {
            let progress = percent(*received, *size);
            return format!("Downloading {index} of {total} over WiFi{progress}...");
        }
        Work::Deleting => return "Deleting downloaded recordings from the Pocket...".into(),
        _ => {}
    }
    let Some(sync) = &snapshot.status.last_sync else {
        return "Not synced yet".into();
    };
    let when = format!(" ({})", ago(sync.at, now));
    if let Some(error) = &sync.error {
        return format!("Sync failed: {}{when}", shorten(error, 60));
    }
    let mut parts = Vec::new();
    match sync.saved {
        0 if sync.failed == 0 => parts.push("Up to date".to_owned()),
        0 => {}
        1 => parts.push("Downloaded 1 recording".to_owned()),
        n => parts.push(format!("Downloaded {n} recordings")),
    }
    if sync.failed > 0 {
        parts.push(format!("{} failed", sync.failed));
    }
    if sync.deleted > 0 {
        parts.push(format!("{} deleted from the Pocket", sync.deleted));
    }
    format!("{}{when}", parts.join(", "))
}

/// The tooltip.
pub fn tooltip(snapshot: &Snapshot, now: Timestamp) -> String {
    format!("{}\n{}", headline(snapshot, now), activity(snapshot, now))
}

/// One recording on the device, e.g. `Today 18:10, 0:58 (downloaded)`.
pub fn on_device_line(item: &OnDevice, now: Timestamp, tz: &TimeZone) -> String {
    let recording = &item.recording;
    let at = history::recorded_at(recording.name().as_str());
    let when = at.map_or_else(|| recording.name().to_string(), |at| when(at, now, tz));
    let mut line = format!("{when}, {}", clock(recording.duration_s));
    if item.downloaded {
        line.push_str(" (downloaded)");
    }
    line
}

/// What to ask before deleting a recording from the device: the question, and what the
/// answer costs.
pub fn delete_question(
    recording: &Recording,
    downloaded: bool,
    now: Timestamp,
    tz: &TimeZone,
) -> (String, String) {
    let line = on_device_line(
        &OnDevice {
            recording: recording.clone(),
            downloaded: false,
        },
        now,
        tz,
    );
    let cost = if downloaded {
        "It was downloaded to this Mac. Deleting it from the Pocket can't be undone."
    } else {
        "It has not been downloaded, so this may be the only copy. This can't be undone."
    };
    (
        format!("Delete the recording from the Pocket? ({line})"),
        cost.to_owned(),
    )
}

/// One line of the history, e.g. `Today 18:10, 0:58`.
pub fn history_line(entry: &Entry, now: Timestamp, tz: &TimeZone) -> String {
    let at = entry.recorded_at.unwrap_or(entry.downloaded_at);
    format!("{}, {}", when(at, now, tz), clock(entry.duration_s))
}

/// What can be done now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "one flag per menu item, each enabled or not"
)]
pub struct Enabled {
    pub start: bool,
    pub pause: bool,
    pub resume: bool,
    pub stop: bool,
    pub sync: bool,
    pub clock: bool,
    pub usb: bool,
    pub on_device: bool,
}

pub fn enabled(snapshot: &Snapshot) -> Enabled {
    if !snapshot.connected() {
        return Enabled::default();
    }
    let recording = snapshot.recording();
    let paused = recording.is_some_and(|r| r.paused);
    let idle_work = snapshot.status.work == Work::Idle;
    Enabled {
        start: recording.is_none(),
        pause: recording.is_some() && !paused,
        resume: paused,
        stop: recording.is_some(),
        sync: idle_work && recording.is_none(),
        clock: recording.is_none(),
        usb: recording.is_none(),
        on_device: snapshot.status.on_device.is_some(),
    }
}

/// Whether USB mass storage is on, as last reported.
pub fn usb_on(snapshot: &Snapshot) -> bool {
    snapshot.device().and_then(|d| d.usb) == Some(true)
}

/// What the connection item does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAction {
    /// Let go of the Pocket, so the phone app can connect.
    Release,
    /// Look for the Pocket now, after a release or between tries.
    Reconnect,
}

/// The connection item's text and what a click does; `None` while the first look is under
/// way, when there is nothing to offer.
pub fn link_action(link: &LinkStatus) -> Option<(&'static str, LinkAction)> {
    match link {
        LinkStatus::Connected { .. } | LinkStatus::Connecting => Some((
            "Disconnect, so the phone app can connect",
            LinkAction::Release,
        )),
        LinkStatus::Released
        | LinkStatus::Searching { .. }
        | LinkStatus::KeyRefused
        | LinkStatus::Busy { .. }
        | LinkStatus::Unavailable { .. } => Some(("Reconnect", LinkAction::Reconnect)),
        // `Starting`, and any state added later.
        _ => None,
    }
}

/// Whether the app opens at login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginItem {
    /// Not an app bundle, or a macOS before 13.
    Unavailable,
    Off,
    On,
    /// Asked for, but waiting for the user to allow it in System Settings.
    NeedsApproval,
}

/// The "Open at login" item: its text, whether it can be clicked, and its check.
pub fn login_item(state: LoginItem) -> (&'static str, bool, bool) {
    match state {
        LoginItem::Unavailable => ("Open at login (needs the app bundle)", false, false),
        LoginItem::Off => ("Open at login", true, false),
        LoginItem::On => ("Open at login", true, true),
        LoginItem::NeedsApproval => ("Open at login (allow it in System Settings)", true, true),
    }
}

/// Seconds as m:ss, or h:mm:ss from an hour.
pub fn clock(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `Today 18:10`, `Yesterday 09:00`, `Thursday 09:00`, `20 Nov 09:00`.
fn when(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let when = at.to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let day = if when.date() == today {
        "Today".to_owned()
    } else if today.yesterday().is_ok_and(|y| when.date() == y) {
        "Yesterday".to_owned()
    } else if when.date() > today.saturating_sub(6.days()) {
        when.strftime("%A").to_string()
    } else {
        when.strftime("%-d %b").to_string()
    };
    format!("{day} {}", when.strftime("%H:%M"))
}

fn size_mb(mb: u64) -> String {
    if mb >= 1024 {
        format!("{:.1} GB", mb as f64 / 1024.0)
    } else {
        format!("{mb} MB")
    }
}

fn size_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// `12 min`, `3 h 5 min`, `2 days`.
fn duration(since: Timestamp, now: Timestamp) -> String {
    let seconds = now.duration_since(since).as_secs().max(0);
    match seconds {
        0..60 => "less than a minute".into(),
        60..3600 => format!("{} min", seconds / 60),
        3600..86_400 => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
        86_400..172_800 => "1 day".into(),
        _ => format!("{} days", seconds / 86_400),
    }
}

/// `just now`, `12 min ago`, `3 h ago`, `2 days ago`.
pub fn ago(then: Timestamp, now: Timestamp) -> String {
    let seconds = now.duration_since(then).as_secs().max(0);
    match seconds {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "1 day ago".into(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

fn shorten(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= max {
        line.to_owned()
    } else {
        let cut: String = line.chars().take(max - 3).collect();
        format!("{cut}...")
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pocket_voice_recorder::RecordingId;
    use pocket_voice_recorder::agent::SyncSummary;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn device() -> DeviceInfo {
        DeviceInfo {
            seen_at: at("2026-12-07T17:00:00Z"),
            battery: Some(82),
            free_mb: Some(59_600),
            total_mb: Some(61_032),
            firmware: Some("1.8.9".into()),
            usb: Some(false),
            mode: Some(Mode::Call),
            state: None,
        }
    }

    fn connected() -> Snapshot {
        let mut snapshot = Snapshot::default();
        snapshot.status.link = LinkStatus::Connected {
            since: at("2026-12-07T17:00:00Z"),
        };
        snapshot.status.device = Some(device());
        snapshot
    }

    fn recording(paused: bool) -> RecordingStatus {
        RecordingStatus {
            name: "PH261207174500".into(),
            paused,
            elapsed_s: 75,
            as_of: at("2026-12-07T17:46:15Z"),
            live_bytes: 3 * 1024 * 1024 / 2,
            live_path: None,
            partial: false,
        }
    }

    #[test]
    fn the_icon_follows_the_link_the_recording_and_the_battery() {
        let mut snapshot = Snapshot::default();
        assert_eq!(
            face(&snapshot),
            Face {
                level: None,
                look: Look::Offline
            }
        );
        snapshot.remembered = Some(device());
        assert_eq!(face(&snapshot).level, Some(82), "remembered from before");
        let mut snapshot = connected();
        assert_eq!(face(&snapshot).look, Look::Idle);
        snapshot.status.recording = Some(recording(false));
        assert_eq!(face(&snapshot).look, Look::Recording);
        snapshot.status.recording = Some(recording(true));
        assert_eq!(face(&snapshot).look, Look::Paused);
    }

    #[test]
    fn the_title_is_the_recordings_time() {
        let now = at("2026-12-07T17:47:00Z");
        let mut snapshot = connected();
        assert_eq!(title(&snapshot, now), None);
        snapshot.status.recording = Some(recording(false));
        assert_eq!(title(&snapshot, now).unwrap(), "2:00");
        assert_eq!(headline(&snapshot, now), "Recording 2:00");
        snapshot.status.recording = Some(recording(true));
        assert_eq!(title(&snapshot, now).unwrap(), "\u{275a}\u{275a} 1:15");
        assert_eq!(headline(&snapshot, now), "Paused at 1:15");
        let (name, live) = recording_lines(&snapshot).unwrap();
        assert_eq!(name, "PH261207174500, call");
        assert_eq!(live, "Live copy: 1.5 MB");
    }

    #[test]
    fn headlines_say_where_the_link_is() {
        let now = at("2026-12-07T18:00:00Z");
        let mut snapshot = Snapshot::default();
        let cases = [
            (LinkStatus::Starting, "Pocket: connecting..."),
            (
                LinkStatus::Searching {
                    next_try_at: at("2026-12-07T18:00:25Z"),
                },
                "Pocket: not in range",
            ),
            (
                LinkStatus::Released,
                "Pocket: disconnected, the phone app can connect",
            ),
            (
                LinkStatus::KeyRefused,
                "Pocket: the session key was refused",
            ),
            (
                LinkStatus::Busy {
                    holder: "pid 7 (download-all)".into(),
                },
                "Pocket: in use by pid 7 (download-all)",
            ),
            (
                LinkStatus::Unavailable {
                    reason: "Bluetooth is off".into(),
                },
                "Pocket: Bluetooth is off",
            ),
        ];
        for (link, expected) in cases {
            snapshot.status.link = link;
            assert_eq!(headline(&snapshot, now), expected);
        }
        snapshot.status.link = LinkStatus::Searching {
            next_try_at: at("2026-12-07T18:00:25Z"),
        };
        snapshot.remembered = Some(device());
        assert_eq!(
            seen(&snapshot, now),
            "Looking again in 25s, last seen 1 h ago"
        );
        snapshot.problem = Some("no device configured; run `pocket setup`".into());
        assert_eq!(
            headline(&snapshot, now),
            "Pocket: no device configured; run `pocket setup`"
        );
        assert_eq!(
            seen(&connected(), at("2026-12-07T18:05:00Z")),
            "Connected for 1 h 5 min"
        );
    }

    #[test]
    fn device_lines() {
        assert_eq!(
            battery_and_storage(&device()),
            "Battery 82%, 58.2 GB free of 59.6 GB"
        );
        assert_eq!(
            details(&device()).unwrap(),
            "Call mode, USB storage off, firmware 1.8.9"
        );
        let bare = DeviceInfo {
            battery: None,
            free_mb: None,
            firmware: None,
            usb: None,
            mode: None,
            ..device()
        };
        assert_eq!(battery_and_storage(&bare), "Battery unknown");
        assert_eq!(details(&bare), None);
    }

    #[test]
    fn activity_lines() {
        let now = at("2026-12-07T18:00:00Z");
        let mut snapshot = connected();
        assert_eq!(activity(&snapshot, now), "Not synced yet");
        let summary = |saved, failed, deleted, error: Option<&str>| SyncSummary {
            at: at("2026-12-07T17:55:00Z"),
            saved,
            failed,
            deleted,
            error: error.map(Into::into),
        };
        let cases = [
            (summary(0, 0, 0, None), "Up to date (5 min ago)"),
            (
                summary(2, 1, 2, None),
                "Downloaded 2 recordings, 1 failed, 2 deleted from the Pocket (5 min ago)",
            ),
            (
                summary(0, 0, 0, Some("line one\nline two")),
                "Sync failed: line one (5 min ago)",
            ),
        ];
        for (sync, expected) in cases {
            snapshot.status.last_sync = Some(sync);
            assert_eq!(activity(&snapshot, now), expected);
        }
        snapshot.status.work = Work::Downloading {
            index: 2,
            total: 5,
            name: "x".into(),
            received: 50,
            size: Some(200),
        };
        assert_eq!(activity(&snapshot, now), "Downloading 2 of 5, 25%...");
    }

    fn waiting_on_device(seconds: &[u32]) -> Snapshot {
        let mut snapshot = connected();
        let listed = |(i, seconds): (usize, &u32)| OnDevice {
            recording: Recording::new(
                RecordingId::parse("2026-12-07", &format!("2026120709000{i}")).unwrap(),
                *seconds,
            ),
            downloaded: false,
        };
        snapshot.status.on_device = Some(seconds.iter().enumerate().map(listed).collect());
        snapshot
    }

    #[test]
    fn wifi_is_offered_for_what_takes_bluetooth_long() {
        let offer = wifi_offer(&waiting_on_device(&[18_000]).status).unwrap();
        assert_eq!(offer.title, "A long recording is on the Pocket (5:00:00)");
        assert!(offer.body.contains("over WiFi: about 2 min"), "{offer:?}");
        assert!(offer.body.contains("takes about 27 min"), "{offer:?}");
        assert_eq!(offer.names, ["20261207090000"]);

        let several = wifi_offer(&waiting_on_device(&[1800, 1800]).status).unwrap();
        assert_eq!(several.title, "2 recordings are on the Pocket (1:00:00)");
        assert_eq!(wifi_offer(&waiting_on_device(&[3599]).status), None);
    }

    #[test]
    fn the_wifi_item_can_be_clicked_when_something_waits_and_wifi_works() {
        let clickable = |snapshot: &Snapshot| wifi_item(&snapshot.status).1;
        let waiting = waiting_on_device(&[18_000, 5836]);
        assert_eq!(
            wifi_item(&waiting.status),
            ("Download 2 over WiFi (about 3 min offline)".into(), true)
        );
        assert!(clickable(&waiting_on_device(&[60])), "short ones too");
        assert!(!clickable(&connected()), "nothing waits");

        let mut downloaded = waiting.clone();
        for listed in downloaded.status.on_device.iter_mut().flatten() {
            listed.downloaded = true;
        }
        assert!(!clickable(&downloaded));
        let mut old = waiting.clone();
        old.status.device.as_mut().unwrap().firmware = Some("1.3.3".into());
        assert!(!clickable(&old), "its firmware has no WiFi transfer");
        let mut busy = waiting.clone();
        busy.status.recording = Some(recording(false));
        assert!(!clickable(&busy), "it records");
        let mut away = waiting;
        away.status.link = LinkStatus::Released;
        assert!(!clickable(&away));
    }

    #[test]
    fn a_wifi_download_shows_instead_of_the_agent_having_let_go() {
        let now = at("2026-12-07T18:00:00Z");
        let mut snapshot = connected();
        snapshot.status.link = LinkStatus::Released;
        snapshot.status.work = Work::JoiningWifi;
        assert_eq!(
            headline(&snapshot, now),
            "Pocket: downloading over its WiFi"
        );
        assert_eq!(activity(&snapshot, now), "Joining the Pocket's WiFi...");
        snapshot.status.work = Work::DownloadingOverWifi {
            index: 1,
            total: 2,
            name: "x".into(),
            received: 50,
            size: Some(200),
        };
        assert_eq!(
            activity(&snapshot, now),
            "Downloading 1 of 2 over WiFi, 25%..."
        );
    }

    #[test]
    fn what_can_be_done_follows_the_state() {
        assert_eq!(enabled(&Snapshot::default()), Enabled::default());
        let mut snapshot = connected();
        let idle = enabled(&snapshot);
        assert!(idle.start && idle.sync && idle.clock && idle.usb);
        assert!(!idle.pause && !idle.resume && !idle.stop && !idle.on_device);
        snapshot.status.recording = Some(recording(false));
        let running = enabled(&snapshot);
        assert!(running.pause && running.stop);
        assert!(!running.start && !running.resume && !running.usb && !running.sync);
        snapshot.status.recording = Some(recording(true));
        let paused = enabled(&snapshot);
        assert!(paused.resume && paused.stop && !paused.pause);
    }

    #[test]
    fn lines_name_the_day_in_local_time() {
        let tz = TimeZone::fixed(jiff::tz::offset(1));
        let now = at("2026-12-07T20:00:00Z");
        let entry = |recorded: &str, seconds| Entry {
            name: "x".into(),
            path: PathBuf::from("x.mp3"),
            recorded_at: Some(at(recorded)),
            duration_s: seconds,
            downloaded_at: now,
        };
        assert_eq!(
            history_line(&entry("2026-12-07T17:10:15Z", 58), now, &tz),
            "Today 18:10, 0:58"
        );
        assert_eq!(
            history_line(&entry("2026-12-06T08:00:00Z", 605), now, &tz),
            "Yesterday 09:00, 10:05"
        );
        assert_eq!(
            history_line(&entry("2026-12-03T08:00:00Z", 1), now, &tz),
            "Thursday 09:00, 0:01"
        );
        assert_eq!(
            history_line(&entry("2026-11-20T08:00:00Z", 1), now, &tz),
            "20 Nov 09:00, 0:01"
        );
        let item = OnDevice {
            recording: Recording::new(
                RecordingId::parse("2026-12-07", "PH261207171015").unwrap(),
                3725,
            ),
            downloaded: true,
        };
        assert_eq!(
            on_device_line(&item, now, &tz),
            "Today 18:10, 1:02:05 (downloaded)"
        );
    }

    #[test]
    fn deleting_says_what_it_costs() {
        let tz = TimeZone::fixed(jiff::tz::offset(1));
        let now = at("2026-12-07T20:00:00Z");
        let recording = Recording::new(
            RecordingId::parse("2026-12-07", "PH261207171015").unwrap(),
            58,
        );
        let (question, cost) = delete_question(&recording, false, now, &tz);
        assert!(question.contains("Today 18:10, 0:58"), "{question}");
        assert!(cost.contains("only copy"), "{cost}");
        let (_, cost) = delete_question(&recording, true, now, &tz);
        assert!(!cost.contains("only copy"), "{cost}");
    }

    #[test]
    fn ages() {
        let now = at("2026-12-07T18:00:00Z");
        assert_eq!(ago(at("2026-12-07T17:59:30Z"), now), "just now");
        assert_eq!(ago(at("2026-12-07T15:00:00Z"), now), "3 h ago");
        assert_eq!(ago(at("2026-12-06T17:00:00Z"), now), "1 day ago");
        assert_eq!(ago(at("2026-12-01T18:00:00Z"), now), "6 days ago");
        assert_eq!(ago(at("2026-12-08T18:00:00Z"), now), "just now");
    }

    #[test]
    fn disconnect_is_offered_only_with_a_connection_and_reconnect_otherwise() {
        let connected = LinkStatus::Connected {
            since: at("2026-12-14T18:00:00Z"),
        };
        let searching = LinkStatus::Searching {
            next_try_at: at("2026-12-14T18:02:00Z"),
        };
        assert_eq!(
            link_action(&connected).map(|(_, action)| action),
            Some(LinkAction::Release)
        );
        assert_eq!(
            link_action(&LinkStatus::Connecting).map(|(_, action)| action),
            Some(LinkAction::Release)
        );
        assert_eq!(
            link_action(&searching),
            Some(("Reconnect", LinkAction::Reconnect))
        );
        assert_eq!(
            link_action(&LinkStatus::Released),
            Some(("Reconnect", LinkAction::Reconnect))
        );
        assert_eq!(link_action(&LinkStatus::Starting), None);
    }

    #[test]
    fn open_at_login_is_checked_once_asked_for_and_says_when_it_waits_for_approval() {
        assert_eq!(login_item(LoginItem::Off), ("Open at login", true, false));
        assert_eq!(login_item(LoginItem::On), ("Open at login", true, true));
        let (text, clickable, checked) = login_item(LoginItem::NeedsApproval);
        assert!(text.contains("System Settings") && clickable && checked);
        let (_, clickable, checked) = login_item(LoginItem::Unavailable);
        assert!(!clickable && !checked);
    }
}
