//! The values the protocol deals in: recording names, session keys, firmware versions,
//! device status.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use rand::RngExt as _;
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::protocol::{BYTES_PER_SECOND, DEVICE_NAME_PREFIX};

/// True if `value` can be used as a single path component: letters, digits, `.`, `_` and
/// `-`, and not `.` or `..`.
///
/// Recording dates and names become folders and files on disk, and the device is not a
/// trusted input: a malfunctioning or spoofed peer could list `../` as a name.
pub fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

macro_rules! safe_id {
    ($(#[$meta:meta])* $name:ident, $what:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Validates `value` with [`is_safe_id`].
            pub fn new(value: impl Into<String>) -> Result<Self, Error> {
                let value = value.into();
                if is_safe_id(&value) {
                    Ok(Self(value))
                } else {
                    Err(Error::Invalid { what: $what, value })
                }
            }

            /// The value as the device sends it.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = Error;
            fn from_str(s: &str) -> Result<Self, Error> {
                Self::new(s)
            }
        }

        impl TryFrom<String> for $name {
            type Error = Error;
            fn try_from(value: String) -> Result<Self, Error> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

safe_id!(
    /// The folder a recording is listed under on the device, e.g. `2026-03-28`. The
    /// device names folders by the UTC date of its clock.
    RecordingDate,
    "recording date"
);

safe_id!(
    /// A recording's name within its date, usually its UTC start time as `YYYYMMDDHHmmss`
    /// (`20260328001919`), sometimes `PH` + `YYMMDDHHmmss`. Treat it as an opaque name.
    RecordingName,
    "recording name"
);

impl RecordingName {
    /// The UTC start time the name carries, if it has the device's form:
    /// `YYYYMMDDHHmmss` (conversation mode) or `PH` + `YYMMDDHHmmss` (call mode).
    pub fn started_at(&self) -> Option<jiff::Timestamp> {
        let digits = match self.0.strip_prefix("PH") {
            Some(short) if short.len() == 12 => format!("20{short}"),
            Some(_) => return None,
            None => self.0.clone(),
        };
        if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", &digits)
            .ok()?
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|zoned| zoned.timestamp())
    }

    /// The date folder the device lists a recording of this name under: the UTC date of
    /// its start.
    pub fn date(&self) -> Option<RecordingDate> {
        let at = self
            .started_at()?
            .to_zoned_datetime(jiff::tz::TimeZone::UTC);
        RecordingDate::new(at.strftime("%Y-%m-%d").to_string()).ok()
    }
}

/// Identifies one recording on the device: its date folder and its name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecordingId {
    /// The date folder.
    pub date: RecordingDate,
    /// The name within the folder.
    pub name: RecordingName,
}

impl RecordingId {
    /// A recording id from its parts.
    pub fn new(date: RecordingDate, name: RecordingName) -> Self {
        Self { date, name }
    }

    /// Parses `date` and `name`, validating both.
    pub fn parse(date: &str, name: &str) -> Result<Self, Error> {
        Ok(Self::new(date.parse()?, name.parse()?))
    }

    /// The file name a download is saved under, `<name>.mp3`.
    pub fn file_name(&self) -> String {
        format!("{}.mp3", self.name)
    }

    /// The start time as `YYYYMMDDHHmmss`, used to sort; `PH` + `YYMMDDHHmmss` names are
    /// read as the time they carry, not compared as text.
    fn time_key(&self) -> String {
        match self.name.as_str().strip_prefix("PH") {
            Some(short) => format!("20{short}"),
            None => self.name.as_str().to_owned(),
        }
    }

    /// The order recordings were made in: by date, then by start time.
    pub fn chronological_cmp(&self, other: &Self) -> Ordering {
        (&self.date, self.time_key()).cmp(&(&other.date, other.time_key()))
    }
}

impl fmt::Display for RecordingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.date, self.name)
    }
}

/// A recording as the device lists it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Recording {
    /// Which recording.
    pub id: RecordingId,
    /// Its length in seconds, from the listing. 0 when the device did not say (or when
    /// the recording was named by hand rather than listed).
    pub duration_s: u32,
}

impl Recording {
    /// A recording with a known duration.
    pub fn new(id: RecordingId, duration_s: u32) -> Self {
        Self { id, duration_s }
    }

    /// A recording named by hand, without a listed duration.
    pub fn unlisted(id: RecordingId) -> Self {
        Self { id, duration_s: 0 }
    }

    /// Its date folder.
    pub fn date(&self) -> &RecordingDate {
        &self.id.date
    }

    /// Its name.
    pub fn name(&self) -> &RecordingName {
        &self.id.name
    }

