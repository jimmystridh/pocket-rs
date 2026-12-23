//! Downloading over the device's WiFi access point, at about 1 MB/s instead of
//! Bluetooth's tens of KB/s. Decoded on firmware 1.8 (WiFi firmware V9) and confirmed on
//! 1.7.
//!
//! Over Bluetooth, `APP&WIFIO` raises a hidden WPA2 access point whose password is the
//! first 8 characters of the session key, and `APP&WIFI` reports its SSID and password.
//! This machine joins it (a [`HostWifi`] backend does that), and the device reports
//! `WIFIS=1`. For each file: open a TCP connection to `192.168.200.1:8475`, request the
//! file as a normal Bluetooth transfer, switch it to WiFi with `APP&U&WIFI`, and read
//! exactly the announced number of bytes followed by a fixed 10-byte end marker. The
//! device serves two transfer connections per access point session on 1.8 and one on
//! 1.7; restarting the access point resets the count. [`WifiSession`] does all of this.

pub mod discover;
pub mod host;
mod receive;
mod session;

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

pub use host::{HostWifi, HostWifiError};
pub use receive::{ReceiveOptions, Received, receive};
pub use session::{
    Job, MIN_BATTERY_PERCENT, WifiBatchEvent, WifiEvent, WifiOptions, WifiSession, WifiTransfer,
    download_each, preflight,
};

use crate::protocol::{TRANSFER_HOST, TRANSFER_PORT};

/// Why a WiFi transfer failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WifiError {
    /// The device closed or reset the transfer connection before sending any of the
    /// file. Seen on firmware 1.8; the file can be tried again on a fresh access point.
    #[error("the device dropped the transfer connection before sending any data: {0}")]
    Dropped(String),
    /// The transfer ended or stalled part way. Seen on firmware 1.8; the file can be
    /// tried again on a fresh access point.
    #[error("{0}")]
    Incomplete(String),
    /// The device did not start the transfer.
    #[error("{0}")]
    Transfer(String),
    /// The access point did not come up.
    #[error("{0}")]
    AccessPoint(String),
    /// This machine could not join the access point, or the device never saw it.
    #[error("{0}")]
    Join(String),
    /// The firmware is not known to support WiFi transfer.
    #[error(
        "this device runs firmware {0}; WiFi transfer works on firmware 1.7 and 1.8, and \
         other firmware may behave differently"
    )]
    UnsupportedFirmware(String),
    /// The battery is too low to run the access point.
    #[error("the battery is at {0}%; the device needs more than 10% for a WiFi transfer")]
    LowBattery(u8),
    /// The transfer socket did not accept a connection.
    #[error("{0}")]
    Connect(String),
    /// The downloaded file could not be written.
    #[error("could not write the download: {0}")]
    Write(#[source] io::Error),
}

/// Opens connections to the device's transfer socket.
pub trait Dialer: Send + Sync {
    /// The connection type.
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// Opens one connection.
    fn dial(&self) -> impl Future<Output = io::Result<Self::Stream>> + Send;
}

/// Dials the transfer socket over TCP: by default `192.168.200.1:8475`.
#[derive(Debug, Clone)]
pub struct TcpDialer {
    /// Where the socket listens.
    pub address: SocketAddr,
    /// How long one connection attempt may take.
    pub timeout: Duration,
}

impl Default for TcpDialer {
    fn default() -> Self {
        Self {
            address: SocketAddr::from((TRANSFER_HOST, TRANSFER_PORT)),
            timeout: Duration::from_secs(3),
        }
    }
}

impl Dialer for TcpDialer {
    type Stream = tokio::net::TcpStream;

    async fn dial(&self) -> io::Result<Self::Stream> {
        tokio::time::timeout(self.timeout, tokio::net::TcpStream::connect(self.address))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connection timed out"))?
    }
}
