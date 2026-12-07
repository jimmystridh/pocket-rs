//! Downloading everything not yet in a [`Store`].

use crate::download::{FetchEvent, FetchOptions, fetch};
use crate::error::{Error, Result};
use crate::link::Transport;
use crate::session::{Pocket, Timing};
use crate::store::{Saved, Store, Via};
use crate::types::{Recording, RecordingDate, SessionKey};

/// Which listed recordings to consider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// Only recordings from this date folder on (the device's dates are UTC).
    pub since: Option<RecordingDate>,
    /// Download again even if a copy is there.
    pub overwrite: bool,
}

/// What to download, out of what the device listed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// How many recordings the device listed.
    pub listed: usize,
    /// Those to download, oldest first.
    pub todo: Vec<Recording>,
    /// Those selected that already have a copy.
    pub existing: Vec<Recording>,
}

impl Plan {
    /// Splits `recordings` into what `store` still needs and what it has.
    ///
    /// A copy marked unverified is downloaded again.
    pub fn new(store: &Store, recordings: Vec<Recording>, selection: &Selection) -> Self {
        let listed = recordings.len();
        let (todo, existing) = recordings
            .into_iter()
            .filter(|r| {
                selection
                    .since
                    .as_ref()
                    .is_none_or(|since| r.date() >= since)
            })
            .partition(|r| selection.overwrite || store.needs_download(&r.id));
        Self {
            listed,
            todo,
            existing,
        }
    }

    /// How many recordings the selection kept.
    pub fn selected(&self) -> usize {
        self.todo.len() + self.existing.len()
    }
}

/// What [`download_each`] reports while it works.
#[derive(Debug)]
#[non_exhaustive]
pub enum SyncEvent<'a> {
    /// A recording is next.
    Started {
        /// Its position, from 1.
        index: usize,
        /// Recordings in all.
        total: usize,
        /// Which.
        recording: &'a Recording,
    },
    /// Progress of the current download.
    Fetch(FetchEvent<'a>),
    /// A recording was saved.
    Saved(&'a Saved),
    /// A recording failed; nothing of it was saved.
    Failed {
        /// Which.
        recording: &'a Recording,
        /// Why.
        error: &'a Error,
    },
}

/// What [`download_each`] did.
#[derive(Debug, Default)]
pub struct SyncReport {
    /// Recordings saved.
    pub saved: Vec<Saved>,
    /// Recordings that failed, with why.
    pub failed: Vec<(Recording, Error)>,
    /// Recordings left when the run stopped early.
    pub not_attempted: Vec<Recording>,
    /// The run stopped because the Bluetooth link was lost; the device may need a
    /// power-cycle before it connects again.
    pub link_lost: bool,
}

/// Lists every recording on the device over a connection of its own.
pub async fn list_recordings<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    timing: &Timing,
) -> Result<Vec<Recording>> {
    let pocket = Pocket::connect_with(transport, address, key, timing.clone()).await?;
    let recordings = pocket.recordings().await;
    pocket.close().await;
    recordings
}

