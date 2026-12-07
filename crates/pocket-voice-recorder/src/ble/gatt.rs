//! Raw GATT access over btleplug.

use std::time::Duration;

use btleplug::api::{Central as _, CentralEvent, CharPropFlags, Peripheral as _, WriteType};
use btleplug::platform::Peripheral;
use futures::StreamExt as _;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{BleTransport, link_error, prefer_le_bearer};
use crate::error::{LinkError, Result};
use crate::gatt::{
    Characteristic, GattLink, GattTransport, Notification, Notifications, Properties, Service,
};

fn properties(flags: CharPropFlags) -> Properties {
    Properties {
        read: flags.contains(CharPropFlags::READ),
        write: flags.contains(CharPropFlags::WRITE),
        write_without_response: flags.contains(CharPropFlags::WRITE_WITHOUT_RESPONSE),
        notify: flags.contains(CharPropFlags::NOTIFY),
        indicate: flags.contains(CharPropFlags::INDICATE),
        broadcast: flags.contains(CharPropFlags::BROADCAST),
    }
}

/// A raw Bluetooth connection.
#[derive(Debug)]
pub struct BleGatt {
    peripheral: Peripheral,
    forwarder: JoinHandle<()>,
}

impl BleGatt {
    fn characteristic(&self, uuid: Uuid) -> Result<btleplug::api::Characteristic, LinkError> {
        self.peripheral
            .characteristics()
            .into_iter()
            .find(|c| c.uuid == uuid)
            .ok_or_else(|| LinkError::new(format!("characteristic {uuid} not found")))
    }

    /// The connected peripheral, for direct access to btleplug.
    pub fn peripheral(&self) -> &Peripheral {
        &self.peripheral
    }
}

impl GattTransport for BleTransport {
    type Gatt = BleGatt;

    async fn open_gatt(
        &self,
        address: &str,
        timeout: Duration,
    ) -> Result<(BleGatt, Notifications)> {
        prefer_le_bearer(address).await;
        let peripheral = self.peripheral(address, timeout).await?;
        tokio::time::timeout(timeout, peripheral.connect())
            .await
            .map_err(|_| LinkError::new(format!("connecting timed out after {timeout:?}")))?
            .map_err(link_error("connecting"))?;
        let opened = async {
            peripheral
                .discover_services_with_timeout(timeout)
                .await
                .map_err(link_error("discovering services"))?;
            let mut notifications = peripheral
                .notifications()
                .await
                .map_err(link_error("opening notifications"))?;
            let mut central = self
                .adapter
                .events()
                .await
                .map_err(link_error("watching the adapter"))?;
            let (sender, receiver) = mpsc::unbounded_channel();
            let id = peripheral.id();
            let forwarder = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        notification = notifications.next() => match notification {
                            Some(n) => {
                                let notification = Notification {
                                    characteristic: n.uuid,
                                    data: n.value,
                                };
                                if sender.send(notification).is_err() {
                                    return;
                                }
                            }
                            None => return,
                        },
                        event = central.next() => match event {
                            Some(CentralEvent::DeviceDisconnected(gone)) if gone == id => return,
                            Some(_) => {}
                            None => return,
                        },
                    }
                }
            });
            Ok::<_, LinkError>((
                BleGatt {
                    peripheral: peripheral.clone(),
                    forwarder,
                },
                receiver,
            ))
        }
        .await;
        match opened {
            Ok(opened) => Ok(opened),
            Err(error) => {
                let _ = peripheral.disconnect().await;
                Err(error.into())
            }
        }
    }
}

impl GattLink for BleGatt {
    fn services(&self) -> Vec<Service> {
        self.peripheral
            .services()
            .into_iter()
            .map(|service| Service {
                uuid: service.uuid,
                characteristics: service
                    .characteristics
                    .into_iter()
                    .map(|c| Characteristic {
                        uuid: c.uuid,
                        properties: properties(c.properties),
                        descriptors: c.descriptors.into_iter().map(|d| d.uuid).collect(),
                    })
                    .collect(),
            })
            .collect()
    }

    async fn read(&self, characteristic: Uuid) -> Result<Vec<u8>, LinkError> {
        let characteristic = self.characteristic(characteristic)?;
        self.peripheral
            .read(&characteristic)
            .await
            .map_err(link_error("reading"))
    }

    async fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        with_response: bool,
    ) -> Result<(), LinkError> {
        let characteristic = self.characteristic(characteristic)?;
        let kind = if with_response {
            WriteType::WithResponse
        } else {
            WriteType::WithoutResponse
        };
        self.peripheral
            .write(&characteristic, data, kind)
            .await
            .map_err(link_error("writing"))
    }

    async fn subscribe(&self, characteristic: Uuid) -> Result<(), LinkError> {
        let characteristic = self.characteristic(characteristic)?;
        self.peripheral
            .subscribe(&characteristic)
            .await
            .map_err(link_error("subscribing"))
    }

    async fn disconnect(&self) -> Result<(), LinkError> {
        let result = self
            .peripheral
            .disconnect()
            .await
            .map_err(link_error("disconnecting"));
        self.forwarder.abort();
        result
    }
}

impl Drop for BleGatt {
    fn drop(&mut self) {
        self.forwarder.abort();
    }
}
