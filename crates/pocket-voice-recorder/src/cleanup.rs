//! Deleting recordings from the device, carefully.
//!
//! Deleting cannot be undone, so it happens in two steps with a chance to confirm in
//! between: [`find_downloaded`] lists the device and picks the recordings the [`Store`]
//! holds a complete copy of, and [`delete_recordings`] deletes a given set, checking
//! each against a fresh listing first.

use std::collections::HashMap;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::link::Transport;
use crate::session::{DeleteOutcome, Pocket, Timing};
use crate::store::Store;
use crate::sync::list_recordings;
use crate::types::{Recording, RecordingDate, SessionKey};

/// How [`find_downloaded`] lists the device.
#[derive(Debug, Clone)]
pub struct CleanupOptions {
    /// Only recordings from this date folder on.
    pub since: Option<RecordingDate>,
    /// Times to try listing: right after a transfer the device can take a moment to
    /// answer again.
    pub list_attempts: u32,
    /// The pause between those tries.
    pub list_retry_pause: Duration,
    /// Timings for each connection.
    pub timing: Timing,
}

impl Default for CleanupOptions {
    fn default() -> Self {
        Self {
            since: None,
            list_attempts: 2,
            list_retry_pause: Duration::from_secs(5),
            timing: Timing::default(),
        }
    }
}

/// The device's recordings, split by whether they may be deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    /// Recordings with a complete copy in the store.
    pub deletable: Vec<Recording>,
    /// Recordings without one, which are kept.
    pub kept: Vec<Recording>,
}

/// Lists the device and picks the recordings `store` holds a complete copy of (see
/// [`Store::has_complete_copy`]).
pub async fn find_downloaded<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    store: &Store,
    options: &CleanupOptions,
) -> Result<Candidates> {
    let attempts = options.list_attempts.max(1);
    let mut attempt = 1;
    let recordings = loop {
        match list_recordings(transport, address, key, &options.timing).await {
            Ok(recordings) => break recordings,
            Err(Error::KeyRejected) => return Err(Error::KeyRejected),
            Err(error) if attempt >= attempts => return Err(error),
            Err(error) => {
                tracing::debug!(%error, attempt, "listing failed; trying again");
                tokio::time::sleep(options.list_retry_pause).await;
                attempt += 1;
            }
        }
    };
    let (deletable, kept) = recordings
        .into_iter()
        .filter(|r| options.since.as_ref().is_none_or(|since| r.date() >= since))
        .partition(|r| store.has_complete_copy(r));
    Ok(Candidates { deletable, kept })
}

/// What became of one recording [`delete_recordings`] was asked to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Deletion {
    /// Deleted, confirmed by a complete listing of its date.
    Deleted,
    /// A complete listing of its date still has it.
    StillListed,
    /// It was deleted, but no complete listing came back to confirm it.
    Unconfirmed,
    /// Its date could not be listed completely, so it was kept.
    NotListed,
    /// The device does not list it.
    NotOnDevice,
    /// The device now lists another duration than the copy was checked against: the
    /// recording grew or its name was reused, so it was kept.
    Changed {
        /// The duration the device lists now.
        listed_s: u32,
    },
}

/// What [`delete_recordings`] did, recording by recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteReport {
    /// Each recording asked for, with what became of it.
    pub outcomes: Vec<(Recording, Deletion)>,
}

impl DeleteReport {
    /// How many were deleted and confirmed.
    pub fn deleted(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|(_, d)| *d == Deletion::Deleted)
            .count()
    }

    /// Whether every recording asked for was deleted and confirmed.
    pub fn all_deleted(&self) -> bool {
        self.deleted() == self.outcomes.len()
    }
}

/// Deletes `recordings` from the device over one connection.
///
/// Each is first looked up in a complete listing of its date, since the deletion is
/// confirmed by its absence from the listing afterwards, which cannot tell a deletion
/// from a recording that was never there. A recording listed with a duration (not 0) is
/// kept if the device now lists a different one. The listing that confirmed one deletion
/// serves as the next one's "before" on the same date.
pub async fn delete_recordings<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    recordings: &[Recording],
    timing: &Timing,
    mut on_outcome: impl FnMut(&Recording, Deletion) + Send,
) -> Result<DeleteReport> {
    let pocket = Pocket::connect_with(transport, address, key, timing.clone()).await?;
    let result = delete_with(&pocket, recordings, &mut on_outcome).await;
    pocket.close().await;
    result
}

async fn delete_with<L: crate::link::Link>(
    pocket: &Pocket<L>,
    recordings: &[Recording],
    on_outcome: &mut (impl FnMut(&Recording, Deletion) + Send),
) -> Result<DeleteReport> {
    let mut report = DeleteReport::default();
    let mut listings: HashMap<RecordingDate, Vec<Recording>> = HashMap::new();
    for recording in recordings {
        let outcome = delete_one(pocket, recording, &mut listings).await?;
        on_outcome(recording, outcome);
        report.outcomes.push((recording.clone(), outcome));
    }
    Ok(report)
}

