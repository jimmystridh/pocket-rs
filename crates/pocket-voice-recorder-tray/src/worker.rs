//! One check: is the Pocket around, and if so read its status, download what is new and,
//! if asked, delete what has a verified copy.

use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use pocket_voice_recorder::cleanup::{CleanupOptions, delete_recordings, find_downloaded};
use pocket_voice_recorder::download::FetchOptions;
use pocket_voice_recorder::lock::DeviceLock;
use pocket_voice_recorder::store::Store;
use pocket_voice_recorder::sync::{Plan, Selection, SyncEvent, download_each};
use pocket_voice_recorder::{Error, Pocket, SessionKey, Transport};
use serde::{Deserialize, Serialize};

use crate::history::{self, Entry};

/// The device to check and where its recordings go.
#[derive(Debug, Clone)]
pub struct Device {
    pub address: String,
    pub key: SessionKey,
    pub store: Store,
    pub lock_path: Option<PathBuf>,
}

/// How a check behaves.
#[derive(Debug, Clone)]
pub struct Options {
    pub delete_after: bool,
    pub find_timeout: Duration,
    pub fetch: FetchOptions,
    pub cleanup: CleanupOptions,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            delete_after: false,
            find_timeout: Duration::from_secs(8),
            fetch: FetchOptions::default(),
            cleanup: CleanupOptions::default(),
        }
    }
}

/// What the device said about itself when it was last seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub seen_at: Timestamp,
    pub battery: Option<u8>,
    pub free_mb: Option<u64>,
    pub total_mb: Option<u64>,
    pub firmware: Option<String>,
    pub recordings: Option<usize>,
}

/// What the app is doing right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    Looking,
    Reading,
    Downloading {
        index: usize,
        total: usize,
    },
    Deleting,
}

/// How the last check ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Absent,
    Busy(String),
    Synced {
        saved: usize,
        failed: usize,
        deleted: usize,
    },
    Failed(String),
}

/// Everything the menu shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub device: Option<DeviceInfo>,
    pub activity: Activity,
    pub checked_at: Option<Timestamp>,
    pub outcome: Option<Outcome>,
    pub history: Vec<Entry>,
}

/// How many recent recordings the menu lists.
pub const HISTORY: usize = 10;

/// Checks once, reporting each change of `snapshot` to `on_change`.
pub async fn check<T: Transport>(
    transport: &T,
    device: &Device,
    options: &Options,
    snapshot: &mut Snapshot,
    on_change: &mut (impl FnMut(&Snapshot) + Send),
) {
    snapshot.activity = Activity::Looking;
    on_change(snapshot);
    let outcome = run(transport, device, options, snapshot, on_change).await;
    snapshot.activity = Activity::Idle;
    snapshot.checked_at = Some(Timestamp::now());
    snapshot.outcome = Some(outcome);
    snapshot.history = history::recent(device.store.root(), HISTORY);
    on_change(snapshot);
}

