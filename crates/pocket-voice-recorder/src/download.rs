//! Downloading one recording over Bluetooth, retried and checked.
//!
//! [`fetch`] is the port of upstream's `download_checked`: every attempt gets a connection
//! of its own, so a dropped link costs one attempt instead of the whole run, and a partial
//! transfer is never returned.

use std::time::Duration;

use crate::ble_download::{BleTransfer, TransferProgress};
use crate::error::{Error, Result};
use crate::link::Transport;
use crate::protocol::MP3_SYNC_WORD;
use crate::session::{Connection, LoginOutcome, Timing};
use crate::types::{Recording, SessionKey};

/// How [`fetch`] retries.
#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// Attempts in all, each over a new connection.
    pub attempts: u32,
    /// The pause before each attempt after the first.
    pub retry_delay: Duration,
    /// Timings for each connection.
    pub timing: Timing,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            attempts: 3,
            retry_delay: Duration::from_secs(3),
            timing: Timing::default(),
        }
    }
}

/// A downloaded recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The MP3 data, starting at the first frame.
    pub data: Vec<u8>,
    /// The device announced a size and exactly that many bytes arrived. Only a verified
    /// download may later justify deleting the recording from the device.
    pub verified: bool,
    /// Attempts it took.
    pub attempts: u32,
}

/// Why an attempt's data was not kept.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Rejection {
    /// The device did not answer the session key.
    #[error("the device did not answer the session key")]
    NoAnswer,
    /// Nothing arrived.
    #[error("no data received")]
    NoData,
    /// The link dropped mid-transfer.
    #[error("the connection dropped after {received} bytes")]
    LinkLost {
        /// Bytes that arrived.
        received: u64,
    },
    /// Fewer bytes arrived than the device announced: the transfer stalled.
    #[error("incomplete transfer: {received} of {announced} bytes")]
    Incomplete {
        /// Bytes that arrived.
        received: u64,
        /// The size the device announced.
        announced: u64,
    },
    /// Much less audio arrived than the listed duration implies.
    #[error("short transfer: {bytes} bytes (expected about {expected})")]
    Short {
        /// Bytes of audio kept.
        bytes: u64,
        /// The estimate from the listed duration.
        expected: u64,
    },
    /// The device did not announce a size, so nothing could be checked. The data is kept
    /// in case no later attempt does better.
    #[error("the device did not announce the size; nothing to check the transfer against")]
    Unannounced,
    /// The attempt failed outright.
    #[error(transparent)]
    Failed(Error),
}

/// What [`fetch`] reports while it works.
#[derive(Debug)]
#[non_exhaustive]
pub enum FetchEvent<'a> {
    /// An attempt is starting.
    Attempt {
        /// Its number, from 1.
        attempt: u32,
        /// Attempts in all.
        of: u32,
    },
    /// Data arrived.
    Progress(TransferProgress),
    /// An attempt's data was not kept.
    Rejected {
        /// Which attempt.
        attempt: u32,
        /// Why.
        reason: &'a Rejection,
    },
}

/// The verdict on one transfer.
#[derive(Debug)]
enum Verdict {
    Keep { data: Vec<u8>, verified: bool },
    Unannounced(Vec<u8>),
    Reject(Rejection),
}

