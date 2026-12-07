use super::{REPLY_PREFIX, WifiStatus};
use crate::types::Mode;

/// One `MCU&F&<date>&<name>&<duration>` line of a listing, as received.
///
/// The date and name are not validated here: a listing counts every well-formed line,
/// including ones skipped later for an unsafe name, so such a name cannot make its
/// date's listing look incomplete for good.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileEntry {
    /// The date folder, as sent.
    pub date: String,
    /// The recording's name, as sent.
    pub name: String,
    /// The duration in seconds; 0 when the field was not a number.
    pub duration_s: u32,
}

/// A reply or event from the device: one `MCU&…` message, parsed.
///
/// Parsing never fails: anything not recognised is kept verbatim as [`Message::Other`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Message {
    /// `SK&OK`: the session key was accepted.
    KeyAccepted,
    /// `SK&ERR`: the session key was refused; the device then drops the connection.
    KeyRejected,
    /// `BAT&<n>`: battery percentage.
    Battery(u8),
    /// `FW&<version>`.
    Firmware(String),
    /// `WF&<version>`: the WiFi module's firmware.
    WifiFirmware(String),
    /// `SPA&<free>&<total>`, in MB.
    Space {
        /// Free space, MB.
        free_mb: u64,
        /// Total space, MB.
        total_mb: u64,
    },
    /// `STE&<n>`.
    State(i64),
    /// `T&OK`: the clock was set.
    TimeSet,
    /// `MAC&<hex>`.
    Mac(String),
    /// `USB&<0|1>`.
    Usb(bool),
    /// `REC&<position>`: the side switch's position, in answer to `REC&SECEN` or `STA`,
    /// or on its own when the switch is moved.
    SwitchPosition(Mode),
    /// `DIRS&<date>`: one date with recordings.
    Date(String),
    /// `DIRS_SUM&<n>`: the end of a date listing.
    DatesEnd(u32),
    /// `F&<date>&<name>&<duration>`: one recording of a listing.
    File(FileEntry),
    /// An `F&` line with too few fields. It makes its listing incomplete.
    MalformedFile(String),
    /// `LIST&<n>`: the end of a listing, with the number of `F` lines before it (`None`
    /// if the count was not a number).
    ListEnd(Option<u32>),
    /// `D`: answer to a delete. It carries no status.
    Deleted,
    /// `U&<size>`: a transfer is starting; the file has this many bytes.
    TransferSize(u64),
    /// `U&WIFI`: the transfer was switched to WiFi.
    SwitchedToWifi,
    /// `OFF`: a transfer ended.
    TransferEnd,
    /// `WIFIO`: the access point is being raised.
    WifiUp,
    /// `WIFIC`: the access point was lowered.
    WifiDown,
    /// `WIFI&<ssid>&<password>`.
    WifiCredentials {
        /// The access point's (hidden) SSID.
        ssid: String,
        /// Its WPA2 password.
        password: String,
    },
    /// `WIFIS&<n>`.
    WifiStatus(WifiStatus),
    /// `WPING`: heartbeat answer.
    WifiPing,
    /// `STA&<name>`: a recording started and will be listed under this name.
    RecordingStarted(String),
    /// `STO`: the recording stopped.
    RecordingStopped,
    /// `PAU`: the recording was paused, from the app or on the device.
    RecordingPaused,
    /// `RESU`: the recording was resumed.
    RecordingResumed,
    /// `RT&<name>&<seconds>`: sent after the session key when a recording is under way,
    /// with its name and how long it has run.
    RecordingInProgress {
        /// The name it will be listed under.
        name: String,
        /// Seconds it has run so far.
        elapsed_s: u32,
    },
    /// `UNKNOWN`: the device does not know the command (`VER`, `FEAT` on firmware 1.8).
    UnknownCommand,
    /// `SHUT`.
    Shutdown,
    /// Anything else, verbatim (including the `MCU&` prefix).
    Other(String),
}