async fn run<T: Transport>(
    transport: &T,
    device: &Device,
    options: &Options,
    snapshot: &mut Snapshot,
    on_change: &mut (impl FnMut(&Snapshot) + Send),
) -> Outcome {
    match transport.find(&device.address, options.find_timeout).await {
        Ok(Some(_)) => {}
        Ok(None) => return Outcome::Absent,
        Err(error) => return Outcome::Failed(error.to_string()),
    }
    let holder = format!("pid {} (pocket-tray)", std::process::id());
    let _lock = match device
        .lock_path
        .as_deref()
        .map(|path| DeviceLock::acquire(path, &holder))
        .transpose()
    {
        Ok(lock) => lock,
        Err(Error::Locked { holder }) => return Outcome::Busy(holder),
        Err(error) => return Outcome::Failed(error.to_string()),
    };

    snapshot.activity = Activity::Reading;
    on_change(snapshot);
    let recordings = match read_device(transport, device, options).await {
        Ok((info, recordings)) => {
            snapshot.device = Some(info);
            recordings
        }
        Err(error) => return Outcome::Failed(describe(&error)),
    };

    let plan = Plan::new(&device.store, recordings, &Selection::default());
    let total = plan.todo.len();
    let report = download_each(
        transport,
        &device.address,
        &device.key,
        &device.store,
        &plan.todo,
        &options.fetch,
        |event| {
            if let SyncEvent::Started { index, total, .. } = event {
                snapshot.activity = Activity::Downloading { index, total };
                on_change(snapshot);
            }
        },
    )
    .await;
    let report = match report {
        Ok(report) => report,
        Err(error) => return Outcome::Failed(describe(&error)),
    };
    let saved = report.saved.len();
    let failed = total - saved;
    if !options.delete_after || failed > 0 || report.link_lost {
        return Outcome::Synced {
            saved,
            failed,
            deleted: 0,
        };
    }

    snapshot.activity = Activity::Deleting;
    on_change(snapshot);
    match delete_downloaded(transport, device, options).await {
        Ok(deleted) => {
            if let Some(info) = snapshot.device.as_mut() {
                info.recordings = info.recordings.map(|n| n.saturating_sub(deleted));
            }
            Outcome::Synced {
                saved,
                failed,
                deleted,
            }
        }
        Err(error) => Outcome::Failed(format!(
            "downloaded {saved}, then deleting failed: {}",
            describe(&error)
        )),
    }
}

async fn read_device<T: Transport>(
    transport: &T,
    device: &Device,
    options: &Options,
) -> pocket_voice_recorder::Result<(DeviceInfo, Vec<pocket_voice_recorder::Recording>)> {
    let pocket = Pocket::connect_with(
        transport,
        &device.address,
        &device.key,
        options.fetch.timing.clone(),
    )
    .await?;
    let read: pocket_voice_recorder::Result<_> = async {
        let status = pocket.status().await?;
        let recordings = pocket.recordings().await?;
        Ok((status, recordings))
    }
    .await;
    pocket.close().await;
    let (status, recordings) = read?;
    let info = DeviceInfo {
        seen_at: Timestamp::now(),
        battery: status.battery,
        free_mb: status.storage.map(|s| s.free_mb),
        total_mb: status.storage.map(|s| s.total_mb),
        firmware: status.firmware.map(|f| f.to_string()),
        recordings: Some(recordings.len()),
    };
    Ok((info, recordings))
}

async fn delete_downloaded<T: Transport>(
    transport: &T,
    device: &Device,
    options: &Options,
) -> pocket_voice_recorder::Result<usize> {
    let candidates = find_downloaded(
        transport,
        &device.address,
        &device.key,
        &device.store,
        &options.cleanup,
    )
    .await?;
    if candidates.deletable.is_empty() {
        return Ok(0);
    }
    let report = delete_recordings(
        transport,
        &device.address,
        &device.key,
        &candidates.deletable,
        &options.cleanup.timing,
        |_, _| {},
    )
    .await?;
    Ok(report.deleted())
}

