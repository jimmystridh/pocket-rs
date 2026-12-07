//! What the CLI needs from the machine it runs on: the Bluetooth radio, this machine's
//! WiFi, the transfer socket, and Ctrl-C. Tests substitute a simulated device.

use std::future::Future;

use anyhow::Result;
use pocket_voice_recorder::Transport;
use pocket_voice_recorder::ble::BleTransport;
use pocket_voice_recorder::gatt::GattTransport;
use pocket_voice_recorder::wifi::host::{Auto, BackendKind, ManualStep, RealSystem, System};
use pocket_voice_recorder::wifi::{Dialer, HostWifi, TcpDialer};
use tokio::sync::OnceCell;

/// The machine.
pub trait Platform: Sync {
    /// The Bluetooth transport.
    type Transport: Transport + GattTransport;
    /// This machine's WiFi.
    type HostWifi: HostWifi;
    /// The transfer socket.
    type Dialer: Dialer;
    /// Programs and routes, for `doctor`.
    type System: System;

    /// The Bluetooth transport, opened on first use.
    fn transport(&self) -> impl Future<Output = Result<&Self::Transport>> + Send;

    /// A way to move this machine onto the device's access point.
    fn host_wifi(
        &self,
        kind: BackendKind,
        iface: Option<String>,
        prompt: Box<dyn FnMut(ManualStep) + Send>,
    ) -> Self::HostWifi;

    /// The transfer socket.
    fn dialer(&self) -> Self::Dialer;

    /// The operating system.
    fn system(&self) -> &Self::System;

    /// Resolves when the user presses Ctrl-C.
    fn interrupted(&self) -> impl Future<Output = ()> + Send;
}

/// This machine.
#[derive(Debug, Default)]
pub struct RealPlatform {
    transport: OnceCell<BleTransport>,
}

impl Platform for RealPlatform {
    type Transport = BleTransport;
    type HostWifi = Auto<RealSystem>;
    type Dialer = TcpDialer;
    type System = RealSystem;

    async fn transport(&self) -> Result<&BleTransport> {
        Ok(self.transport.get_or_try_init(BleTransport::new).await?)
    }

    fn host_wifi(
        &self,
        kind: BackendKind,
        iface: Option<String>,
        prompt: Box<dyn FnMut(ManualStep) + Send>,
    ) -> Auto<RealSystem> {
        Auto::new(kind, RealSystem, iface, prompt)
    }

    fn dialer(&self) -> TcpDialer {
        TcpDialer::default()
    }

    fn system(&self) -> &RealSystem {
        &RealSystem
    }

    async fn interrupted(&self) {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
