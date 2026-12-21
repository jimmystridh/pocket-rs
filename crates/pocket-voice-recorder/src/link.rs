//! The seam between the protocol and the radio.
//!
//! A [`Transport`] finds devices and opens [`Link`]s to them. A link writes commands and
//! switches the audio subscription; everything the device sends arrives on the
//! [`LinkEvents`] channel returned with it. The Bluetooth transport ([`crate::ble`]) and
//! the simulator ([`crate::sim`]) both implement these, so everything above them is
//! tested without hardware.

use std::future::Future;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::error::{LinkError, Result};
use crate::types::Advertisement;

/// Something the device sent, or the end of the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// A notification on the command characteristic: one or more `MCU&` replies.
    Reply(Vec<u8>),
    /// A notification on the audio characteristic.
    Audio(Vec<u8>),
    /// The connection is gone. Nothing follows it.
    Disconnected,
}

/// The events of one connection, in the order they arrived.
pub type LinkEvents = mpsc::UnboundedReceiver<LinkEvent>;

/// One connection to a device.
pub trait Link: Send + Sync + 'static {
    /// Waits until this connection may write, where it shares the device with others; a
    /// connection of its own always may. What arrives afterwards answers this one.
    fn take_turn(&self) -> impl Future<Output = Result<(), LinkError>> + Send {
        async { Ok(()) }
    }

    /// Writes an encoded command (`APP&…`) to the command characteristic.
    fn write_command(&self, payload: &[u8]) -> impl Future<Output = Result<(), LinkError>> + Send;

    /// Subscribes to or unsubscribes from the audio characteristic. A Bluetooth transfer
    /// runs only while something is subscribed.
    fn set_audio_subscription(
        &self,
        subscribed: bool,
    ) -> impl Future<Output = Result<(), LinkError>> + Send;

    /// Closes the connection.
    fn disconnect(&self) -> impl Future<Output = Result<(), LinkError>> + Send;
}

/// Finds devices and connects to them.
pub trait Transport: Send + Sync {
    /// The links this transport opens.
    type Link: Link;

    /// Every device that advertised within `duration`.
    fn scan(&self, duration: Duration) -> impl Future<Output = Result<Vec<Advertisement>>> + Send;

    /// The device with `address`, if it advertises within `timeout`.
    fn find(
        &self,
        address: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<Option<Advertisement>>> + Send;

    /// Connects to the device with `address`, subscribed to its replies.
    fn connect(
        &self,
        address: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<(Self::Link, LinkEvents)>> + Send;
}

impl<T: Transport> Transport for &T {
    type Link = T::Link;

    fn scan(&self, duration: Duration) -> impl Future<Output = Result<Vec<Advertisement>>> + Send {
        (**self).scan(duration)
    }

    fn find(
        &self,
        address: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<Option<Advertisement>>> + Send {
        (**self).find(address, timeout)
    }

    fn connect(
        &self,
        address: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<(Self::Link, LinkEvents)>> + Send {
        (**self).connect(address, timeout)
    }
}
