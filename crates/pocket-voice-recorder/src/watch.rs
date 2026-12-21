//! Waiting for the device to show up, then downloading what is new.
//!
//! [`watch`] looks for the device every [`WatchOptions::interval`]; when it advertises,
//! everything the [`Store`] still needs is downloaded. While the device is away the
//! wait doubles, up to [`WatchOptions::max_backoff`], so an absent device does not
//! mean a scan every minute all day.

use std::path::PathBuf;
use std::time::Duration;

use crate::download::FetchOptions;
use crate::error::{Error, Result};
use crate::link::Transport;
use crate::lock::DeviceLock;
use crate::store::Store;
use crate::sync::{Plan, Selection, SyncEvent, SyncReport, download_each, list_recordings};
use crate::types::SessionKey;

/// How [`watch`] paces itself.
#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// The wait between checks while the device is around.
    pub interval: Duration,
    /// The longest wait while it is away.
    pub max_backoff: Duration,
    /// How long one check listens for the device.
    pub find_timeout: Duration,
    /// Which recordings to download.
    pub selection: Selection,
    /// How each download retries.
    pub fetch: FetchOptions,
    /// Hold this lock during each sync, so another process talking to the device is not
    /// interrupted; a sync that finds it taken waits for the next round.
    pub lock: Option<PathBuf>,
    /// Stop after this many checks; `None` runs until the future is dropped.
    pub max_checks: Option<u64>,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(60),
            max_backoff: Duration::from_secs(300),
            find_timeout: Duration::from_secs(5),
            selection: Selection::default(),
            fetch: FetchOptions::default(),
            lock: None,
            max_checks: None,
        }
    }
}