/// Downloads each of `recordings` over Bluetooth into `store`, each over connections of
/// its own (see [`fetch`]), so a dropped link costs a retry rather than the run.
///
/// A failed download or write is reported and the run goes on; nothing partial is ever
/// saved. A refused session key ends the run.
pub async fn download_each<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    store: &Store,
    recordings: &[Recording],
    options: &FetchOptions,
    mut on_event: impl FnMut(SyncEvent<'_>) + Send,
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    for (i, recording) in recordings.iter().enumerate() {
        on_event(SyncEvent::Started {
            index: i + 1,
            total: recordings.len(),
            recording,
        });
        let fetched = fetch(transport, address, key, recording, options, |event| {
            on_event(SyncEvent::Fetch(event));
        })
        .await;
        let saved = match fetched {
            Ok(fetched) => store.save(recording, &fetched.data, fetched.verified, Via::Ble),
            Err(Error::KeyRejected) => return Err(Error::KeyRejected),
            Err(error) => Err(error),
        };
        match saved {
            Ok(saved) => {
                on_event(SyncEvent::Saved(&saved));
                report.saved.push(saved);
            }
            Err(error) => {
                on_event(SyncEvent::Failed {
                    recording,
                    error: &error,
                });
                report.failed.push((recording.clone(), error));
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::sim::{SimulatedPocket, mp3_audio};
    use crate::store::Sidecar;
    use crate::types::RecordingId;

    fn rec(date: &str, name: &str, duration_s: u32) -> Recording {
        Recording::new(RecordingId::parse(date, name).unwrap(), duration_s)
    }

    fn key() -> SessionKey {
        SimulatedPocket::KEY.parse().unwrap()
    }

    fn options() -> FetchOptions {
        FetchOptions {
            retry_delay: Duration::ZERO,
            ..FetchOptions::default()
        }
    }

    #[test]
    fn plans_what_is_missing_or_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let a = rec("2026-11-30", "PH261130090000", 10);
        let b = rec("2026-12-01", "PH261201090000", 10);
        let c = rec("2026-12-02", "PH261202090000", 10);
        store.save(&a, b"a", true, Via::Ble).unwrap();
        store.save(&b, b"b", false, Via::Ble).unwrap();

        let plan = Plan::new(
            &store,
            vec![a.clone(), b.clone(), c.clone()],
            &Selection::default(),
        );
        assert_eq!(plan.listed, 3);
        assert_eq!(plan.todo, [b.clone(), c.clone()]);
        assert_eq!(plan.existing, std::slice::from_ref(&a));

        let since = Selection {
            since: Some("2026-12-01".parse().unwrap()),
            overwrite: false,
        };
        let plan = Plan::new(&store, vec![a.clone(), b.clone(), c.clone()], &since);
        assert_eq!(plan.selected(), 2);
        assert_eq!(plan.listed, 3);

        let overwrite = Selection {
            since: None,
            overwrite: true,
        };
        let plan = Plan::new(&store, vec![a, b, c], &overwrite);
        assert_eq!(plan.todo.len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_each_and_saves_verified_copies() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let sim = SimulatedPocket::new()
            .with_recording("2026-12-01", "PH261201090000", 5)
            .with_recording("2026-12-01", "PH261201100000", 3);
        let recordings =
            list_recordings(&sim, SimulatedPocket::ADDRESS, &key(), &Timing::default())
                .await
                .unwrap();
        let plan = Plan::new(&store, recordings, &Selection::default());
        let mut started = Vec::new();
        let report = download_each(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &store,
            &plan.todo,
            &options(),
            |e| {
                if let SyncEvent::Started { index, total, .. } = e {
                    started.push((index, total));
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(started, [(1, 2), (2, 2)]);
        assert_eq!(report.saved.len(), 2);
        assert!(report.failed.is_empty());
        for saved in &report.saved {
            assert!(Sidecar::read(&saved.path).unwrap().verified);
        }
        assert_eq!(
            std::fs::read(store.path_for(&plan.todo[0].id)).unwrap(),
            mp3_audio(5)
        );
        assert!(store.has_complete_copy(&plan.todo[0]));
    }

    #[tokio::test(start_paused = true)]
    async fn never_writes_a_failed_download_and_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let sim = SimulatedPocket::new()
            .with_recording("2026-12-01", "PH261201090000", 5)
            .with_recording("2026-12-01", "PH261201100000", 3);
        sim.faults(|f| f.drop_link_after.extend([1000, 1000, 1000]));
        let recordings = vec![
            rec("2026-12-01", "PH261201090000", 5),
            rec("2026-12-01", "PH261201100000", 3),
        ];
        let report = download_each(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &store,
            &recordings,
            &options(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.saved.len(), 1);
        assert!(!store.path_for(&recordings[0].id).exists());
        assert!(store.path_for(&recordings[1].id).exists());
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_write_is_counted_and_the_run_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let sim = SimulatedPocket::new()
            .with_recording("2026-12-01", "PH261201090000", 2)
            .with_recording("2026-12-02", "PH261202090000", 2);
        std::fs::write(dir.path().join("2026-12-01"), b"a file in the way").unwrap();
        let recordings = vec![
            rec("2026-12-01", "PH261201090000", 2),
            rec("2026-12-02", "PH261202090000", 2),
        ];
        let report = download_each(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &store,
            &recordings,
            &options(),
            |_| {},
        )
        .await
        .unwrap();
        assert!(matches!(report.failed[0].1, Error::Io { .. }));
        assert_eq!(report.saved.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_ends_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new().with_recording("2026-12-01", "PH261201090000", 2);
        let wrong: SessionKey = "WRONGKEY00000000".parse().unwrap();
        let error = download_each(
            &sim,
            SimulatedPocket::ADDRESS,
            &wrong,
            &Store::new(dir.path()),
            &[rec("2026-12-01", "PH261201090000", 2)],
            &options(),
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(error, Error::KeyRejected));
    }
}
