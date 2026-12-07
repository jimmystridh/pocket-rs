//! The words in the menu, from a [`Snapshot`].

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};

use crate::history::Entry;
use crate::icon::Face;
use crate::worker::{Activity, DeviceInfo, Outcome, Snapshot};

/// The icon for what is known.
pub fn face(snapshot: &Snapshot) -> Face {
    snapshot
        .device
        .as_ref()
        .and_then(|d| d.battery)
        .map_or(Face::Unknown, Face::Level)
}

/// The menu's first line.
pub fn headline(snapshot: &Snapshot) -> String {
    match snapshot.device.as_ref().and_then(|d| d.battery) {
        Some(percent) => format!("Pocket: battery {percent}%"),
        None => "Pocket: not seen yet".into(),
    }
}

/// Free space, e.g. `58.2 GB free of 59.6 GB`.
pub fn storage(info: &DeviceInfo) -> Option<String> {
    let (free, total) = (info.free_mb?, info.total_mb?);
    Some(format!("{} free of {}", size(free), size(total)))
}

/// What is on the device and its firmware.
pub fn details(info: &DeviceInfo) -> Option<String> {
    let parts: Vec<String> = [
        info.recordings.map(|n| match n {
            1 => "1 recording on the device".to_owned(),
            n => format!("{n} recordings on the device"),
        }),
        info.firmware.as_ref().map(|f| format!("firmware {f}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// When the device was last around.
pub fn seen(info: &DeviceInfo, now: Timestamp) -> String {
    format!("Last seen {}", ago(info.seen_at, now))
}

/// What is happening, or how the last check went.
pub fn status(snapshot: &Snapshot, now: Timestamp) -> String {
    match snapshot.activity {
        Activity::Looking => return "Looking for the Pocket...".into(),
        Activity::Reading => return "Reading the Pocket...".into(),
        Activity::Downloading { index, total } => {
            return format!("Downloading {index} of {total}...");
        }
        Activity::Deleting => return "Deleting downloaded recordings from the Pocket...".into(),
        Activity::Idle => {}
    }
    let checked = snapshot
        .checked_at
        .map(|at| format!(" (checked {})", ago(at, now)))
        .unwrap_or_default();
    match &snapshot.outcome {
        None => "Not checked yet".into(),
        Some(Outcome::Absent) => format!("Not in range{checked}"),
        Some(Outcome::Busy(holder)) => format!("Skipped: in use by {holder}"),
        Some(Outcome::Failed(why)) => format!("Failed: {}", shorten(why, 70)),
        Some(Outcome::Synced {
            saved,
            failed,
            deleted,
        }) => {
            let mut parts = Vec::new();
            match saved {
                0 if *failed == 0 => parts.push("Up to date".to_owned()),
                0 => {}
                1 => parts.push("Downloaded 1 recording".to_owned()),
                n => parts.push(format!("Downloaded {n} recordings")),
            }
            if *failed > 0 {
                parts.push(format!("{failed} failed"));
            }
            if *deleted > 0 {
                parts.push(format!("{deleted} deleted from the Pocket"));
            }
            format!("{}{checked}", parts.join(", "))
        }
    }
}

/// One line of the history, e.g. `Today 18:10, 0:58`.
pub fn history_line(entry: &Entry, now: Timestamp, tz: &TimeZone) -> String {
    let when = entry
        .recorded_at
        .unwrap_or(entry.downloaded_at)
        .to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let day = if when.date() == today {
        "Today".to_owned()
    } else if today.yesterday().is_ok_and(|y| when.date() == y) {
        "Yesterday".to_owned()
    } else if when.date() > today.saturating_sub(6.days()) {
        when.strftime("%A").to_string()
    } else {
        when.strftime("%-d %b").to_string()
    };
    let (m, s) = (entry.duration_s / 60, entry.duration_s % 60);
    format!("{day} {}, {m}:{s:02}", when.strftime("%H:%M"))
}

/// The tooltip.
pub fn tooltip(snapshot: &Snapshot, now: Timestamp) -> String {
    format!("{}\n{}", headline(snapshot), status(snapshot, now))
}

fn size(mb: u64) -> String {
    if mb >= 1024 {
        format!("{:.1} GB", mb as f64 / 1024.0)
    } else {
        format!("{mb} MB")
    }
}

/// `just now`, `12 min ago`, `3 h ago`, `2 days ago`.
pub fn ago(then: Timestamp, now: Timestamp) -> String {
    let seconds = now.duration_since(then).as_secs().max(0);
    match seconds {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "1 day ago".into(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

fn shorten(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= max {
        line.to_owned()
    } else {
        let cut: String = line.chars().take(max - 3).collect();
        format!("{cut}...")
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn info() -> DeviceInfo {
        DeviceInfo {
            seen_at: at("2026-12-07T17:00:00Z"),
            battery: Some(82),
            free_mb: Some(59_600),
            total_mb: Some(61_032),
            firmware: Some("1.8.9".into()),
            recordings: Some(3),
        }
    }

    #[test]
    fn the_headline_and_icon_follow_the_battery() {
        let mut snapshot = Snapshot::default();
        assert_eq!(headline(&snapshot), "Pocket: not seen yet");
        assert_eq!(face(&snapshot), Face::Unknown);
        snapshot.device = Some(info());
        assert_eq!(headline(&snapshot), "Pocket: battery 82%");
        assert_eq!(face(&snapshot), Face::Level(82));
    }

    #[test]
    fn device_lines() {
        assert_eq!(storage(&info()).unwrap(), "58.2 GB free of 59.6 GB");
        assert_eq!(
            details(&info()).unwrap(),
            "3 recordings on the device, firmware 1.8.9"
        );
        let small = DeviceInfo {
            free_mb: Some(900),
            total_mb: Some(1000),
            recordings: Some(1),
            firmware: None,
            ..info()
        };
        assert_eq!(storage(&small).unwrap(), "900 MB free of 1000 MB");
        assert_eq!(details(&small).unwrap(), "1 recording on the device");
        assert_eq!(
            seen(&info(), at("2026-12-07T17:12:30Z")),
            "Last seen 12 min ago"
        );
    }

    #[test]
    fn status_lines() {
        let now = at("2026-12-07T18:00:00Z");
        let mut snapshot = Snapshot {
            checked_at: Some(at("2026-12-07T17:55:00Z")),
            ..Snapshot::default()
        };
        assert_eq!(status(&snapshot, now), "Not checked yet");
        let cases = [
            (Outcome::Absent, "Not in range (checked 5 min ago)"),
            (
                Outcome::Synced {
                    saved: 0,
                    failed: 0,
                    deleted: 0,
                },
                "Up to date (checked 5 min ago)",
            ),
            (
                Outcome::Synced {
                    saved: 2,
                    failed: 1,
                    deleted: 2,
                },
                "Downloaded 2 recordings, 1 failed, 2 deleted from the Pocket (checked 5 min ago)",
            ),
            (
                Outcome::Busy("pid 7 (download-all)".into()),
                "Skipped: in use by pid 7 (download-all)",
            ),
            (
                Outcome::Failed("line one\nline two".into()),
                "Failed: line one",
            ),
        ];
        for (outcome, expected) in cases {
            snapshot.outcome = Some(outcome);
            assert_eq!(status(&snapshot, now), expected);
        }
        snapshot.activity = Activity::Downloading { index: 2, total: 5 };
        assert_eq!(status(&snapshot, now), "Downloading 2 of 5...");
    }

    #[test]
    fn history_lines_name_the_day_in_local_time() {
        let tz = TimeZone::fixed(jiff::tz::offset(1));
        let now = at("2026-12-07T20:00:00Z");
        let entry = |recorded: &str, seconds| Entry {
            name: "x".into(),
            path: PathBuf::from("x.mp3"),
            recorded_at: Some(at(recorded)),
            duration_s: seconds,
            downloaded_at: now,
        };
        assert_eq!(
            history_line(&entry("2026-12-07T17:10:15Z", 58), now, &tz),
            "Today 18:10, 0:58"
        );
        assert_eq!(
            history_line(&entry("2026-12-06T08:00:00Z", 605), now, &tz),
            "Yesterday 09:00, 10:05"
        );
        assert_eq!(
            history_line(&entry("2026-12-03T08:00:00Z", 1), now, &tz),
            "Thursday 09:00, 0:01"
        );
        assert_eq!(
            history_line(&entry("2026-11-20T08:00:00Z", 1), now, &tz),
            "20 Nov 09:00, 0:01"
        );
    }

    #[test]
    fn ages() {
        let now = at("2026-12-07T18:00:00Z");
        assert_eq!(ago(at("2026-12-07T17:59:30Z"), now), "just now");
        assert_eq!(ago(at("2026-12-07T15:00:00Z"), now), "3 h ago");
        assert_eq!(ago(at("2026-12-06T17:00:00Z"), now), "1 day ago");
        assert_eq!(ago(at("2026-12-01T18:00:00Z"), now), "6 days ago");
        assert_eq!(ago(at("2026-12-08T18:00:00Z"), now), "just now");
    }
}