    /// The approximate size of the file, from the duration at 32 kbps.
    pub fn estimated_bytes(&self) -> u64 {
        u64::from(self.duration_s) * BYTES_PER_SECOND
    }

    /// The duration as `MmSSs`, e.g. `1m05s`.
    pub fn duration_label(&self) -> String {
        format!("{}m{:02}s", self.duration_s / 60, self.duration_s % 60)
    }
}

impl fmt::Display for Recording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}, ~{} bytes)",
            self.id,
            self.duration_label(),
            group_thousands(self.estimated_bytes())
        )
    }
}

/// Sorts recordings in the order they were made, whatever order the device listed them in.
pub fn sort_chronologically(recordings: &mut [Recording]) {
    recordings.sort_by(|a, b| a.id.chronological_cmp(&b.id));
}

/// `1234567` as `1,234,567`.
pub fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The secret that authenticates a BLE connection.
///
/// After a hardware reset the device takes the first key it is sent and refuses every
/// other one. Its first 8 characters are also the password of the device's WiFi access
/// point. [`Debug`] and [`Display`](fmt::Display) never show it; use
/// [`expose`](Self::expose) where the value itself is needed.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionKey(String);

/// The characters of keys made by [`SessionKey::generate`] and the vendor app.
const KEY_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

impl SessionKey {
    /// The length of a key made by the vendor app or by [`generate`](Self::generate).
    pub const LEN: usize = 16;

    /// Accepts any non-empty key of printable ASCII without `&`, which would split the
    /// command it is sent in. [`is_canonical`](Self::is_canonical) checks the usual form.
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        if !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic() && b != b'&') {
            Ok(Self(value))
        } else {
            Err(Error::Invalid {
                what: "session key",
                value: "(hidden)".into(),
            })
        }
    }

    /// A new random 16-character key of capital letters and digits, for pairing.
    pub fn generate() -> Self {
        let mut rng = rand::rng();
        let key = (0..Self::LEN)
            .map(|_| char::from(KEY_ALPHABET[rng.random_range(0..KEY_ALPHABET.len())]))
            .collect();
        Self(key)
    }

    /// True for 16 ASCII letters and digits, the form the vendor app uses.
    pub fn is_canonical(&self) -> bool {
        self.0.len() == Self::LEN && self.0.bytes().all(|b| b.is_ascii_alphanumeric())
    }

    /// The password of the device's WiFi access point: the first 8 characters.
    pub fn wifi_password(&self) -> &str {
        &self.0[..self.0.len().min(8)]
    }

    /// The key itself.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey(****)")
    }
}

impl fmt::Display for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("****")
    }
}

impl FromStr for SessionKey {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::new(s)
    }
}

/// A firmware version as the device reports it, e.g. `1.8.9`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Firmware(String);

/// How well a firmware line is known to work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareSupport {
    /// 1.7 and 1.8: everything works, WiFi transfer included.
    Full,
    /// 1.3: BLE works (slowly); WiFi transfer has not been tried.
    BleOnly,
    /// Anything else has not been tested.
    Untested,
}

impl Firmware {
    /// Transfer connections a session of the access point serves on firmware not listed
    /// in [`files_per_ap_session`](Self::files_per_ap_session): one works everywhere, at
    /// the cost of an AP restart per file.
    pub const DEFAULT_FILES_PER_AP_SESSION: usize = 1;

    /// The version as reported.
    pub fn new(version: impl Into<String>) -> Self {
        Self(version.into().trim().to_owned())
    }

    /// The version text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `major.minor`, e.g. `1.8` for `1.8.9`.
    pub fn line(&self) -> String {
        self.0
            .trim_start_matches(['v', 'V'])
            .split('.')
            .take(2)
            .collect::<Vec<_>>()
            .join(".")
    }

    /// True on 1.7 and 1.8, where the WiFi transfer was decoded and confirmed.
    pub fn wifi_transfer_known(&self) -> bool {
        matches!(self.line().as_str(), "1.7" | "1.8")
    }

    /// Transfer connections the device serves per access point session: two on 1.8
    /// (then the port stops listening), one on 1.7 (it resets the second).
    pub fn files_per_ap_session(&self) -> usize {
        match self.line().as_str() {
            "1.8" => 2,
            "1.7" => 1,
            _ => Self::DEFAULT_FILES_PER_AP_SESSION,
        }
    }

    /// How well this firmware is known to work.
    pub fn support(&self) -> FirmwareSupport {
        match self.line().as_str() {
            "1.7" | "1.8" => FirmwareSupport::Full,
            "1.3" => FirmwareSupport::BleOnly,
            _ => FirmwareSupport::Untested,
        }
    }
}