/// Downloads `recording`, retrying as upstream does.
///
/// An attempt is retried when the link drops, the transfer stalls short of the announced
/// size, much less audio arrives than the listing implies, or the device announces no
/// size. If every attempt lacks an announced size, the last data comes back unverified.
/// A refused session key ends it at once: the device will not change its mind.
pub async fn fetch<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    recording: &Recording,
    options: &FetchOptions,
    mut on_event: impl FnMut(FetchEvent<'_>) + Send,
) -> Result<Fetched> {
    let attempts = options.attempts.max(1);
    let mut unverified = None;
    let mut last = None;
    for attempt in 1..=attempts {
        if attempt > 1 {
            tokio::time::sleep(options.retry_delay).await;
        }
        on_event(FetchEvent::Attempt {
            attempt,
            of: attempts,
        });
        let verdict =
            match attempt_once(transport, address, key, recording, options, &mut on_event).await {
                Ok(verdict) => verdict,
                Err(Error::KeyRejected) => return Err(Error::KeyRejected),
                Err(error) => Verdict::Reject(Rejection::Failed(error)),
            };
        let rejection = match verdict {
            Verdict::Keep { data, verified } => {
                return Ok(Fetched {
                    data,
                    verified,
                    attempts: attempt,
                });
            }
            Verdict::Unannounced(data) => {
                unverified = Some(data);
                Rejection::Unannounced
            }
            Verdict::Reject(rejection) => rejection,
        };
        tracing::info!(recording = %recording.id, attempt, of = attempts, reason = %rejection, "download attempt not kept");
        on_event(FetchEvent::Rejected {
            attempt,
            reason: &rejection,
        });
        last = Some(rejection);
    }
    if let Some(data) = unverified {
        return Ok(Fetched {
            data,
            verified: false,
            attempts,
        });
    }
    Err(Error::DownloadFailed {
        recording: recording.id.to_string(),
        attempts,
        reason: last.map_or_else(|| "no attempt made".into(), |r| r.to_string()),
    })
}

