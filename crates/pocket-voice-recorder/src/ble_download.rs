//! Downloading a recording over Bluetooth.
//!
//! `APP&U&<date>&<name>` starts the transfer; the device announces the size
//! (`MCU&U&<size>`), streams the file as audio notifications, and ends with `MCU&OFF`.
//! The transfer only runs while the audio characteristic is subscribed.

use tokio::time::Instant;

use crate::error::{Error, Result};
use crate::link::Link;
use crate::protocol::{BLE_BLOCK_SIZE, Command, Message};
use crate::session::Pocket;
use crate::types::Recording;

/// Where audio notifications go.
#[derive(Debug, Default)]
pub(crate) enum AudioSink {
    /// Nothing is subscribed.
    #[default]
    Off,
    /// Subscribed only so a transfer runs (the WiFi path switches it away).
    Discard {
        /// Bytes thrown away.
        bytes: u64,
    },
    /// A Bluetooth download in progress.
    Collect(Collector),
}

impl AudioSink {
    /// Takes `packet` for a download; false if none is running, so it is live audio.
    pub(crate) fn feed(&mut self, packet: &[u8]) -> bool {
        match self {
            Self::Off => return false,
            Self::Discard { bytes } => *bytes += packet.len() as u64,
            Self::Collect(collector) => collector.feed(packet),
        }
        true
    }

    fn received(&self) -> u64 {
        match self {
            Self::Collect(collector) => collector.received,
            Self::Discard { bytes } => *bytes,
            Self::Off => 0,
        }
    }
}

/// Drops the duplicate notification firmware 1.8.9 sends.
///
/// The device sends a file in 4096-byte blocks, each split into MTU-sized notifications
/// with a short one at the end (16 × 244 + 192 with a 247-byte MTU). Firmware 1.8.9 sends
/// that closing notification twice, and the announced size counts both copies (upstream
/// #42). A notification is dropped only when it comes right after a short one that closed
/// a block exactly and is byte-identical to it, so a quiet passage, whose packets can
/// repeat, is never touched.
#[derive(Debug, Default)]
pub struct BlockDeduper {
    block_fill: usize,
    block_tail: Option<Vec<u8>>,
    max_packet: usize,
}

impl BlockDeduper {
    /// True to keep `packet`, false if it is the duplicate of a block's closing packet.
    pub fn accept(&mut self, packet: &[u8]) -> bool {
        if self.block_tail.take().as_deref() == Some(packet) {
            return false;
        }
        self.max_packet = self.max_packet.max(packet.len());
        self.block_fill += packet.len();
        if self.block_fill == BLE_BLOCK_SIZE && packet.len() < self.max_packet {
            self.block_tail = Some(packet.to_vec());
        }
        self.block_fill %= BLE_BLOCK_SIZE;
        true
    }
}

/// The audio of one Bluetooth download.
#[derive(Debug, Default)]
pub(crate) struct Collector {
    data: Vec<u8>,
    /// Everything that arrived, duplicates included: the announced size counts them.
    received: u64,
    duplicate_bytes: u64,
    deduper: BlockDeduper,
}

impl Collector {
    fn feed(&mut self, packet: &[u8]) {
        self.received += packet.len() as u64;
        if self.deduper.accept(packet) {
            self.data.extend_from_slice(packet);
        } else {
            self.duplicate_bytes += packet.len() as u64;
        }
    }
}

/// How far a transfer has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferProgress {
    /// Bytes received so far.
    pub received: u64,
    /// The size the device announced, once it has.
    pub total: Option<u64>,
}

/// What one Bluetooth transfer delivered. Whether to trust it is the caller's call; see
/// [`is_complete`](Self::is_complete) and [`is_verified`](Self::is_verified).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleTransfer {
    /// The audio, without firmware 1.8.9's duplicate notifications.
    pub data: Vec<u8>,
    /// The size the device announced (`MCU&U&<size>`), if it did.
    pub announced: Option<u64>,
    /// Bytes that arrived, duplicates included.
    pub received: u64,
    /// Bytes of duplicate notifications dropped.
    pub duplicate_bytes: u64,
    /// The connection dropped during the transfer.
    pub link_lost: bool,
}

