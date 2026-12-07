//! Turning `MCU&F` / `MCU&LIST` replies into a listing, and knowing when it is complete.

use crate::protocol::{FileEntry, Message};
use crate::types::{Recording, RecordingDate, RecordingId, is_safe_id};

/// The recordings of one date, as one `LIST&<date>` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The recordings with safe names, in the order the device sent them.
    pub recordings: Vec<Recording>,
    /// True when the answer ended with `MCU&LIST&<count>` and the count matches the
    /// entries received. Without that, an empty or short answer cannot be told from one
    /// that arrived too late, so nothing should be concluded from it (for example that
    /// a deleted recording is gone).
    pub complete: bool,
    /// `date/name` of entries skipped because a name was not safe to use as a path.
    pub skipped: Vec<String>,
}

/// What a reply meant to a collection in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Not part of this answer.
    Ignore,
    /// Part of it; more may follow.
    Progress,
    /// The end of the answer.
    Done,
}

/// Accumulates one date's listing.
#[derive(Debug)]
pub(crate) struct ListingBuilder {
    date: RecordingDate,
    entries: Vec<FileEntry>,
    malformed: usize,
    end: ListEnd,
}

/// How a listing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListEnd {
    /// No `MCU&LIST` yet.
    Missing,
    /// `MCU&LIST&<n>`.
    Count(u32),
    /// `MCU&LIST&` with something other than a number.
    Garbled,
}

impl ListingBuilder {
    pub(crate) fn new(date: RecordingDate) -> Self {
        Self {
            date,
            entries: Vec::new(),
            malformed: 0,
            end: ListEnd::Missing,
        }
    }

    pub(crate) fn accept(&mut self, message: &Message) -> Step {
        match message {
            // Entries of other dates belong to another (late) answer. A repeated entry is
            // the same notification delivered twice, which BlueZ does.
            Message::File(entry) if entry.date == self.date.as_str() => {
                if !self.entries.contains(entry) {
                    self.entries.push(entry.clone());
                }
                Step::Progress
            }
            Message::MalformedFile(_) => {
                self.malformed += 1;
                Step::Progress
            }
            Message::ListEnd(count) => {
                self.end = count.map_or(ListEnd::Garbled, ListEnd::Count);
                Step::Done
            }
            _ => Step::Ignore,
        }
    }

    /// Every well-formed entry counts towards completeness, including one skipped for an
    /// unsafe name, so such a name cannot make its date incomplete for good. A malformed
    /// line makes the count fall short instead of the listing silently shrinking.
    pub(crate) fn finish(self) -> Listing {
        let complete = self.end == ListEnd::Count(self.entries.len() as u32);
        let mut recordings = Vec::with_capacity(self.entries.len());
        let mut skipped = Vec::new();
        for entry in self.entries {
            if is_safe_id(&entry.name) {
                let id = RecordingId::new(
                    self.date.clone(),
                    entry.name.parse().expect("validated by is_safe_id"),
                );
                recordings.push(Recording::new(id, entry.duration_s));
            } else {
                tracing::warn!(date = %self.date, name = %entry.name, "skipping a recording with an unsafe name");
                skipped.push(format!("{}/{}", entry.date, entry.name));
            }
        }
        Listing {
            recordings,
            complete,
            skipped,
        }
    }
}

/// Accumulates the answer to `LIST_DIRS`.
#[derive(Debug, Default)]
pub(crate) struct DatesBuilder {
    dates: Vec<RecordingDate>,
}

impl DatesBuilder {
    pub(crate) fn accept(&mut self, message: &Message) -> Step {
        match message {
            Message::Date(date) => {
                match RecordingDate::new(date.as_str()) {
                    Ok(date) if !self.dates.contains(&date) => self.dates.push(date),
                    Ok(_) => {}
                    Err(_) => tracing::warn!(%date, "skipping a date with an unsafe name"),
                }
                Step::Progress
            }
            Message::DatesEnd(_) => Step::Done,
            _ => Step::Ignore,
        }
    }

