//! Raw GATT access to a [`SimulatedPocket`], laid out like firmware 1.8's.

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{SimLink, SimulatedPocket};
use crate::error::{LinkError, Result};
use crate::gatt::{
    Characteristic, GattLink, GattTransport, Notification, Notifications, Properties, Service,
};
use crate::link::{Link as _, LinkEvent, Transport as _};
use crate::protocol::uuids;

const GENERIC_ACCESS: Uuid = Uuid::from_u128(0x0000_1800_0000_1000_8000_0080_5f9b_34fb);
const DEVICE_NAME: Uuid = Uuid::from_u128(0x0000_2a00_0000_1000_8000_0080_5f9b_34fb);

fn characteristic(uuid: Uuid, properties: Properties) -> Characteristic {
    Characteristic {
        uuid,
        properties,
        descriptors: Vec::new(),
    }
}

/// The services a 1.8 device shows.
fn services() -> Vec<Service> {
    let read = Properties {
        read: true,
        ..Properties::default()
    };
    let notify = Properties {
        notify: true,
        ..Properties::default()
    };
    let write = Properties {
        write: true,
        ..Properties::default()
    };
    vec![
        Service {
            uuid: GENERIC_ACCESS,
            characteristics: vec![characteristic(DEVICE_NAME, read)],
        },
        Service {
            uuid: uuids::BATTERY_SERVICE,
            characteristics: vec![characteristic(
                uuids::BATTERY_LEVEL,
                Properties {
                    notify: true,
                    ..read
                },
            )],
        },
        Service {
            uuid: uuids::POCKET_SERVICE,
            characteristics: vec![
                characteristic(uuids::AUDIO, notify),
                characteristic(uuids::APP_COMMAND, write),
                characteristic(
                    uuids::COMMAND,
                    Properties {
                        write_without_response: true,
                        notify: true,
                        ..Properties::default()
                    },
                ),
            ],
        },
        Service {
            uuid: uuids::UART_SERVICE,
            characteristics: vec![
                characteristic(uuids::UART_TX, write),
                characteristic(uuids::UART_RX, notify),
            ],
        },
    ]
}

/// A raw connection to a [`SimulatedPocket`].
#[derive(Debug)]
pub struct SimGatt {
    link: SimLink,
    forwarder: JoinHandle<()>,
}

impl GattTransport for SimulatedPocket {
    type Gatt = SimGatt;

    async fn open_gatt(
        &self,
        address: &str,
        timeout: Duration,
    ) -> Result<(SimGatt, Notifications)> {
        let (link, mut events) = self.connect(address, timeout).await?;
        let (sender, receiver) = mpsc::unbounded_channel();
        let forwarder = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let (characteristic, data) = match event {
                    LinkEvent::Reply(data) => (uuids::COMMAND, data),
                    LinkEvent::Audio(data) => (uuids::AUDIO, data),
                    LinkEvent::Disconnected => return,
                };
                if sender
                    .send(Notification {
                        characteristic,
                        data,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Ok((SimGatt { link, forwarder }, receiver))
    }
}

impl GattLink for SimGatt {
    fn services(&self) -> Vec<Service> {
        services()
    }

    async fn read(&self, characteristic: Uuid) -> std::result::Result<Vec<u8>, LinkError> {
        let state = self.link.sim.state();
        match characteristic {
            c if c == DEVICE_NAME => Ok(state.name.clone().into_bytes()),
            c if c == uuids::BATTERY_LEVEL => Ok(vec![state.battery]),
            _ => Err(LinkError::new("not readable")),
        }
    }

    async fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        _with_response: bool,
    ) -> std::result::Result<(), LinkError> {
        if characteristic == uuids::COMMAND || characteristic == uuids::APP_COMMAND {
            self.link.write_command(data).await
        } else {
            Ok(())
        }
    }

    async fn subscribe(&self, characteristic: Uuid) -> std::result::Result<(), LinkError> {
        match characteristic {
            c if c == uuids::AUDIO => self.link.set_audio_subscription(true).await,
            c if c == uuids::UART_RX => {
                // As on firmware 1.8.
                self.link.sim.drop_link();
                Err(LinkError::new("the device dropped the connection"))
            }
            _ => Ok(()),
        }
    }

    async fn disconnect(&self) -> std::result::Result<(), LinkError> {
        self.forwarder.abort();
        self.link.disconnect().await
    }
}

impl Drop for SimGatt {
    fn drop(&mut self) {
        self.forwarder.abort();
    }
}