async fn delete_one<L: crate::link::Link>(
    pocket: &Pocket<L>,
    recording: &Recording,
    listings: &mut HashMap<RecordingDate, Vec<Recording>>,
) -> Result<Deletion> {
    let listed = match listings.remove(recording.date()) {
        Some(listed) => listed,
        None => match pocket.list_complete(recording.date(), 2).await? {
            Some(listed) => listed,
            None => return Ok(Deletion::NotListed),
        },
    };
    let Some(now) = listed.iter().find(|r| r.id == recording.id) else {
        return Ok(Deletion::NotOnDevice);
    };
    if recording.duration_s > 0 && now.duration_s != recording.duration_s {
        return Ok(Deletion::Changed {
            listed_s: now.duration_s,
        });
    }
    let (outcome, remaining) = pocket.delete_and_list(recording).await?;
    if let Some(remaining) = remaining {
        listings.insert(recording.date().clone(), remaining);
    }
    Ok(match outcome {
        DeleteOutcome::Deleted => Deletion::Deleted,
        DeleteOutcome::StillListed => Deletion::StillListed,
        DeleteOutcome::Unconfirmed => Deletion::Unconfirmed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SimulatedPocket, mp3_audio};
    use crate::store::Via;
    use crate::types::RecordingId;

    const DATE: &str = "2026-12-01";

    fn rec(name: &str, duration_s: u32) -> Recording {
        Recording::new(RecordingId::parse(DATE, name).unwrap(), duration_s)
    }

    fn key() -> SessionKey {
        SimulatedPocket::KEY.parse().unwrap()
    }

    async fn delete(sim: &SimulatedPocket, recordings: &[Recording]) -> DeleteReport {
        delete_recordings(
            sim,
            SimulatedPocket::ADDRESS,
            &key(),
            recordings,
            &Timing::default(),
            |_, _| {},
        )
        .await
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn finds_only_recordings_with_a_complete_copy() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let sim = SimulatedPocket::new()
            .with_recording(DATE, "PH261201090000", 5)
            .with_recording(DATE, "PH261201100000", 5)
            .with_recording(DATE, "PH261201110000", 5)
            .with_recording("2026-11-01", "PH261101090000", 5);
        let a = rec("PH261201090000", 5);
        store.save(&a, &mp3_audio(5), true, Via::Ble).unwrap();
        store
            .save(&rec("PH261201100000", 5), &mp3_audio(5), false, Via::Ble)
            .unwrap();
        let candidates = find_downloaded(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &store,
            &CleanupOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(candidates.deletable, [a]);
        assert_eq!(candidates.kept.len(), 3);

        let since = CleanupOptions {
            since: Some(DATE.parse().unwrap()),
            ..CleanupOptions::default()
        };
        let candidates = find_downloaded(&sim, SimulatedPocket::ADDRESS, &key(), &store, &since)
            .await
            .unwrap();
        assert_eq!(candidates.kept.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn listing_is_tried_again_after_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 5);
        sim.faults(|f| f.failed_connects = 1);
        let candidates = find_downloaded(
            &sim,
            SimulatedPocket::ADDRESS,
            &key(),
            &Store::new(dir.path()),
            &CleanupOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(candidates.kept.len(), 1);

        sim.faults(|f| f.failed_connects = 2);
        assert!(
            find_downloaded(
                &sim,
                SimulatedPocket::ADDRESS,
                &key(),
                &Store::new(dir.path()),
                &CleanupOptions::default(),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn deletes_several_on_one_date() {
        let sim = SimulatedPocket::new()
            .with_recording(DATE, "PH261201090000", 5)
            .with_recording(DATE, "PH261201100000", 5)
            .with_recording(DATE, "PH261201110000", 5);
        let report = delete(&sim, &[rec("PH261201090000", 5), rec("PH261201100000", 5)]).await;
        assert!(report.all_deleted(), "{report:?}");
        assert_eq!(sim.recording_ids(), [format!("{DATE}/PH261201110000")]);
        let lists = sim
            .commands()
            .iter()
            .filter(|c| c.starts_with("APP&LIST&"))
            .count();
        assert_eq!(lists, 3, "one before, then one per deletion");
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_that_changed_is_kept() {
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 9);
        let report = delete(&sim, &[rec("PH261201090000", 5)]).await;
        assert_eq!(report.outcomes[0].1, Deletion::Changed { listed_s: 9 });
        assert_eq!(sim.recording_ids().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_named_by_hand_is_deleted_whatever_its_duration() {
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 9);
        let report = delete(&sim, &[rec("PH261201090000", 0)]).await;
        assert!(report.all_deleted());
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_not_on_the_device_is_reported() {
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 5);
        let report = delete(&sim, &[rec("PH261201230000", 0)]).await;
        assert_eq!(report.outcomes[0].1, Deletion::NotOnDevice);
        assert!(!sim.commands().iter().any(|c| c.starts_with("APP&D&")));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlistable_date_keeps_its_recordings() {
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 5);
        sim.faults(|f| f.truncated_listings = 2);
        let report = delete(&sim, &[rec("PH261201090000", 5)]).await;
        assert_eq!(report.outcomes[0].1, Deletion::NotListed);
        assert_eq!(sim.recording_ids().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_ignored_delete_is_still_listed() {
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 5);
        sim.faults(|f| f.ignored_deletes = 1);
        let report = delete(&sim, &[rec("PH261201090000", 5)]).await;
        assert_eq!(report.outcomes[0].1, Deletion::StillListed);
        assert!(!report.all_deleted());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unconfirmed_delete_is_reported_as_such() {
        let sim = SimulatedPocket::new().with_recording(DATE, "PH261201090000", 5);
        let mut outcomes = Vec::new();
        let recordings = [rec("PH261201090000", 5)];
        let pocket = Pocket::connect(&sim, SimulatedPocket::ADDRESS, &key())
            .await
            .unwrap();
        let mut listings = HashMap::new();
        listings.insert(DATE.parse().unwrap(), vec![rec("PH261201090000", 5)]);
        sim.faults(|f| f.truncated_listings = 2);
        for recording in &recordings {
            outcomes.push(delete_one(&pocket, recording, &mut listings).await.unwrap());
        }
        assert_eq!(outcomes, [Deletion::Unconfirmed]);
    }
}