fn describe(error: &Error) -> String {
    match error {
        Error::KeyRejected => {
            "the Pocket refused the session key; run `pocket setup` or `pocket pair`".into()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use pocket_voice_recorder::sim::SimulatedPocket;

    use super::*;

    fn device(store: &Store) -> Device {
        Device {
            address: SimulatedPocket::ADDRESS.into(),
            key: SimulatedPocket::KEY.parse().unwrap(),
            store: store.clone(),
            lock_path: None,
        }
    }

    fn options(delete_after: bool) -> Options {
        Options {
            delete_after,
            fetch: FetchOptions {
                retry_delay: Duration::ZERO,
                ..FetchOptions::default()
            },
            cleanup: CleanupOptions {
                list_retry_pause: Duration::ZERO,
                ..CleanupOptions::default()
            },
            ..Options::default()
        }
    }

    async fn check_once(
        pocket: &SimulatedPocket,
        store: &Store,
        options: &Options,
    ) -> (Snapshot, Vec<Activity>) {
        let mut snapshot = Snapshot::default();
        let mut seen = Vec::new();
        check(
            pocket,
            &device(store),
            options,
            &mut snapshot,
            &mut |s: &Snapshot| seen.push(s.activity),
        )
        .await;
        (snapshot, seen)
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_what_is_new_and_reads_the_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let pocket = SimulatedPocket::new()
            .with_battery(64)
            .with_recording("2026-12-01", "20261201090000", 3)
            .with_recording("2026-12-02", "20261202090000", 2);
        let (snapshot, seen) = check_once(&pocket, &store, &options(false)).await;
        assert_eq!(
            snapshot.outcome,
            Some(Outcome::Synced {
                saved: 2,
                failed: 0,
                deleted: 0
            })
        );
        let info = snapshot.device.unwrap();
        assert_eq!(info.battery, Some(64));
        assert_eq!(info.recordings, Some(2));
        assert!(info.total_mb.is_some() && info.firmware.is_some());
        assert_eq!(snapshot.history.len(), 2);
        assert_eq!(
            seen,
            [
                Activity::Looking,
                Activity::Reading,
                Activity::Downloading { index: 1, total: 2 },
                Activity::Downloading { index: 2, total: 2 },
                Activity::Idle,
            ]
        );
        assert_eq!(pocket.recording_ids().len(), 2, "nothing deleted");

        let (again, _) = check_once(&pocket, &store, &options(false)).await;
        assert_eq!(
            again.outcome,
            Some(Outcome::Synced {
                saved: 0,
                failed: 0,
                deleted: 0
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn deletes_what_has_a_verified_copy_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let pocket = SimulatedPocket::new().with_recording("2026-12-01", "20261201090000", 3);
        let (snapshot, seen) = check_once(&pocket, &store, &options(true)).await;
        assert_eq!(
            snapshot.outcome,
            Some(Outcome::Synced {
                saved: 1,
                failed: 0,
                deleted: 1
            })
        );
        assert!(seen.contains(&Activity::Deleting));
        assert_eq!(pocket.recording_ids(), [] as [String; 0]);
        assert_eq!(snapshot.device.unwrap().recordings, Some(0));
        assert!(store.root().join("2026-12-01/20261201090000.mp3").is_file());
    }

    #[tokio::test(start_paused = true)]
    async fn an_absent_device_keeps_what_was_known() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let pocket = SimulatedPocket::new();
        pocket.set_advertising(false);
        let mut snapshot = Snapshot {
            device: Some(DeviceInfo {
                seen_at: Timestamp::UNIX_EPOCH,
                battery: Some(40),
                free_mb: None,
                total_mb: None,
                firmware: None,
                recordings: None,
            }),
            ..Snapshot::default()
        };
        check(
            &pocket,
            &device(&store),
            &options(false),
            &mut snapshot,
            &mut |_: &Snapshot| {},
        )
        .await;
        assert_eq!(snapshot.outcome, Some(Outcome::Absent));
        assert_eq!(snapshot.device.unwrap().battery, Some(40));
        assert!(snapshot.checked_at.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let pocket = SimulatedPocket::new().with_key("OTHERKEY00000000");
        let (snapshot, _) = check_once(&pocket, &store, &options(false)).await;
        let Some(Outcome::Failed(message)) = snapshot.outcome else {
            panic!("{:?}", snapshot.outcome)
        };
        assert!(message.contains("pocket setup"), "{message}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_lock_skips_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("device.lock");
        let _held = DeviceLock::acquire(&lock_path, "pid 9 (download-all)").unwrap();
        let store = Store::new(dir.path().join("rec"));
        let pocket = SimulatedPocket::new().with_recording("2026-12-01", "20261201090000", 3);
        let mut snapshot = Snapshot::default();
        check(
            &pocket,
            &Device {
                lock_path: Some(lock_path),
                ..device(&store)
            },
            &options(true),
            &mut snapshot,
            &mut |_: &Snapshot| {},
        )
        .await;
        assert_eq!(
            snapshot.outcome,
            Some(Outcome::Busy("pid 9 (download-all)".into()))
        );
        assert_eq!(pocket.recording_ids().len(), 1);
    }
}