impl BleTransfer {
    /// Neither cut short by a dropped link nor short of the announced size.
    pub fn is_complete(&self) -> bool {
        !self.link_lost && self.announced.is_none_or(|size| self.received >= size)
    }

    /// The device announced a size and exactly that many bytes arrived. Only a verified
    /// download may later justify deleting the recording from the device.
    pub fn is_verified(&self) -> bool {
        !self.link_lost
            && self
                .announced
                .is_some_and(|size| size > 0 && size == self.received)
    }
}

impl<L: Link> Pocket<L> {
    /// Downloads a recording over Bluetooth, calling `progress` as data arrives.
    ///
    /// Returns whatever arrived, even if the transfer stalled or the link dropped, so
    /// the caller decides what to keep; [`crate::download`] retries and checks it.
    pub async fn download_ble(
        &self,
        recording: &Recording,
        mut progress: impl FnMut(TransferProgress) + Send,
    ) -> Result<BleTransfer> {
        let core = &self.core;
        core.link().take_turn().await?;
        self.ensure_not_recording("download").await?;
        let timing = core.timing.clone();
        *core.mailbox.audio() = AudioSink::Collect(Collector::default());
        if let Err(error) = core.link().set_audio_subscription(true).await {
            *core.mailbox.audio() = AudioSink::Off;
            return Err(error.into());
        }

        let mut changed = core.mailbox.subscribe();
        let started = core.send(&Command::Transfer(recording.id.clone())).await;
        let mark = match started {
            Ok(mark) => mark,
            Err(error) => {
                self.stop_audio().await;
                return Err(error);
            }
        };

        let mut announced = None;
        let mut ended_at: Option<Instant> = None;
        let mut reported = None;
        let mut last_audio = (0, Instant::now());
        loop {
            if announced.is_none() {
                announced = core
                    .wait_for(mark, std::time::Duration::ZERO, |m| match m {
                        Message::TransferSize(size) => Some(*size),
                        _ => None,
                    })
                    .await;
            }
            if ended_at.is_none()
                && let Some(at) = core
                    .wait_for(mark, std::time::Duration::ZERO, |m| {
                        matches!(m, Message::TransferEnd).then(Instant::now)
                    })
                    .await
            {
                ended_at = Some(at);
            }

            let received = core.mailbox.audio().received();
            let now = Instant::now();
            if received != last_audio.0 {
                last_audio = (received, now);
            }
            let current = TransferProgress {
                received,
                total: announced,
            };
            if reported != Some(current) {
                progress(current);
                reported = Some(current);
            }

            if core.mailbox.is_disconnected() {
                break;
            }
            if announced.is_some_and(|size| size > 0 && received >= size) {
                break;
            }
            let end_by = ended_at.map(|at| at + timing.transfer_end_grace);
            let stall_by = last_audio.1 + timing.transfer_stall;
            if end_by.is_some_and(|by| now >= by) || now >= stall_by {
                tracing::debug!(received, ?announced, "transfer ended or stalled");
                break;
            }
            let wake = end_by.map_or(stall_by, |by| by.min(stall_by));
            if let Ok(Err(_)) = tokio::time::timeout_at(wake, changed.changed()).await {
                break;
            }
        }

        let link_lost = core.mailbox.is_disconnected();
        if !link_lost {
            self.stop_audio().await;
        }
        let collector = match std::mem::take(&mut *core.mailbox.audio()) {
            AudioSink::Collect(collector) => collector,
            _ => Collector::default(),
        };
        if collector.duplicate_bytes > 0 {
            tracing::debug!(
                bytes = collector.duplicate_bytes,
                "dropped duplicated notifications"
            );
        }
        Ok(BleTransfer {
            data: collector.data,
            announced,
            received: collector.received,
            duplicate_bytes: collector.duplicate_bytes,
            link_lost,
        })
    }

