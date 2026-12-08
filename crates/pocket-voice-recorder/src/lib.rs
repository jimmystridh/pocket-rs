//! Talk to a [Pocket](https://heypocket.com) AI voice recorder without the vendor app or
//! cloud: pair it, read its status, start, pause and stop recordings and hear them as
//! they are made, list, download and delete recordings over Bluetooth LE or its WiFi
//! access point, and keep it connected as its phone app does.
//!
//! This is a Rust port of the device-facing parts of
//! [pocket-libre](https://github.com/shahcolate/pocket-libre). The protocol it implements
//! is described in `docs/protocol.md` in the repository.
//!
//! # Layers
//!
//! - [`protocol`]: the GATT layout and the `APP&`/`MCU&` text commands, as types.
//! - [`Connection`] and [`Pocket`]: one connection, before and after a session key is
//!   accepted, with typed operations (status, listing, Bluetooth download, delete,
//!   recording control, [`Pocket::events`] and [`Pocket::live_audio`]).
//! - [`download::fetch`] and [`pair::pair`]: workflows over fresh connections, with
//!   upstream's retry and safety rules.
//! - [`store::Store`], [`sync`] and [`cleanup`]: where downloads go, downloading what is
//!   missing, and deleting from the device only what has a verified copy.
//! - [`agent`]: one connection kept open, followed and shared with other clients, with
//!   live copies of recordings and a download as each one stops.
//! - [`Transport`] and [`Link`]: the seam to the radio. [`ble::BleTransport`] is the real
//!   one; [`sim::SimulatedPocket`] (feature `simulator`) is an in-memory device for tests.
//!
//! # Example
//!
//! ```no_run
//! # async fn example() -> pocket_voice_recorder::Result<()> {
//! use pocket_voice_recorder::{Pocket, SessionKey, ble::BleTransport};
//!
//! let transport = BleTransport::new().await?;
//! let key: SessionKey = "ABCDEFGH12345678".parse()?;
//! let pocket = Pocket::connect(&transport, "12345678-90AB-CDEF-1234-567890ABCDEF", &key).await?;
//! println!("battery: {}%", pocket.battery().await?);
//! for recording in pocket.recordings().await? {
//!     println!("{recording}");
//! }
//! pocket.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! The library never prints. Long-running operations report progress through callbacks
//! and log through [`tracing`].

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![deny(missing_docs)]

#[cfg(feature = "ble")]
pub mod agent;
pub mod ble;
mod ble_download;
pub mod cleanup;
pub mod download;
mod error;
pub mod gatt;
pub mod link;
mod listing;
pub mod lock;
pub mod pair;
pub mod protocol;
pub mod recording;
pub mod repair;
mod session;
#[cfg(any(test, feature = "simulator"))]
pub mod sim;
pub mod store;
pub mod sync;
mod types;
pub mod watch;
pub mod wifi;

pub use ble_download::{BleTransfer, BlockDeduper, TransferProgress};
pub use error::{Error, LinkError, Result};
pub use link::{Link, LinkEvent, LinkEvents, Transport};
pub use listing::Listing;
pub use recording::{DeviceEvent, Events, LiveAudio, LivePacket, StartedRecording, StopOutcome};
pub use session::{
    Connection, DeleteOutcome, DeviceStatus, LoginOutcome, Mark, Pocket, Received, Timing,
};
pub use types::{
    Advertisement, DeviceState, Firmware, FirmwareSupport, Mode, Recording, RecordingDate,
    RecordingId, RecordingName, SessionKey, Storage, group_thousands, is_likely_pocket, is_safe_id,
    same_address, sort_chronologically,
};
