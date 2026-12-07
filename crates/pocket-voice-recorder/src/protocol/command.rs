use std::fmt;

use jiff::Timestamp;

use super::COMMAND_PREFIX;
use crate::types::{RecordingDate, RecordingId, SessionKey};

/// A command the app sends to the device, written as `APP&<command>`.
///
/// [`Display`](fmt::Display) shows the command with the session key hidden, for logs;
/// [`encode`](Self::encode) gives the bytes to send.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    /// `SK&<key>`: authenticate the connection (and pair a freshly reset device).
    SessionKey(SessionKey),
    /// `BAT`: battery percentage.
    Battery,
    /// `FW`: firmware version.
    Firmware,
    /// `WF`: WiFi module firmware version.
    WifiFirmware,
    /// `SPACE`: free and total storage.
    Space,
    /// `STE`: device state.
    State,
    /// `T&YYYYMMDDHHmmss`: set the clock, in UTC as the vendor app does. Recordings are
    /// named after this clock.
    SetTime(Timestamp),
    /// `MAC`: the device's MAC address.
    Mac,
    /// `GET&USB`: whether USB mass storage is on.
    GetUsb,
    /// `USB&<0|1>`: switch USB mass storage.
    SetUsb(bool),
    /// `REC&SECEN`: the side switch's position, answered `REC&CON` or `REC&CALL`.
    SwitchPosition,
    /// `STA`: start a recording, answered `REC&<position>` and `STA&<name>`.
    StartRecording,
    /// `PAU`: pause the recording, answered `PAU`.
    PauseRecording,
    /// `RESU`: resume a paused recording, answered `RESU`.
    ResumeRecording,
    /// `STO`: stop the recording, answered `STO`; nothing answers it when idle.
    StopRecording,
    /// `VER`: probed by the vendor app on connect; firmware 1.8 answers `UNKNOWN`.
    Version,
    /// `FEAT`: probed by the vendor app on connect; firmware 1.8 answers `UNKNOWN`.
    Features,
    /// `LIST_DIRS`: the dates with recordings.
    ListDates,
    /// `LIST&<date>`: the recordings of a date.
    List(RecordingDate),
    /// `D&<date>&<name>`: delete a recording.
    Delete(RecordingId),
    /// `U&<date>&<name>`: start a Bluetooth transfer of a recording.
    Transfer(RecordingId),
    /// `U&WIFI`: switch the running Bluetooth transfer to the WiFi socket. Never send it
    /// without a transfer connection open: the device hangs and later reports `SHUT`.
    SwitchToWifi,
    /// `WIFIO`: raise the access point.
    WifiUp,
    /// `WIFIC`: lower the access point.
    WifiDown,
    /// `WIFI`: the access point's SSID and password.
    WifiCredentials,
    /// `WIFIS`: the access point's state.
    WifiStatus,
    /// `WPING`: heartbeat while the access point is up.
    WifiPing,
    /// Anything else, sent as `APP&<text>`.
    Raw(String),
}

impl Command {
    /// The text after `APP&`, with the real session key.
    fn body(&self, reveal_key: bool) -> String {
        match self {
            Self::SessionKey(key) if reveal_key => format!("SK&{}", key.expose()),
            Self::SessionKey(_) => "SK&****".to_owned(),
            Self::Battery => "BAT".to_owned(),
            Self::Firmware => "FW".to_owned(),
            Self::WifiFirmware => "WF".to_owned(),
            Self::Space => "SPACE".to_owned(),
            Self::State => "STE".to_owned(),
            Self::SetTime(when) => {
                format!("T&{}", when.strftime("%Y%m%d%H%M%S"))
            }
            Self::Mac => "MAC".to_owned(),
            Self::GetUsb => "GET&USB".to_owned(),
            Self::SetUsb(on) => format!("USB&{}", u8::from(*on)),
            Self::SwitchPosition => "REC&SECEN".to_owned(),
            Self::StartRecording => "STA".to_owned(),
            Self::PauseRecording => "PAU".to_owned(),
            Self::ResumeRecording => "RESU".to_owned(),
            Self::StopRecording => "STO".to_owned(),
            Self::Version => "VER".to_owned(),
            Self::Features => "FEAT".to_owned(),
            Self::ListDates => "LIST_DIRS".to_owned(),
            Self::List(date) => format!("LIST&{date}"),
            Self::Delete(id) => format!("D&{}&{}", id.date, id.name),
            Self::Transfer(id) => format!("U&{}&{}", id.date, id.name),
            Self::SwitchToWifi => "U&WIFI".to_owned(),
            Self::WifiUp => "WIFIO".to_owned(),
            Self::WifiDown => "WIFIC".to_owned(),
            Self::WifiCredentials => "WIFI".to_owned(),
            Self::WifiStatus => "WIFIS".to_owned(),
            Self::WifiPing => "WPING".to_owned(),
            Self::Raw(text) => text.clone(),
        }
    }

    /// The bytes written to the command characteristic.
    pub fn encode(&self) -> Vec<u8> {
        format!("{COMMAND_PREFIX}{}", self.body(true)).into_bytes()
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{COMMAND_PREFIX}{}", self.body(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(command: &Command) -> String {
        String::from_utf8(command.encode()).unwrap()
    }

    #[test]
    fn commands_encode_as_captured() {
        let id = RecordingId::parse("2026-03-26", "20260326014509").unwrap();
        let cases = [
            (Command::Battery, "APP&BAT"),
            (Command::Firmware, "APP&FW"),
            (Command::Space, "APP&SPACE"),
            (Command::State, "APP&STE"),
            (Command::GetUsb, "APP&GET&USB"),
            (Command::SetUsb(true), "APP&USB&1"),
            (Command::SetUsb(false), "APP&USB&0"),
            (Command::ListDates, "APP&LIST_DIRS"),
            (Command::List(id.date.clone()), "APP&LIST&2026-03-26"),
            (
                Command::Delete(id.clone()),
                "APP&D&2026-03-26&20260326014509",
            ),
            (Command::Transfer(id), "APP&U&2026-03-26&20260326014509"),
            (Command::SwitchToWifi, "APP&U&WIFI"),
            (Command::WifiUp, "APP&WIFIO"),
            (Command::WifiDown, "APP&WIFIC"),
            (Command::WifiCredentials, "APP&WIFI"),
            (Command::WifiStatus, "APP&WIFIS"),
            (Command::WifiPing, "APP&WPING"),
            (Command::SwitchPosition, "APP&REC&SECEN"),
            (Command::StartRecording, "APP&STA"),
            (Command::PauseRecording, "APP&PAU"),
            (Command::ResumeRecording, "APP&RESU"),
            (Command::StopRecording, "APP&STO"),
            (Command::Version, "APP&VER"),
            (Command::Features, "APP&FEAT"),
        ];
        for (command, expected) in cases {
            assert_eq!(encoded(&command), expected);
        }
    }

    #[test]
    fn set_time_sends_utc() {
        let when: Timestamp = "2026-10-03T14:32:16+02:00".parse().unwrap();
        assert_eq!(encoded(&Command::SetTime(when)), "APP&T&20261003123216");
    }

    #[test]
    fn the_key_is_sent_but_never_displayed() {
        let command = Command::SessionKey(SessionKey::new("ABCDEFGH12345678").unwrap());
        assert_eq!(encoded(&command), "APP&SK&ABCDEFGH12345678");
        assert_eq!(command.to_string(), "APP&SK&****");
        assert!(!format!("{command:?}").contains("ABCDEFGH"));
    }
}