/// What [`watch`] reports while it works.
#[derive(Debug)]
#[non_exhaustive]
pub enum WatchEvent<'a> {
    /// The device was not found; the next check is in `next_check`.
    Absent {
        /// The wait until the next check.
        next_check: Duration,
    },
    /// The device could not be looked for, e.g. because Bluetooth is off.
    Unavailable {
        /// Why.
        error: &'a Error,
        /// The wait until the next check.
        next_check: Duration,
    },
    /// The device was found; a sync starts.
    Found,
    /// Another process holds the device lock; this round is skipped.
    Busy {
        /// What the lock says about its holder.
        holder: &'a str,
    },
    /// Progress of the sync.
    Sync(SyncEvent<'a>),
    /// A sync finished.
    Synced(&'a SyncReport),
    /// A sync failed.
    Failed(&'a Error),
}

/// Running totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchStats {
    /// Checks made.
    pub checks: u64,
    /// Syncs started.
    pub syncs: u64,
    /// Recordings saved.
    pub saved: u64,
    /// Syncs that failed, and recordings that did.
    pub failures: u64,
}

/// The wait after a miss: the base interval first, then double the last, up to `ceiling`.
pub fn next_backoff(current: Duration, base: Duration, ceiling: Duration) -> Duration {
    if current < base {
        base
    } else {
        (current * 2).min(ceiling)
    }
}

/// Watches for the device at `address` and downloads into `store` whatever is new.
///
/// Runs until [`WatchOptions::max_checks`] or until the future is dropped (it is safe to
/// drop: nothing partial is ever saved). Fails only if the device refuses the session
/// key, which no amount of waiting fixes.
pub async fn watch<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    store: &Store,
    options: &WatchOptions,
    mut on_event: impl FnMut(WatchEvent<'_>) + Send,
) -> Result<WatchStats> {
    let mut stats = WatchStats::default();
    let mut backoff = Duration::ZERO;
    while options.max_checks.is_none_or(|max| stats.checks < max) {
        stats.checks += 1;
        let found = transport.find(address, options.find_timeout).await;
        if !matches!(found, Ok(Some(_))) {
            backoff = next_backoff(backoff, options.interval, options.max_backoff);
            on_event(match &found {
                Err(error) => WatchEvent::Unavailable {
                    error,
                    next_check: backoff,
                },
                Ok(_) => WatchEvent::Absent {
                    next_check: backoff,
                },
            });
            tokio::time::sleep(backoff).await;
            continue;
        }
        backoff = Duration::ZERO;
        on_event(WatchEvent::Found);
        let lock = match options
            .lock
            .as_deref()
            .map(|path| DeviceLock::acquire(path, "pocket watch"))
        {
            Some(Err(Error::Locked { holder })) => {
                on_event(WatchEvent::Busy { holder: &holder });
                tokio::time::sleep(options.interval).await;
                continue;
            }
            Some(Err(error)) => return Err(error),
            Some(Ok(lock)) => Some(lock),
            None => None,
        };
        stats.syncs += 1;
        let result = sync_once(transport, address, key, store, options, &mut on_event).await;
        drop(lock);
        match result {
            Ok(report) => {
                stats.saved += report.saved.len() as u64;
                stats.failures += report.failed.len() as u64;
                on_event(WatchEvent::Synced(&report));
            }
            Err(Error::KeyRejected) => return Err(Error::KeyRejected),
            Err(error) => {
                stats.failures += 1;
                on_event(WatchEvent::Failed(&error));
            }
        }
        tokio::time::sleep(options.interval).await;
    }
    Ok(stats)
}

async fn sync_once<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    store: &Store,
    options: &WatchOptions,
    on_event: &mut (impl FnMut(WatchEvent<'_>) + Send),
) -> Result<SyncReport> {
    let recordings = list_recordings(transport, address, key, &options.fetch.timing).await?;
    let plan = Plan::new(store, recordings, &options.selection);
    download_each(
        transport,
        address,
        key,
        store,
        &plan.todo,
        &options.fetch,
        |event| {
            on_event(WatchEvent::Sync(event));
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimulatedPocket;

    #[test]
    fn backoff_doubles_up_to_the_ceiling() {
        let base = Duration::from_secs(60);
        let ceiling = Duration::from_secs(300);
        let mut wait = Duration::ZERO;
        let mut waits = Vec::new();
        for _ in 0..5 {
            wait = next_backoff(wait, base, ceiling);
            waits.push(wait.as_secs());
        }
        assert_eq!(waits, [60, 120, 240, 300, 300]);
    }

    fn key() -> SessionKey {
        SimulatedPocket::KEY.parse().unwrap()
    }

    fn options(checks: u64) -> WatchOptions {
        WatchOptions {
            max_checks: Some(checks),
            fetch: FetchOptions {
                retry_delay: Duration::ZERO,
                ..FetchOptions::default()
            },
            ..WatchOptions::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn backs_off_while_away_and_syncs_once_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let sim = SimulatedPocket::new().with_recording("2026-12-01", "PH261201090000", 3);
        sim.set_advertising(false);
        let mut log = Vec::new();
        let appear = sim.clone();
        let stats = watch(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &store,
            &options(4),
            |e| match e {
                WatchEvent::Absent { next_check } => {
                    log.push(format!("absent {}", next_check.as_secs()));
                    if next_check.as_secs() == 120 {
                        appear.set_advertising(true);
                    }
                }
                WatchEvent::Found => log.push("found".into()),
                WatchEvent::Synced(report) => log.push(format!("synced {}", report.saved.len())),
                _ => {}
            },
        )
        .await
        .unwrap();
        assert_eq!(
            log,
            [
                "absent 60",
                "absent 120",
                "found",
                "synced 1",
                "found",
                "synced 0"
            ]
        );
        assert_eq!(stats.saved, 1);
        assert_eq!(stats.syncs, 2);
        assert_eq!(stats.checks, 4);
    }

    #[tokio::test(start_paused = true)]
    async fn the_backoff_starts_over_after_the_device_was_found() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        sim.set_advertising(false);
        let mut log = Vec::new();
        let device = sim.clone();
        watch(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &Store::new(dir.path()),
            &options(4),
            |e| match e {
                WatchEvent::Absent { next_check } => {
                    log.push(format!("absent {}", next_check.as_secs()));
                    if next_check.as_secs() == 120 {
                        device.set_advertising(true);
                    }
                }
                WatchEvent::Synced(_) => {
                    log.push("synced".into());
                    device.set_advertising(false);
                }
                _ => {}
            },
        )
        .await
        .unwrap();
        assert_eq!(log, ["absent 60", "absent 120", "synced", "absent 60"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_stops_the_watch() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        let wrong: SessionKey = "WRONGKEY00000000".parse().unwrap();
        let error = watch(
            &sim,
            SimulatedPocket::ADDRESS,
            &wrong,
            &Store::new(dir.path()),
            &options(3),
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(error, Error::KeyRejected));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_sync_is_counted_and_the_watch_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        sim.faults(|f| f.failed_connects = 1);
        let stats = watch(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &Store::new(dir.path()),
            &options(2),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(stats.failures, 1);
        assert_eq!(stats.syncs, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_lock_skips_the_round() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("device.lock");
        let _held = DeviceLock::acquire(&lock_path, "pid 7 (download-all)").unwrap();
        let sim = SimulatedPocket::new();
        let mut busy = Vec::new();
        let stats = watch(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &Store::new(dir.path()),
            &WatchOptions {
                lock: Some(lock_path),
                ..options(1)
            },
            |e| {
                if let WatchEvent::Busy { holder } = e {
                    busy.push(holder.to_owned());
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(busy, ["pid 7 (download-all)"]);
        assert_eq!(stats.syncs, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn bluetooth_being_off_is_told_apart_from_the_device_being_away() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new();
        sim.faults(|f| f.adapter_off = true);
        let mut told = Vec::new();
        watch(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &Store::new(dir.path()),
            &options(1),
            |e| {
                if let WatchEvent::Unavailable { error, .. } = e {
                    told.push(error.to_string());
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(told, ["no usable Bluetooth adapter: Bluetooth is off"]);
    }
}
