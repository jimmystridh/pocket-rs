//! What the app remembers between runs: the delete-after choice, and the device as last
//! seen so the icon shows its battery from the start.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use pocket_voice_recorder::agent::DeviceInfo;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Delete recordings from the Pocket once their verified copies are saved.
    pub delete_after: bool,
    pub device: Option<DeviceInfo>,
}

impl Prefs {
    /// The file beside the device lock, in the state folder.
    pub fn path(lock_path: &Path) -> PathBuf {
        lock_path.with_file_name("tray.json")
    }

    /// Reads `path`; a missing or unreadable file gives the defaults.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;

    #[test]
    fn round_trips_and_defaults_when_missing_or_broken() {
        let dir = tempfile::tempdir().unwrap();
        let path = Prefs::path(&dir.path().join("state").join("device.lock"));
        assert_eq!(path, dir.path().join("state").join("tray.json"));
        assert_eq!(Prefs::load(&path), Prefs::default());

        let prefs = Prefs {
            delete_after: true,
            device: Some(DeviceInfo {
                seen_at: Timestamp::UNIX_EPOCH,
                battery: Some(50),
                free_mb: Some(1),
                total_mb: Some(2),
                firmware: Some("1.8.9".into()),
                usb: Some(false),
                mode: None,
                state: None,
            }),
        };
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path), prefs);

        fs::write(&path, "{ not json").unwrap();
        assert_eq!(Prefs::load(&path), Prefs::default());
        fs::write(&path, r#"{"delete_after": true}"#).unwrap();
        assert!(Prefs::load(&path).delete_after);
        let before = r#"{"delete_after": true, "device": {"seen_at": "2026-12-07T17:00:00Z",
            "battery": 64, "free_mb": 1, "total_mb": 2, "firmware": "1.8.9", "recordings": 3}}"#;
        fs::write(&path, before).unwrap();
        let read = Prefs::load(&path);
        assert!(read.delete_after, "a file from the version before reads");
        assert_eq!(read.device.unwrap().battery, Some(64));
    }
}