impl fmt::Display for Firmware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Storage on the device, in MB, from `MCU&SPA&<free>&<total>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Storage {
    /// Free space, MB.
    pub free_mb: u64,
    /// Total space, MB.
    pub total_mb: u64,
}

impl Storage {
    /// Space in use, MB.
    pub fn used_mb(&self) -> u64 {
        self.total_mb.saturating_sub(self.free_mb)
    }

    /// Space in use, whole percent.
    pub fn used_percent(&self) -> u64 {
        (self.used_mb() * 100)
            .checked_div(self.total_mb)
            .unwrap_or(0)
    }
}

/// What the device is doing, from `MCU&STE&<n>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeviceState {
    /// `0`.
    Idle,
    /// `1`.
    Recording,
    /// `2`: a recording is paused.
    Paused,
    /// Any other code.
    Unknown(i64),
}

impl DeviceState {
    /// True while a recording is under way, paused or not.
    pub fn is_recording(self) -> bool {
        matches!(self, Self::Recording | Self::Paused)
    }
}

impl From<i64> for DeviceState {
    fn from(code: i64) -> Self {
        match code {
            0 => Self::Idle,
            1 => Self::Recording,
            2 => Self::Paused,
            other => Self::Unknown(other),
        }
    }
}

impl fmt::Display for DeviceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("Idle"),
            Self::Recording => f.write_str("Recording"),
            Self::Paused => f.write_str("Paused"),
            Self::Unknown(code) => write!(f, "Unknown ({code})"),
        }
    }
}

/// The side switch's position, from `MCU&REC&<position>`. It decides how a recording
/// is named.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Mode {
    /// `CON`, conversation: recordings are named `YYYYMMDDHHmmss`.
    Conversation,
    /// `CALL`, phone call: recordings are named `PH` + `YYMMDDHHmmss`.
    Call,
    /// Any other position, as sent.
    Other(String),
}

impl Mode {
    /// The position as the device names it.
    pub fn code(&self) -> &str {
        match self {
            Self::Conversation => "CON",
            Self::Call => "CALL",
            Self::Other(code) => code,
        }
    }
}

impl From<&str> for Mode {
    fn from(code: &str) -> Self {
        match code {
            "CON" => Self::Conversation,
            "CALL" => Self::Call,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conversation => f.write_str("conversation"),
            Self::Call => f.write_str("call"),
            Self::Other(code) => write!(f, "unknown ({code})"),
        }
    }
}

/// A device seen advertising.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Advertisement {
    /// Its address: a MAC address on Linux and Windows, a CoreBluetooth UUID on macOS.
    pub address: String,
    /// Its advertised name, if any.
    pub name: Option<String>,
    /// Signal strength in dBm, if known.
    pub rssi: Option<i16>,
}

impl Advertisement {
    /// True if its name looks like a Pocket's.
    pub fn is_likely_pocket(&self) -> bool {
        self.name.as_deref().is_some_and(is_likely_pocket)
    }
}

/// True if a device name looks like a Pocket recorder's (`PKT01…`, `PKT02…` or one
/// containing "pocket").
pub fn is_likely_pocket(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [DEVICE_NAME_PREFIX, "pkt02", "pocket"]
        .iter()
        .any(|hint| lower.contains(&hint.to_ascii_lowercase()))
}