    pub(crate) fn finish(self) -> Vec<RecordingDate> {
        self.dates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date() -> RecordingDate {
        "2026-10-03".parse().unwrap()
    }

    fn build(lines: &[&str]) -> Listing {
        let mut builder = ListingBuilder::new(date());
        for line in lines {
            builder.accept(&Message::parse(line));
        }
        builder.finish()
    }

    #[test]
    fn list_files_parses_valid_rows() {
        let listing = build(&[
            "MCU&F&2026-10-03&20261003081846&25",
            "MCU&F&2026-10-03&20261003090502&1663",
            "MCU&LIST&002",
        ]);
        assert!(listing.complete);
        let durations: Vec<_> = listing.recordings.iter().map(|r| r.duration_s).collect();
        assert_eq!(durations, [25, 1663]);
    }

    #[test]
    fn list_files_keeps_ph_prefixed_names() {
        let listing = build(&["MCU&F&2026-10-03&PH261003211958&40", "MCU&LIST&1"]);
        assert_eq!(listing.recordings[0].name().as_str(), "PH261003211958");
    }

    #[test]
    fn list_files_drops_traversal_names_but_counts_them() {
        let listing = build(&[
            "MCU&F&2026-10-03&../../x&97",
            "MCU&F&2026-10-03&20261003090502&3",
            "MCU&LIST&2",
        ]);
        assert!(
            listing.complete,
            "an unsafe name must not make its date undeletable"
        );
        assert_eq!(listing.recordings.len(), 1);
        assert_eq!(listing.skipped, ["2026-10-03/../../x"]);
    }

    #[test]
    fn list_files_tolerates_non_numeric_duration() {
        let listing = build(&["MCU&F&2026-10-03&20261003090502&??", "MCU&LIST&1"]);
        assert_eq!(listing.recordings[0].duration_s, 0);
        assert!(listing.complete);
    }

    #[test]
    fn a_dropped_entry_makes_the_listing_incomplete() {
        let listing = build(&[
            "MCU&F&2026-10-03&2026100308",
            "MCU&F&2026-10-03&20261003090502&3",
            "MCU&LIST&2",
        ]);
        assert!(!listing.complete);
    }

    #[test]
    fn a_listing_without_its_count_is_incomplete() {
        assert!(!build(&["MCU&F&2026-10-03&20261003090502&3"]).complete);
        assert!(!build(&[]).complete);
        assert!(build(&["MCU&LIST&0"]).complete);
        assert!(!build(&["MCU&LIST&x"]).complete);
    }

    #[test]
    fn repeated_notifications_count_once() {
        let line = "MCU&F&2026-10-03&20261003090502&3";
        let listing = build(&[line, line, line, "MCU&LIST&1", "MCU&LIST&1"]);
        assert!(listing.complete);
        assert_eq!(listing.recordings.len(), 1);
    }

    #[test]
    fn entries_of_another_date_are_not_part_of_the_answer() {
        let listing = build(&["MCU&F&2026-10-02&20261002090502&3", "MCU&LIST&0"]);
        assert!(listing.complete);
        assert_eq!(listing.recordings, []);
    }

    #[test]
    fn dates_drop_traversal_names_and_repeats() {
        let mut builder = DatesBuilder::default();
        for line in [
            "MCU&DIRS&2026-03-26",
            "MCU&DIRS&../etc",
            "MCU&DIRS&2026-03-26",
        ] {
            assert_eq!(builder.accept(&Message::parse(line)), Step::Progress);
        }
        assert_eq!(
            builder.accept(&Message::parse("MCU&DIRS_SUM&002")),
            Step::Done
        );
        assert_eq!(builder.finish(), [date_of("2026-03-26")]);
    }

    fn date_of(text: &str) -> RecordingDate {
        text.parse().unwrap()
    }
}