async fn attempt_once<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    recording: &Recording,
    options: &FetchOptions,
    on_event: &mut (impl FnMut(FetchEvent<'_>) + Send),
) -> Result<Verdict> {
    let connection = Connection::open_with(transport, address, options.timing.clone()).await?;
    let pocket = match connection.login(key).await? {
        LoginOutcome::Accepted(pocket) => pocket,
        LoginOutcome::Rejected => return Err(Error::KeyRejected),
        LoginOutcome::NoAnswer(connection) => {
            connection.close().await;
            return Ok(Verdict::Reject(Rejection::NoAnswer));
        }
    };
    let transfer = pocket
        .download_ble(recording, |progress| {
            on_event(FetchEvent::Progress(progress));
        })
        .await;
    pocket.close().await;
    Ok(judge(transfer?, recording))
}

/// Decides what to make of a transfer, in upstream's order.
fn judge(transfer: BleTransfer, recording: &Recording) -> Verdict {
    if transfer.data.is_empty() {
        return Verdict::Reject(Rejection::NoData);
    }
    if transfer.link_lost {
        return Verdict::Reject(Rejection::LinkLost {
            received: transfer.received,
        });
    }
    if let Some(announced) = transfer.announced
        && transfer.received < announced
    {
        return Verdict::Reject(Rejection::Incomplete {
            received: transfer.received,
            announced,
        });
    }
    // Checked against the raw transfer, before the trim.
    let verified = transfer.is_verified();
    let data = trim_to_sync_word(transfer.data);
    if is_short(data.len() as u64, recording) {
        return Verdict::Reject(Rejection::Short {
            bytes: data.len() as u64,
            expected: recording.estimated_bytes(),
        });
    }
    if transfer.announced.unwrap_or(0) == 0 {
        return Verdict::Unannounced(data);
    }
    Verdict::Keep { data, verified }
}

/// True if `bytes` are less than half of what the listed duration implies.
pub(crate) fn is_short(bytes: u64, recording: &Recording) -> bool {
    recording.duration_s > 0 && bytes * 2 < recording.estimated_bytes()
}

/// Drops anything before the first MP3 sync word.
pub(crate) fn trim_to_sync_word(mut data: Vec<u8>) -> Vec<u8> {
    if let Some(start) = data.windows(2).position(|w| w == MP3_SYNC_WORD)
        && start > 0
    {
        data.drain(..start);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{Faults, SimulatedPocket, mp3_audio};
    use crate::types::RecordingId;

    fn rec(duration_s: u32) -> Recording {
        Recording::new(
            RecordingId::parse("2026-12-01", "PH261201090000").unwrap(),
            duration_s,
        )
    }

    fn transfer(data: &[u8], announced: Option<u64>, link_lost: bool) -> BleTransfer {
        BleTransfer {
            data: data.to_vec(),
            announced,
            received: data.len() as u64,
            duplicate_bytes: 0,
            link_lost,
        }
    }

    fn full() -> Vec<u8> {
        let mut data = MP3_SYNC_WORD.to_vec();
        data.resize(1000, 0);
        data
    }

    #[test]
    fn a_complete_announced_transfer_is_verified() {
        let verdict = judge(transfer(&full(), Some(1000), false), &rec(0));
        assert!(matches!(verdict, Verdict::Keep { verified: true, .. }));
    }

    #[test]
    fn a_dropped_link_is_rejected() {
        let verdict = judge(transfer(&full()[..400], Some(1000), true), &rec(0));
        assert!(matches!(
            verdict,
            Verdict::Reject(Rejection::LinkLost { received: 400 })
        ));
    }

    #[test]
    fn a_stall_short_of_the_announced_size_is_rejected() {
        // The duration estimate is 0 for a single download; the size is what reveals it.
        let verdict = judge(transfer(&full()[..900], Some(1000), false), &rec(0));
        assert!(matches!(
            verdict,
            Verdict::Reject(Rejection::Incomplete {
                received: 900,
                announced: 1000
            })
        ));
    }

    #[test]
    fn less_than_half_the_estimate_is_rejected() {
        let mut half = full();
        half.resize(2000, 0);
        let verdict = judge(transfer(&half, Some(2000), false), &rec(1));
        assert!(
            matches!(verdict, Verdict::Keep { .. }),
            "exactly half of 4000 is kept"
        );
        let verdict = judge(transfer(&half[..1999], Some(1999), false), &rec(1));
        assert!(matches!(
            verdict,
            Verdict::Reject(Rejection::Short {
                bytes: 1999,
                expected: 4000
            })
        ));
    }

    #[test]
    fn an_unannounced_transfer_is_kept_aside() {
        assert!(matches!(
            judge(transfer(&full(), None, false), &rec(0)),
            Verdict::Unannounced(_)
        ));
        assert!(matches!(
            judge(transfer(&full(), Some(0), false), &rec(0)),
            Verdict::Unannounced(_)
        ));
    }

    #[test]
    fn more_than_announced_is_kept_but_not_verified() {
        let verdict = judge(transfer(&full(), Some(900), false), &rec(0));
        assert!(matches!(
            verdict,
            Verdict::Keep {
                verified: false,
                ..
            }
        ));
    }

    #[test]
    fn leading_bytes_count_towards_the_announced_size_and_are_trimmed() {
        let mut data = vec![0; 4];
        data.extend(full());
        let Verdict::Keep { data, verified } = judge(transfer(&data, Some(1004), false), &rec(0))
        else {
            panic!("kept");
        };
        assert!(verified, "the device's size includes the leading bytes");
        assert_eq!(data, full());
    }

    #[test]
    fn nothing_received_is_rejected() {
        assert!(matches!(
            judge(transfer(&[], Some(1000), false), &rec(0)),
            Verdict::Reject(Rejection::NoData)
        ));
    }

    #[test]
    fn trims_to_the_first_sync_word() {
        assert_eq!(
            trim_to_sync_word(vec![1, 2, 0xff, 0xf3, 9]),
            [0xff, 0xf3, 9]
        );
        assert_eq!(trim_to_sync_word(vec![0xff, 0xf3, 9]), [0xff, 0xf3, 9]);
        assert_eq!(trim_to_sync_word(vec![1, 2, 3]), [1, 2, 3]);
    }

    fn options() -> FetchOptions {
        FetchOptions {
            retry_delay: Duration::ZERO,
            ..FetchOptions::default()
        }
    }

    fn key() -> SessionKey {
        SimulatedPocket::KEY.parse().unwrap()
    }

    async fn fetch_from(sim: &SimulatedPocket, events: &mut Vec<String>) -> Result<Fetched> {
        let recording = rec(30);
        fetch(
            sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &recording,
            &options(),
            |event| match event {
                FetchEvent::Attempt { attempt, .. } => events.push(format!("attempt {attempt}")),
                FetchEvent::Rejected { reason, .. } => events.push(format!("rejected: {reason}")),
                FetchEvent::Progress(_) => {}
            },
        )
        .await
    }

    fn sim_with_recording() -> (SimulatedPocket, Vec<u8>) {
        let sim = SimulatedPocket::new();
        let audio = mp3_audio(30);
        sim.add_recording("2026-12-01", "PH261201090000", audio.clone());
        (sim, audio)
    }

    #[tokio::test(start_paused = true)]
    async fn retries_after_a_disconnect() {
        let (sim, audio) = sim_with_recording();
        sim.faults(|f: &mut Faults| f.drop_link_after.push_back(40_000));
        let mut events = Vec::new();
        let fetched = fetch_from(&sim, &mut events).await.unwrap();
        assert_eq!(fetched.data, audio);
        assert!(fetched.verified);
        assert_eq!(fetched.attempts, 2);
        assert_eq!(events[0], "attempt 1");
        assert!(
            events[1].starts_with("rejected: the connection dropped"),
            "{events:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retries_a_stalled_transfer() {
        let (sim, audio) = sim_with_recording();
        sim.faults(|f| f.stall_after.push_back(50_000));
        let fetched = fetch_from(&sim, &mut Vec::new()).await.unwrap();
        assert_eq!(fetched.data, audio);
        assert_eq!(fetched.attempts, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_with_nothing_rather_than_partial() {
        let (sim, _) = sim_with_recording();
        sim.faults(|f| f.drop_link_after.extend([10_000, 10_000, 10_000]));
        let error = fetch_from(&sim, &mut Vec::new()).await.unwrap_err();
        assert!(
            matches!(error, Error::DownloadFailed { attempts: 3, .. }),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unannounced_transfer_comes_back_unverified_after_every_attempt() {
        let (sim, audio) = sim_with_recording();
        sim.faults(|f| f.unannounced_transfers = 3);
        let fetched = fetch_from(&sim, &mut Vec::new()).await.unwrap();
        assert_eq!(fetched.data, audio);
        assert!(!fetched.verified);
        assert_eq!(fetched.attempts, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn an_announced_retry_beats_an_unannounced_attempt() {
        let (sim, _) = sim_with_recording();
        sim.faults(|f| f.unannounced_transfers = 1);
        let fetched = fetch_from(&sim, &mut Vec::new()).await.unwrap();
        assert!(fetched.verified);
        assert_eq!(fetched.attempts, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn the_size_check_counts_the_dropped_duplicates() {
        let (sim, audio) = sim_with_recording();
        sim.faults(|f| f.duplicate_block_tails = true);
        let fetched = fetch_from(&sim, &mut Vec::new()).await.unwrap();
        assert_eq!(fetched.data, audio);
        assert!(fetched.verified);
        assert_eq!(fetched.attempts, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_is_not_retried() {
        let (sim, _) = sim_with_recording();
        let wrong: SessionKey = "WRONGKEY00000000".parse().unwrap();
        let mut attempts = 0;
        let error = fetch(
            &sim,
            SimulatedPocket::ADDRESS,
            &wrong,
            &rec(30),
            &options(),
            |e| {
                if matches!(e, FetchEvent::Attempt { .. }) {
                    attempts += 1;
                }
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, Error::KeyRejected));
        assert_eq!(attempts, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_connection_is_retried() {
        let (sim, audio) = sim_with_recording();
        sim.faults(|f| f.failed_connects = 1);
        let fetched = fetch_from(&sim, &mut Vec::new()).await.unwrap();
        assert_eq!(fetched.data, audio);
        assert_eq!(fetched.attempts, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_login_is_retried() {
        let (sim, _) = sim_with_recording();
        sim.faults(|f| f.silent_logins = 1);
        let mut events = Vec::new();
        let fetched = fetch_from(&sim, &mut events).await.unwrap();
        assert_eq!(fetched.attempts, 2);
        assert!(events.contains(&"rejected: the device did not answer the session key".into()));
    }
}
