//! The Pocket's wire protocol: GATT layout, the `APP&`/`MCU&` text commands, and the
//! constants of its audio format and WiFi transfer.
//!
//! The app writes `APP&<command>` to [`uuids::COMMAND`]; the device answers
//! `MCU&<reply>` as notifications on the same characteristic, and streams MP3 audio
//! on [`uuids::AUDIO`]. One notification can carry several replies back to back
//! ([`split_messages`]). The full write-up is `docs/protocol.md`, copied from upstream
//! pocket-libre's PROTOCOL.md.

mod command;
mod message;

pub use command::Command;
pub use message::{FileEntry, Message, split_messages};

/// GATT services and characteristics, as identified on firmware 1.8 (see the GATT
/// service map in `docs/protocol.md`).
pub mod uuids {
    use uuid::Uuid;

    /// Standard Battery service. The vendor app does not use it.
    pub const BATTERY_SERVICE: Uuid = Uuid::from_u128(0x0000_180f_0000_1000_8000_0080_5f9b_34fb);
    /// Standard Battery Level characteristic.
    pub const BATTERY_LEVEL: Uuid = Uuid::from_u128(0x0000_2a19_0000_1000_8000_0080_5f9b_34fb);

    /// UART-like service `FFD0`, unused by the vendor app.
    pub const UART_SERVICE: Uuid = Uuid::from_u128(0x0000_ffd0_0000_1000_8000_0080_5f9b_34fb);
    /// `FFD1`: UART TX (write).
    pub const UART_TX: Uuid = Uuid::from_u128(0x0000_ffd1_0000_1000_8000_0080_5f9b_34fb);
    /// `FFD2`: UART RX (notify). Subscribing to it on firmware 1.8 drops the connection.
    pub const UART_RX: Uuid = Uuid::from_u128(0x0000_ffd2_0000_1000_8000_0080_5f9b_34fb);
    /// `FFD3`: UART bidirectional.
    pub const UART_BIDI: Uuid = Uuid::from_u128(0x0000_ffd3_0000_1000_8000_0080_5f9b_34fb);

    /// The primary service, `001120A0`. Everything the vendor app does goes through it.
    pub const POCKET_SERVICE: Uuid = Uuid::from_u128(0x0011_20a0_2233_4455_6677_8899_1234_5678);
    /// `001120A1`: MP3 audio, as notifications (ATT handle 0x002d on firmware 1.8).
    pub const AUDIO: Uuid = Uuid::from_u128(0x0011_20a1_2233_4455_6677_8899_1234_5678);
    /// `001120A2`: where the vendor app writes its commands (handle 0x002b).
    pub const APP_COMMAND: Uuid = Uuid::from_u128(0x0011_20a2_2233_4455_6677_8899_1234_5678);
    /// `001120A3`: replies arrive here as notifications (handle 0x0030), and the device
    /// takes commands written here too, which is what upstream and this crate do.
    pub const COMMAND: Uuid = Uuid::from_u128(0x0011_20a3_2233_4455_6677_8899_1234_5678);

    /// `E49A3001`: present, unused by the vendor app.
    pub const CUSTOM1_SERVICE: Uuid = Uuid::from_u128(0xe49a_3001_f69a_11e8_8eb2_f280_1f1b_9fd1);
    /// `E49A25F8`: present, unused by the vendor app.
    pub const CUSTOM2_SERVICE: Uuid = Uuid::from_u128(0xe49a_25f8_f69a_11e8_8eb2_f280_1f1b_9fd1);
}

/// Prefix of the name a Pocket advertises, e.g. `PKT01_GREY_XXXXXXXX`.
pub const DEVICE_NAME_PREFIX: &str = "PKT01";

/// Prefix of every command the app writes.
pub const COMMAND_PREFIX: &str = "APP&";
/// Prefix of every reply the device sends.
pub const REPLY_PREFIX: &str = "MCU&";

/// Recordings are MPEG-2 layer III, 16 kHz mono, 32 kbps: 4000 bytes per second.
///
/// The listing's trailing field is a duration in seconds; multiply by this to estimate
/// a recording's size.
pub const BYTES_PER_SECOND: u64 = 4000;
/// The sync word that starts every frame of a Pocket recording.
pub const MP3_SYNC_WORD: [u8; 2] = [0xff, 0xf3];
/// The full 4-byte frame header of a Pocket recording.
pub const MP3_FRAME_HEADER: [u8; 4] = [0xff, 0xf3, 0x48, 0xc4];

/// A BLE transfer sends the file in blocks of this size, each split into MTU-sized
/// notifications closed by a shorter one. Firmware 1.8.9 sends the closing one twice.
pub const BLE_BLOCK_SIZE: usize = 4096;

/// The device's address on its own access point, where the transfer socket listens.
pub const TRANSFER_HOST: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 200, 1);
/// The TCP port of the WiFi transfer socket.
pub const TRANSFER_PORT: u16 = 8475;
/// The 10 bytes that follow every file on the transfer socket.
pub const END_MARKER: [u8; 10] = [0xba, 0x5a, 0x02, 0x8f, 0x04, 0xba, 0x5a, 0x02, 0x8f, 0x04];

/// The state of the device's access point, from `MCU&WIFIS&<n>`.
///
/// The meanings were confirmed on firmware 1.8 by timing them against a client's join:
/// 3 right after `APP&WIFIO`, 2 once the AP can take a client, 1 once one has joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WifiStatus {
    /// `0`: the access point is down.
    Off,
    /// `1`: a client has joined; transfers can start.
    ClientJoined,
    /// `2`: the access point is up and waiting for a client.
    WaitingForClient,
    /// `3`: the access point is coming up.
    Starting,
    /// A code not seen so far.
    Unknown(u8),
}

impl From<u8> for WifiStatus {
    fn from(code: u8) -> Self {
        match code {
            0 => Self::Off,
            1 => Self::ClientJoined,
            2 => Self::WaitingForClient,
            3 => Self::Starting,
            other => Self::Unknown(other),
        }
    }
}

impl From<WifiStatus> for u8 {
    fn from(status: WifiStatus) -> Self {
        match status {
            WifiStatus::Off => 0,
            WifiStatus::ClientJoined => 1,
            WifiStatus::WaitingForClient => 2,
            WifiStatus::Starting => 3,
            WifiStatus::Unknown(code) => code,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_codes_match_observed_order() {
        let order: Vec<WifiStatus> = [3, 2, 1, 0].into_iter().map(WifiStatus::from).collect();
        assert_eq!(
            order,
            [
                WifiStatus::Starting,
                WifiStatus::WaitingForClient,
                WifiStatus::ClientJoined,
                WifiStatus::Off
            ]
        );
        for code in 0..=9 {
            assert_eq!(u8::from(WifiStatus::from(code)), code);
        }
    }

    #[test]
    fn uuids_render_as_documented() {
        assert_eq!(
            uuids::COMMAND.to_string(),
            "001120a3-2233-4455-6677-889912345678"
        );
        assert_eq!(
            uuids::AUDIO.to_string(),
            "001120a1-2233-4455-6677-889912345678"
        );
        assert_eq!(
            uuids::BATTERY_LEVEL.to_string(),
            "00002a19-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(
            uuids::CUSTOM2_SERVICE.to_string(),
            "e49a25f8-f69a-11e8-8eb2-f2801f1b9fd1"
        );
    }

    #[test]
    fn frame_header_starts_with_the_sync_word() {
        assert_eq!(MP3_FRAME_HEADER[..2], MP3_SYNC_WORD);
    }
}
