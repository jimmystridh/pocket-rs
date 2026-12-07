//! What came in recently, from the sidecars in the recordings folder.
//!
//! The sidecars stay when another tool takes the recordings away, so the history still
//! shows what was handed off.

use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use pocket_voice_recorder::store::Sidecar;

/// One downloaded recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Where it was saved; it may have been taken away since.
    pub path: PathBuf,
    /// When it was recorded, from its name.
    pub recorded_at: Option<Timestamp>,
    pub duration_s: u32,
    pub downloaded_at: Timestamp,
}

/// The `limit` most recently recorded downloads in `root` and its date folders.
pub fn recent(root: &Path, limit: usize) -> Vec<Entry> {
    let mut entries = Vec::new();
    collect(root, &mut entries);
    if let Ok(dirs) = fs::read_dir(root) {
        for dir in dirs.flatten() {
            if dir.file_type().is_ok_and(|t| t.is_dir()) {
                collect(&dir.path(), &mut entries);
            }
        }
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.recorded_at.unwrap_or(e.downloaded_at)));
    entries.truncate(limit);
    entries
}

fn collect(dir: &Path, entries: &mut Vec<Entry>) {
    let Ok(files) = fs::read_dir(dir) else {
        return;
    };
    for file in files.flatten() {
        let sidecar_path = file.path();
        let Some(name) = sidecar_path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".mp3.json"))
        else {
            continue;
        };
        let path = sidecar_path.with_extension("");
        let Some(sidecar) = Sidecar::read(&path) else {
            continue;
        };
        entries.push(Entry {
            name: name.to_owned(),
            recorded_at: recorded_at(name),
            duration_s: sidecar.duration_s,
            downloaded_at: sidecar.downloaded_at,
            path,
        });
    }
}

/// When a recording named by the device was made: `YYYYMMDDHHMMSS` or
/// `PHYYMMDDHHMMSS`, both in UTC.
pub fn recorded_at(name: &str) -> Option<Timestamp> {
    let digits = match name.strip_prefix("PH") {
        Some(short) if short.len() == 12 => format!("20{short}"),
        Some(_) => return None,
        None => name.to_owned(),
    };
    if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let civil = DateTime::strptime("%Y%m%d%H%M%S", &digits).ok()?;
    civil
        .to_zoned_datetime(TimeZone::UTC)
        .ok()
        .map(|z| z.timestamp())
}

#[cfg(test)]
mod tests {
    use pocket_voice_recorder::store::{Store, Via};
    use pocket_voice_recorder::{Recording, RecordingId};

    use super::*;

    fn save(store: &Store, date: &str, name: &str, seconds: u32) -> PathBuf {
        let recording = Recording::new(RecordingId::parse(date, name).unwrap(), seconds);
        store
            .save(&recording, b"audio", true, Via::Ble)
            .unwrap()
            .path
    }

    #[test]
    fn names_carry_the_time_in_utc() {
        assert_eq!(
            recorded_at("20261207171015"),
            Some("2026-12-07T17:10:15Z".parse().unwrap())
        );
        assert_eq!(
            recorded_at("PH261207142707"),
            Some("2026-12-07T14:27:07Z".parse().unwrap())
        );
        assert_eq!(recorded_at("PH2612"), None);
        assert_eq!(recorded_at("notes"), None);
        assert_eq!(recorded_at("20261399999999"), None);
    }

    #[test]
    fn newest_first_from_both_layouts_including_handed_off_copies() {
        let dir = tempfile::tempdir().unwrap();
        let dated = Store::new(dir.path());
        let flat = Store::new(dir.path()).with_layout(pocket_voice_recorder::store::Layout::Flat);
        save(&dated, "2026-12-01", "20261201090000", 30);
        let taken = save(&flat, "2026-12-03", "20261203090000", 45);
        save(&flat, "2026-12-02", "PH261202090000", 5);
        fs::remove_file(&taken).unwrap();
        fs::write(dir.path().join("notes.txt"), "not a recording").unwrap();

        let entries = recent(dir.path(), 10);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["20261203090000", "PH261202090000", "20261201090000"]
        );
        assert_eq!(entries[0].duration_s, 45);
        assert_eq!(entries[0].path, taken);
        assert_eq!(recent(dir.path(), 1).len(), 1);
    }

    #[test]
    fn a_missing_folder_has_no_history() {
        assert_eq!(recent(Path::new("/nonexistent/pocket"), 10), []);
    }
}