    /// Subscribes to the audio characteristic and throws the data away.
    ///
    /// A transfer runs only while something is subscribed (without a subscriber the
    /// device ends it at once with `MCU&OFF`), and switching a transfer to WiFi needs a
    /// running one, so the WiFi path subscribes and discards.
    pub(crate) async fn start_audio_sink(&self) -> Result<()> {
        *self.core.mailbox.audio() = AudioSink::Discard { bytes: 0 };
        self.core
            .link()
            .set_audio_subscription(true)
            .await
            .map_err(Error::from)
    }

    pub(crate) async fn stop_audio(&self) {
        if self.core.is_connected()
            && !self.core.mailbox.keeps_audio()
            && let Err(error) = self.core.link().set_audio_subscription(false).await
        {
            tracing::debug!(%error, "unsubscribing from audio failed");
        }
        if !matches!(*self.core.mailbox.audio(), AudioSink::Collect(_)) {
            *self.core.mailbox.audio() = AudioSink::Off;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MP3_SYNC_WORD;

    /// Splits audio as the device does: 4096-byte blocks of 244-byte notifications closed
    /// by a short one, which 1.8.9 sends twice.
    pub(crate) fn blocks(audio: &[u8], duplicate: bool) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        for block in audio.chunks(BLE_BLOCK_SIZE) {
            let parts: Vec<Vec<u8>> = block.chunks(244).map(<[u8]>::to_vec).collect();
            let last = parts.last().cloned();
            packets.extend(parts);
            if duplicate
                && block.len() == BLE_BLOCK_SIZE
                && let Some(last) = last
            {
                packets.push(last);
            }
        }
        packets
    }

    /// Distinct content per byte, so a wrongly dropped packet shows.
    fn audio() -> Vec<u8> {
        let mut audio = MP3_SYNC_WORD.to_vec();
        audio.extend((0..3 * 4096 + 1000 - 2).map(|i| (i * 7 % 251) as u8));
        audio
    }

    fn collect(packets: &[Vec<u8>]) -> Collector {
        let mut collector = Collector::default();
        for packet in packets {
            collector.feed(packet);
        }
        collector
    }

    #[test]
    fn duplicated_block_tail_is_dropped() {
        let audio = audio();
        let packets = blocks(&audio, true);
        let raw: usize = packets.iter().map(Vec::len).sum();
        assert_eq!(raw, audio.len() + 3 * 192);
        let collector = collect(&packets);
        assert_eq!(collector.data, audio);
        assert_eq!(collector.received, raw as u64);
        assert_eq!(collector.duplicate_bytes, 3 * 192);
    }

    #[test]
    fn nothing_dropped_without_duplicates() {
        let mut silence = MP3_SYNC_WORD.to_vec();
        silence.extend(std::iter::repeat_n(0, 5 * 4096));
        for audio in [audio(), silence] {
            let collector = collect(&blocks(&audio, false));
            assert_eq!(collector.data, audio);
            assert_eq!(collector.duplicate_bytes, 0);
        }
    }

    #[test]
    fn silent_duplicates_are_dropped() {
        let mut audio = MP3_SYNC_WORD.to_vec();
        audio.extend(std::iter::repeat_n(0, 2 * 4096));
        assert_eq!(collect(&blocks(&audio, true)).data, audio);
    }

    #[test]
    fn verification_needs_the_exact_announced_size() {
        let transfer = |announced, received, link_lost| BleTransfer {
            data: Vec::new(),
            announced,
            received,
            duplicate_bytes: 0,
            link_lost,
        };
        assert!(transfer(Some(100), 100, false).is_verified());
        assert!(!transfer(Some(90), 100, false).is_verified());
        assert!(transfer(Some(90), 100, false).is_complete());
        assert!(!transfer(Some(100), 99, false).is_complete());
        assert!(!transfer(None, 100, false).is_verified());
        assert!(transfer(None, 100, false).is_complete());
        assert!(!transfer(Some(100), 100, true).is_complete());
        assert!(!transfer(Some(0), 0, false).is_verified());
    }
}