impl Message {
    /// Parses one message, e.g. `MCU&BAT&58`.
    pub fn parse(text: &str) -> Self {
        let text = text.trim();
        let Some(body) = text.strip_prefix(REPLY_PREFIX) else {
            return Self::Other(text.to_owned());
        };
        let (name, value) = match body.split_once('&') {
            Some((name, value)) => (name, Some(value.trim())),
            None => (body, None),
        };
        Self::parse_parts(name, value).unwrap_or_else(|| Self::Other(text.to_owned()))
    }

    fn parse_parts(name: &str, value: Option<&str>) -> Option<Self> {
        let message = match (name, value) {
            ("SK", Some("OK")) => Self::KeyAccepted,
            ("SK", Some("ERR")) => Self::KeyRejected,
            ("BAT", Some(v)) => Self::Battery(v.parse().ok()?),
            ("FW", Some(v)) => Self::Firmware(v.to_owned()),
            ("WF", Some(v)) => Self::WifiFirmware(v.to_owned()),
            ("SPA", Some(v)) => {
                let (free, total) = v.split_once('&')?;
                Self::Space {
                    free_mb: parse_digits(free)?,
                    total_mb: parse_digits(total)?,
                }
            }
            ("STE", Some(v)) => Self::State(v.parse().ok()?),
            ("T", Some("OK")) => Self::TimeSet,
            ("MAC", Some(v)) => Self::Mac(v.to_owned()),
            ("USB", Some("1")) => Self::Usb(true),
            ("USB", Some("0")) => Self::Usb(false),
            ("REC", Some(v)) => Self::SwitchPosition(Mode::from(v)),
            ("DIRS", Some(v)) => Self::Date(v.to_owned()),
            ("DIRS_SUM", Some(v)) => Self::DatesEnd(parse_digits(v)?),
            ("F", Some(v)) => parse_file(v),
            ("F", None) => Self::MalformedFile(String::new()),
            ("LIST", Some(v)) => Self::ListEnd(parse_digits(v)),
            ("D", _) => Self::Deleted,
            ("U", Some("WIFI")) => Self::SwitchedToWifi,
            ("U", Some(v)) => Self::TransferSize(parse_digits(v)?),
            ("OFF", None) => Self::TransferEnd,
            ("WIFIO", None) => Self::WifiUp,
            ("WIFIC", None) => Self::WifiDown,
            ("WIFI", Some(v)) => {
                let (ssid, password) = v.split_once('&')?;
                Self::WifiCredentials {
                    ssid: ssid.to_owned(),
                    password: password.to_owned(),
                }
            }
            ("WIFIS", Some(v)) => Self::WifiStatus(WifiStatus::from(v.parse::<u8>().ok()?)),
            ("WPING", None) => Self::WifiPing,
            ("STA", Some(v)) => Self::RecordingStarted(v.to_owned()),
            ("STO", None) => Self::RecordingStopped,
            ("PAU", None) => Self::RecordingPaused,
            ("RESU", None) => Self::RecordingResumed,
            ("RT", Some(v)) => {
                let (name, elapsed) = v.rsplit_once('&')?;
                Self::RecordingInProgress {
                    name: name.to_owned(),
                    elapsed_s: parse_digits(elapsed)?,
                }
            }
            ("UNKNOWN", None) => Self::UnknownCommand,
            ("SHUT", None) => Self::Shutdown,
            _ => return None,
        };
        Some(message)
    }
}

fn parse_digits<T: std::str::FromStr>(text: &str) -> Option<T> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `<date>&<name>&<duration>[&…]`: fewer than three fields is malformed, a duration that
/// is not a number reads as 0, and fields past the third are ignored (as upstream does).
fn parse_file(value: &str) -> Message {
    let mut fields = value.split('&');
    match (fields.next(), fields.next(), fields.next()) {
        (Some(date), Some(name), Some(duration)) => Message::File(FileEntry {
            date: date.to_owned(),
            name: name.to_owned(),
            duration_s: parse_digits(duration).unwrap_or(0),
        }),
        _ => Message::MalformedFile(value.to_owned()),
    }
}

