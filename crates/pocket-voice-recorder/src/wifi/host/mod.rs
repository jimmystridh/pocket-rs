//! Moving this machine's WiFi onto the device's access point and back.
//!
//! Each backend remembers the network it was on, joins the device with a temporary
//! profile, and on [`restore`](HostWifi::restore) rejoins the original network and
//! removes the profile. The device's SSID is hidden, so profiles are marked hidden: the
//! OS then probes for the SSID directly instead of waiting for it to appear in a scan.
//!
//! `join` never re-issues a connect while one is still in progress: that disconnects
//! and reconnects, and the device drops its transfer socket when its client leaves.

use std::future::Future;

use tokio::time::Instant;

/// This machine's WiFi could not be switched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostWifiError(pub String);

impl HostWifiError {
    /// An error described by `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// A way of moving this machine onto the device's access point and back.
pub trait HostWifi: Send {
    /// A short name for messages, e.g. `networkmanager`.
    fn name(&self) -> &'static str;

    /// Finds the WiFi interface and remembers the network it is on.
    fn setup(&mut self) -> impl Future<Output = Result<(), HostWifiError>> + Send;

    /// Creates the temporary profile for the device's network.
    fn prepare(
        &mut self,
        ssid: &str,
        password: &str,
    ) -> impl Future<Output = Result<(), HostWifiError>> + Send;

    /// Joins the device's network, trying until `deadline`. True once this machine has
    /// an address on the device's subnet.
    fn join(
        &mut self,
        ssid: &str,
        deadline: Instant,
    ) -> impl Future<Output = Result<bool, HostWifiError>> + Send;

    /// Leaves the device's network but keeps the profile, to join again after the
    /// access point restarts.
    fn leave(&mut self) -> impl Future<Output = Result<(), HostWifiError>> + Send;

    /// Rejoins the original network and removes the temporary profile.
    fn restore(&mut self) -> impl Future<Output = Result<(), HostWifiError>> + Send;
}