/// True if two device addresses name the same device (they compare case-insensitively).
pub fn same_address(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(date: &str, name: &str, duration_s: u32) -> Recording {
        Recording::new(RecordingId::parse(date, name).unwrap(), duration_s)
    }

    #[test]
    fn accepts_normal_identifiers() {
        for id in ["2026-03-28", "20260328001919", "PH261002211958", "a.b_c-d"] {
            assert!(is_safe_id(id), "{id}");
        }
    }

    #[test]
    fn rejects_unsafe_identifiers() {
        for id in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "x\0",
            "with space",
            "é",
            "a&b",
        ] {
            assert!(!is_safe_id(id), "{id:?}");
            assert!(RecordingName::new(id).is_err());
        }
    }

    #[test]
    fn recording_file_name() {
        assert_eq!(
            rec("2026-03-28", "20260328001919", 0).id.file_name(),
            "20260328001919.mp3"
        );
    }

    #[test]
    fn recording_display_includes_duration_and_estimated_size() {
        let r = rec("2026-03-28", "20260328001919", 125);
        assert_eq!(
            r.to_string(),
            "2026-03-28/20260328001919 (2m05s, ~500,000 bytes)"
        );
    }

    #[test]
    fn recording_handles_zero_duration() {
        let r = rec("2026-03-28", "20260328001919", 0);
        assert_eq!(r.estimated_bytes(), 0);
        assert_eq!(r.duration_label(), "0m00s");
    }

    #[test]
    fn recording_duration_estimates_size_at_32kbps() {
        assert_eq!(rec("d", "n", 25).estimated_bytes(), 100_000);
        assert_eq!(rec("d", "n", 1663).estimated_bytes(), 6_652_000);
    }

    #[test]
    fn names_carry_their_start_in_utc() {
        let name = |text: &str| RecordingName::new(text).unwrap();
        assert_eq!(
            name("20261207171015").started_at(),
            Some("2026-12-07T17:10:15Z".parse().unwrap())
        );
        assert_eq!(
            name("PH261207142707").started_at(),
            Some("2026-12-07T14:27:07Z".parse().unwrap())
        );
        assert_eq!(
            name("PH261207142707").date().unwrap().as_str(),
            "2026-12-07"
        );
        for odd in ["PH2612", "notes", "20261399999999"] {
            assert_eq!(name(odd).started_at(), None, "{odd}");
            assert_eq!(name(odd).date(), None, "{odd}");
        }
    }

    #[test]
    fn recordings_sort_by_their_time_whatever_the_name_form() {
        let mut list = vec![
            rec("2026-10-02", "PH261002211958", 1),
            rec("2026-10-02", "20261002220000", 1),
            rec("2026-10-02", "20261002080000", 1),
            rec("2026-10-01", "20261001230000", 1),
        ];
        sort_chronologically(&mut list);
        let names: Vec<_> = list.iter().map(|r| r.name().as_str()).collect();
        assert_eq!(
            names,
            [
                "20261001230000",
                "20261002080000",
                "PH261002211958",
                "20261002220000"
            ]
        );
    }

    #[test]
    fn generated_keys_are_16_letters_and_digits() {
        let keys: Vec<_> = (0..50).map(|_| SessionKey::generate()).collect();
        assert!(keys.iter().all(SessionKey::is_canonical));
        assert!(keys.windows(2).any(|w| w[0] != w[1]));
    }

    #[test]
    fn session_key_validation_and_secrecy() {
        assert!(SessionKey::new("").is_err());
        assert!(SessionKey::new("ABC&DEF").is_err());
        assert!(SessionKey::new("ABC DEF").is_err());
        let key = SessionKey::new("ABCDEFGH12345678").unwrap();
        assert!(key.is_canonical());
        assert!(!SessionKey::new("short").unwrap().is_canonical());
        assert_eq!(key.wifi_password(), "ABCDEFGH");
        assert_eq!(format!("{key:?} {key}"), "SessionKey(****) ****");
        assert_eq!(key.expose(), "ABCDEFGH12345678");
    }

    #[test]
    fn firmware_lines() {
        assert_eq!(Firmware::new("1.8.9").line(), "1.8");
        assert_eq!(Firmware::new(" v1.7 ").line(), "1.7");
        assert_eq!(Firmware::new("1.8.9").files_per_ap_session(), 2);
        assert_eq!(Firmware::new("1.7.0").files_per_ap_session(), 1);
        assert_eq!(Firmware::new("1.3.3").files_per_ap_session(), 1);
        assert_eq!(Firmware::new("2.0").files_per_ap_session(), 1);
        assert!(Firmware::new("1.8").wifi_transfer_known());
        assert!(!Firmware::new("1.9.0").wifi_transfer_known());
        assert_eq!(Firmware::new("1.3.3").support(), FirmwareSupport::BleOnly);
        assert_eq!(
            Firmware::new("unknown").support(),
            FirmwareSupport::Untested
        );
    }

    #[test]
    fn storage_reports_use() {
        let s = Storage {
            free_mb: 60_846,
            total_mb: 61_032,
        };
        assert_eq!(s.used_mb(), 186);
        assert_eq!(s.used_percent(), 0);
        assert_eq!(
            Storage {
                free_mb: 0,
                total_mb: 0
            }
            .used_percent(),
            0
        );
        assert_eq!(
            Storage {
                free_mb: 5,
                total_mb: 1
            }
            .used_mb(),
            0
        );
    }

    #[test]
    fn pocket_names() {
        assert!(is_likely_pocket("PKT01_GREY_12345678"));
        assert!(is_likely_pocket("My Pocket"));
        assert!(!is_likely_pocket("Govee H6159"));
    }

    #[test]
    fn thousands() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1000), "1,000");
        assert_eq!(group_thousands(6_653_128), "6,653,128");
    }
}