/// Splits one notification into its messages.
///
/// A notification can carry several replies back to back (`MCU&WIFIOMCU&OFF`), and is
/// sometimes padded with NULs. Text before the first `MCU&` is kept as a message of its
/// own, so nothing received is lost.
pub fn split_messages(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for chunk in text.split('\0') {
        let mut rest = chunk;
        loop {
            // Look for the next prefix after the first character, so a chunk that starts
            // with one is not split in front of it.
            let skip = rest.chars().next().map_or(0, char::len_utf8);
            let Some(pos) = rest[skip..].find(REPLY_PREFIX).map(|p| p + skip) else {
                break;
            };
            push_trimmed(&mut parts, &rest[..pos]);
            rest = &rest[pos..];
        }
        push_trimmed(&mut parts, rest);
    }
    parts
}

fn push_trimmed<'a>(parts: &mut Vec<&'a str>, text: &'a str) {
    let text = text.trim();
    if !text.is_empty() {
        parts.push(text);
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn device_info_replies() {
        assert_eq!(Message::parse("MCU&BAT&58"), Message::Battery(58));
        assert_eq!(
            Message::parse("MCU&FW&1.3.3 "),
            Message::Firmware("1.3.3".into())
        );
        assert_eq!(
            Message::parse("MCU&WF&V6"),
            Message::WifiFirmware("V6".into())
        );
        assert_eq!(
            Message::parse("MCU&SPA&060846&061032"),
            Message::Space {
                free_mb: 60_846,
                total_mb: 61_032
            }
        );
        assert_eq!(Message::parse("MCU&STE&0"), Message::State(0));
        assert_eq!(Message::parse("MCU&T&OK"), Message::TimeSet);
        assert_eq!(Message::parse("MCU&USB&1"), Message::Usb(true));
        assert_eq!(Message::parse("MCU&USB&0"), Message::Usb(false));
        assert_eq!(
            Message::parse("MCU&REC&CON"),
            Message::SwitchPosition(Mode::Conversation)
        );
        assert_eq!(Message::parse("MCU&SK&OK"), Message::KeyAccepted);
        assert_eq!(Message::parse("MCU&SK&ERR"), Message::KeyRejected);
    }

    /// As captured from a 1.8 device (2026-12-07).
    #[test]
    fn recording_events() {
        assert_eq!(
            Message::parse("MCU&REC&CALL"),
            Message::SwitchPosition(Mode::Call)
        );
        assert_eq!(
            Message::parse("MCU&STA&PH261207223227"),
            Message::RecordingStarted("PH261207223227".into())
        );
        assert_eq!(Message::parse("MCU&PAU"), Message::RecordingPaused);
        assert_eq!(Message::parse("MCU&RESU"), Message::RecordingResumed);
        assert_eq!(Message::parse("MCU&STO"), Message::RecordingStopped);
        assert_eq!(Message::parse("MCU&STE&2"), Message::State(2));
        assert_eq!(
            Message::parse("MCU&RT&PH261207223429&00028"),
            Message::RecordingInProgress {
                name: "PH261207223429".into(),
                elapsed_s: 28,
            }
        );
        assert_eq!(Message::parse("MCU&UNKNOWN"), Message::UnknownCommand);
        assert_eq!(
            Message::parse("MCU&REC&SIDE"),
            Message::SwitchPosition(Mode::Other("SIDE".into()))
        );
        for text in ["MCU&RT&PH261207223429", "MCU&RT&PH261207223429&x"] {
            assert_eq!(Message::parse(text), Message::Other(text.into()), "{text}");
        }
    }

    #[test]
    fn malformed_values_are_kept_as_other() {
        for text in [
            "MCU&BAT&",
            "MCU&BAT&abc",
            "MCU&SPA&12",
            "MCU&SPA&a&b",
            "MCU&USB&2",
        ] {
            assert_eq!(Message::parse(text), Message::Other(text.into()), "{text}");
        }
        assert_eq!(Message::parse("garbage"), Message::Other("garbage".into()));
    }

    #[test]
    fn listing_lines() {
        assert_eq!(
            Message::parse("MCU&F&2026-03-28&20260328001919&6222"),
            Message::File(FileEntry {
                date: "2026-03-28".into(),
                name: "20260328001919".into(),
                duration_s: 6222,
            })
        );
        let Message::File(entry) = Message::parse("MCU&F&2026-03-28&20260328001919&n/a") else {
            panic!("not a file entry");
        };
        assert_eq!(entry.duration_s, 0);
        assert_eq!(
            Message::parse("MCU&F&2026-10-03&2026100308"),
            Message::MalformedFile("2026-10-03&2026100308".into())
        );
        assert_eq!(Message::parse("MCU&LIST&020"), Message::ListEnd(Some(20)));
        assert_eq!(Message::parse("MCU&LIST&x"), Message::ListEnd(None));
        assert_eq!(
            Message::parse("MCU&DIRS&2026-03-26"),
            Message::Date("2026-03-26".into())
        );
        assert_eq!(Message::parse("MCU&DIRS_SUM&003"), Message::DatesEnd(3));
    }

    #[test]
    fn parse_keeps_embedded_separators() {
        let Message::File(entry) = Message::parse("MCU&F&2026-10-03&../../x&97") else {
            panic!("not a file entry");
        };
        assert_eq!(entry.name, "../../x");
    }

    #[test]
    fn transfer_and_wifi_replies() {
        assert_eq!(
            Message::parse("MCU&U&167798"),
            Message::TransferSize(167_798)
        );
        assert_eq!(Message::parse("MCU&U&WIFI"), Message::SwitchedToWifi);
        assert_eq!(Message::parse("MCU&OFF"), Message::TransferEnd);
        assert_eq!(Message::parse("MCU&D"), Message::Deleted);
        assert_eq!(Message::parse("MCU&WIFIO"), Message::WifiUp);
        assert_eq!(Message::parse("MCU&WIFIC"), Message::WifiDown);
        assert_eq!(Message::parse("MCU&WPING"), Message::WifiPing);
        assert_eq!(Message::parse("MCU&SHUT"), Message::Shutdown);
        assert_eq!(
            Message::parse("MCU&WIFIS&2"),
            Message::WifiStatus(WifiStatus::WaitingForClient)
        );
        assert_eq!(
            Message::parse("MCU&WIFI&PKT01_GREY_ABCD1234&ABCDEFGH"),
            Message::WifiCredentials {
                ssid: "PKT01_GREY_ABCD1234".into(),
                password: "ABCDEFGH".into(),
            }
        );
        assert_eq!(
            Message::parse("MCU&STA&20261009032636"),
            Message::RecordingStarted("20261009032636".into())
        );
        assert_eq!(Message::parse("MCU&STO"), Message::RecordingStopped);
    }

    #[test]
    fn split_messages_handles_concatenated_replies() {
        assert_eq!(split_messages("MCU&WIFIOMCU&OFF"), ["MCU&WIFIO", "MCU&OFF"]);
        assert_eq!(split_messages("MCU&SK&OK\0\0\0"), ["MCU&SK&OK"]);
        assert_eq!(
            split_messages(" MCU&BAT&58 MCU&FW&1.8 "),
            ["MCU&BAT&58", "MCU&FW&1.8"]
        );
        assert_eq!(split_messages("junkMCU&D"), ["junk", "MCU&D"]);
        assert_eq!(split_messages("\0 \0"), Vec::<&str>::new());
    }

    proptest! {
        #[test]
        fn parsing_never_panics(text in ".*") {
            for part in split_messages(&text) {
                let _ = Message::parse(part);
            }
        }

        #[test]
        fn splitting_loses_only_padding(text in "(MCU&[A-Z&0-9]{0,8}|[a-z ]{0,3}|\0){0,6}") {
            let joined: String = split_messages(&text).concat();
            let expected: String = text.chars().filter(|c| *c != '\0' && *c != ' ').collect();
            prop_assert_eq!(joined.replace(' ', ""), expected);
        }
    }
}
