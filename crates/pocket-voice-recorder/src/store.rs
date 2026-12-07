//! Where downloads go, and what is known about each.
//!
//! A [`Store`] keeps recordings as `<root>/<date>/<name>.mp3` (or `<root>/<name>.mp3`,
//! with [`Layout::Flat`]), each with a sidecar `<name>.mp3.json` ([`Sidecar`]) saying
//! what its download checked. The sidecar is what
//! makes deleting from the device safe: only a copy whose download was verified, and
//! that still matches what was written, counts as complete.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::types::{Recording, RecordingId};

/// How a recording was downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    /// Over Bluetooth LE.
    Ble,
    /// Over the device's WiFi access point.
    Wifi,
}

/// What a download wrote, next to the file as `<file>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sidecar {
    /// The format version, [`Sidecar::VERSION`].
    pub version: u32,
    /// The device announced a size and exactly that many bytes arrived. A copy that is
    /// not verified is downloaded again and never justifies deleting from the device.
    pub verified: bool,
    /// Bytes written.
    pub size: u64,
    /// The duration the device listed when it was downloaded; 0 if it was not listed.
    pub duration_s: u32,
    /// SHA-256 of what was written, in hex.
    pub sha256: String,
    /// When it was downloaded.
    pub downloaded_at: Timestamp,
    /// How it was downloaded.
    pub transport: Via,
}

impl Sidecar {
    /// The current format version.
    pub const VERSION: u32 = 1;

    /// The sidecar path of `file`: `<file>.json`.
    pub fn path_for(file: &Path) -> PathBuf {
        let mut name = file.as_os_str().to_owned();
        name.push(".json");
        PathBuf::from(name)
    }

    /// The sidecar of `file`, if there is a readable one.
    pub fn read(file: &Path) -> Option<Self> {
        let text = fs::read_to_string(Self::path_for(file)).ok()?;
        match serde_json::from_str(&text) {
            Ok(sidecar) => Some(sidecar),
            Err(error) => {
                tracing::warn!(file = %file.display(), %error, "unreadable sidecar");
                None
            }
        }
    }

    /// Writes the sidecar of `file`, atomically.
    pub fn write(&self, file: &Path) -> Result<()> {
        let mut text = serde_json::to_string_pretty(self).map_err(|e| {
            Error::io(
                "could not encode a sidecar",
                io::Error::new(io::ErrorKind::InvalidData, e),
            )
        })?;
        text.push('\n');
        let path = Self::path_for(file);
        write_atomically(&path, text.as_bytes())
            .map_err(|e| Error::io(format!("could not write {}", path.display()), e))
    }

    /// A sidecar for `data`, a download of `recording`.
    pub fn describe(data: &[u8], recording: &Recording, verified: bool, transport: Via) -> Self {
        Self {
            version: Self::VERSION,
            verified,
            size: data.len() as u64,
            duration_s: recording.duration_s,
            sha256: sha256_hex(data),
            downloaded_at: Timestamp::now(),
            transport,
        }
    }
}

/// A recording written to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// Where.
    pub path: PathBuf,
    /// What its sidecar says.
    pub sidecar: Sidecar,
}

/// How a [`Store`] arranges recordings under its root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Layout {
    /// `<root>/<date>/<name>.mp3`, a folder per device date, as upstream.
    #[default]
    Dated,
    /// `<root>/<name>.mp3`: the names carry the date and time already.
    Flat,
}

impl Layout {
    /// Its name in configuration: `dated` or `flat`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dated => "dated",
            Self::Flat => "flat",
        }
    }
}

impl fmt::Display for Layout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Layout {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dated" => Ok(Self::Dated),
            "flat" => Ok(Self::Flat),
            _ => Err(Error::Invalid {
                what: "layout (dated or flat)",
                value: s.to_owned(),
            }),
        }
    }
}

/// The download directory, arranged by its [`Layout`], each recording with a [`Sidecar`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    root: PathBuf,
    layout: Layout,
}

impl Store {
    /// A store rooted at `root`, which need not exist yet, with a folder per date.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            layout: Layout::Dated,
        }
    }

    /// The same store, arranged by `layout`.
    #[must_use]
    pub fn with_layout(mut self, layout: Layout) -> Self {
        self.layout = layout;
        self
    }

    /// How recordings are arranged.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// The root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where `id` is saved.
    pub fn path_for(&self, id: &RecordingId) -> PathBuf {
        match self.layout {
            Layout::Dated => self.root.join(id.date.as_str()).join(id.file_name()),
            Layout::Flat => self.root.join(id.file_name()),
        }
    }

    /// Whether `id` should be downloaded: it is missing, or its copy is marked
    /// unverified. A file without a sidecar counts as downloaded.
    pub fn needs_download(&self, id: &RecordingId) -> bool {
        needs_download(&self.path_for(id))
    }

    /// Whether the store holds a complete copy of `listed`, the recording as the device
    /// lists it now: see [`has_complete_copy`].
    pub fn has_complete_copy(&self, listed: &Recording) -> bool {
        has_complete_copy(&self.path_for(&listed.id), listed)
    }

    /// Saves a download of `recording` (see [`save_recording`]).
    pub fn save(
        &self,
        recording: &Recording,
        data: &[u8],
        verified: bool,
        transport: Via,
    ) -> Result<Saved> {
        save_recording(
            &self.path_for(&recording.id),
            recording,
            data,
            verified,
            transport,
        )
    }
}

/// Whether `path` should be downloaded: it is missing, or its sidecar marks it unverified.
///
/// A file without a sidecar (put there by hand or by another tool) counts as downloaded,
/// and so does a verified sidecar whose file has gone: another tool took the recording
/// (a transcription inbox that archives what it processed, say), and downloading it again
/// would hand it over twice. Such a sidecar never justifies deleting from the device:
/// see [`has_complete_copy`].
pub fn needs_download(path: &Path) -> bool {
    let sidecar = Sidecar::read(path);
    if !path.exists() {
        return !sidecar.is_some_and(|sidecar| sidecar.verified);
    }
    sidecar.is_some_and(|sidecar| !sidecar.verified)
}

/// Whether `path` is a verified download of `listed`, the recording as the device lists
/// it now.
///
/// The sidecar must say the download was verified, the file must have the size and
/// SHA-256 it recorded, and the device must list the same duration it did then, so a
/// recording that grew after it was downloaded, or a name reused for a new recording, is
/// kept. A file without a sidecar never counts. Deleting from the device cannot be undone,
/// so this errs towards keeping recordings.
pub fn has_complete_copy(path: &Path, listed: &Recording) -> bool {
    let Some(sidecar) = Sidecar::read(path) else {
        return false;
    };
    if !(sidecar.verified
        && sidecar.size > 0
        && sidecar.duration_s > 0
        && sidecar.duration_s == listed.duration_s)
    {
        return false;
    }
    match fs::metadata(path) {
        Ok(meta) if meta.len() == sidecar.size => {}
        _ => return false,
    }
    fs::read(path).is_ok_and(|data| sha256_hex(&data) == sidecar.sha256)
}

/// Writes a download of `recording` to `path`, with its sidecar.
///
/// The sidecar is written first, marked unverified, and the file goes through a `.part`
/// file synced before it is renamed into place; only then is the sidecar marked verified
/// (if `verified`). A crash or full disk at any point leaves either an unverified copy
/// (downloaded again next time) or a complete, verified one.
pub fn save_recording(
    path: &Path,
    recording: &Recording,
    data: &[u8],
    verified: bool,
    transport: Via,
) -> Result<Saved> {
    let context = |what: &str| format!("could not {what} {}", path.display());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| Error::io(context("create the folder of"), e))?;
    }
    let mut sidecar = Sidecar::describe(data, recording, false, transport);
    sidecar.write(path)?;
    let mut partial = path.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    write_synced(&partial, data)
        .and_then(|()| fs::rename(&partial, path))
        .map_err(|e| {
            let _ = fs::remove_file(&partial);
            Error::io(context("write"), e)
        })?;
    sync_parent(path);
    if verified {
        sidecar.verified = true;
        sidecar.write(path)?;
    }
    Ok(Saved {
        path: path.to_owned(),
        sidecar,
    })
}

/// SHA-256 of `data`, in lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn write_synced(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(data)?;
    file.sync_all()
}

/// Writes `data` to `path` through a temporary file of its own in the same folder.
pub(crate) fn write_atomically(path: &Path, data: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(
        ".{}.{:08x}.tmp",
        std::process::id(),
        rand::random::<u32>()
    ));
    let tmp = path.with_file_name(tmp_name);
    let result = (|| {
        let mut file = File::create_new(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Makes a rename in `path`'s folder durable, where the platform allows.
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent()
        && let Ok(dir) = File::open(dir)
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(duration_s: u32) -> Recording {
        Recording::new(
            RecordingId::parse("2026-12-01", "PH261201090000").unwrap(),
            duration_s,
        )
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("Pocket Recordings"));
        (dir, store)
    }

    #[test]
    fn saves_under_the_date_with_a_sidecar() {
        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        assert_eq!(
            saved.path,
            store.root().join("2026-12-01").join("PH261201090000.mp3")
        );
        assert_eq!(fs::read(&saved.path).unwrap(), b"audio");
        let sidecar = Sidecar::read(&saved.path).unwrap();
        assert_eq!(sidecar, saved.sidecar);
        assert!(sidecar.verified);
        assert_eq!(sidecar.size, 5);
        assert_eq!(sidecar.duration_s, 30);
        assert_eq!(sidecar.transport, Via::Ble);
        assert_eq!(sidecar.sha256, sha256_hex(b"audio"));
        let json = fs::read_to_string(Sidecar::path_for(&saved.path)).unwrap();
        assert!(json.contains("\"transport\": \"ble\""), "{json}");
        let mut files: Vec<_> = fs::read_dir(saved.path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(files, ["PH261201090000.mp3", "PH261201090000.mp3.json"]);
    }

    #[test]
    fn a_flat_store_saves_beside_the_others_and_finds_its_copies() {
        let (_dir, store) = store();
        let store = store.with_layout(Layout::Flat);
        let saved = store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        assert_eq!(saved.path, store.root().join("PH261201090000.mp3"));
        assert!(store.root().join("PH261201090000.mp3.json").is_file());
        assert!(!store.needs_download(&rec(30).id));
        assert!(store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn layouts_parse_from_their_names() {
        for layout in [Layout::Dated, Layout::Flat] {
            assert_eq!(layout.to_string().parse::<Layout>().unwrap(), layout);
        }
        assert_eq!(" Flat ".parse::<Layout>().unwrap(), Layout::Flat);
        assert!("by-date".parse::<Layout>().is_err());
        assert_eq!(Store::new("x").layout(), Layout::Dated);
    }

    #[test]
    fn an_unverified_copy_taken_by_another_tool_is_downloaded_again() {
        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", false, Via::Ble).unwrap();
        fs::remove_file(&saved.path).unwrap();
        assert!(store.needs_download(&rec(30).id));
    }

    #[test]
    fn a_missing_file_needs_downloading() {
        let (_dir, store) = store();
        assert!(store.needs_download(&rec(30).id));
    }

    #[test]
    fn a_verified_copy_does_not() {
        let (_dir, store) = store();
        store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        assert!(!store.needs_download(&rec(30).id));
    }

    #[test]
    fn an_unverified_copy_is_downloaded_again() {
        let (_dir, store) = store();
        store.save(&rec(30), b"audio", false, Via::Ble).unwrap();
        assert!(store.needs_download(&rec(30).id));
    }

    #[test]
    fn a_file_without_a_sidecar_counts_as_downloaded_but_never_complete() {
        let (_dir, store) = store();
        let path = store.path_for(&rec(30).id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"audio").unwrap();
        assert!(!store.needs_download(&rec(30).id));
        assert!(!store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn a_verified_copy_of_the_listed_recording_is_complete() {
        let (_dir, store) = store();
        store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        assert!(store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn an_unverified_copy_is_never_complete() {
        let (_dir, store) = store();
        store.save(&rec(30), b"audio", false, Via::Ble).unwrap();
        assert!(!store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn a_recording_that_grew_since_is_not_complete() {
        let (_dir, store) = store();
        store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        assert!(!store.has_complete_copy(&rec(45)));
    }

    #[test]
    fn an_unlisted_duration_is_never_complete() {
        let (_dir, store) = store();
        store.save(&rec(0), b"audio", true, Via::Ble).unwrap();
        assert!(!store.has_complete_copy(&rec(0)));
    }

    #[test]
    fn a_copy_of_another_size_is_not_complete() {
        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        fs::write(&saved.path, b"audi").unwrap();
        assert!(!store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn a_changed_copy_of_the_same_size_is_not_complete() {
        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        fs::write(&saved.path, b"AUDIO").unwrap();
        assert!(!store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn a_corrupt_sidecar_counts_as_no_record() {
        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", false, Via::Ble).unwrap();
        fs::write(Sidecar::path_for(&saved.path), "{").unwrap();
        assert!(!store.needs_download(&rec(30).id));
        assert!(!store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn a_failed_write_leaves_an_unverified_mark_and_no_part_file() {
        let (_dir, store) = store();
        let path = store.path_for(&rec(30).id);
        // A directory in the way makes the rename fail after the sidecar is written.
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("blocker"), b"").unwrap();
        assert!(store.save(&rec(30), b"audio", true, Via::Ble).is_err());
        assert!(!Sidecar::read(&path).unwrap().verified);
        let mut partial = path.clone().into_os_string();
        partial.push(".part");
        assert!(!Path::new(&partial).exists());
    }

    #[test]
    fn a_recorded_copy_that_is_gone_is_handed_off_but_never_complete() {
        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        fs::remove_file(&saved.path).unwrap();
        assert!(!store.has_complete_copy(&rec(30)), "never enough to delete");
        assert!(!store.needs_download(&rec(30).id), "another tool took it");
    }

    #[test]
    fn an_empty_copy_is_never_complete() {
        let (_dir, store) = store();
        store.save(&rec(30), b"", true, Via::Ble).unwrap();
        assert!(!store.has_complete_copy(&rec(30)));
    }

    #[test]
    fn an_unverified_download_replaces_an_older_verified_record() {
        let (_dir, store) = store();
        store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        let saved = store.save(&rec(30), b"aud", false, Via::Ble).unwrap();
        assert!(!Sidecar::read(&saved.path).unwrap().verified);
        assert!(!store.has_complete_copy(&rec(30)));
        assert!(store.needs_download(&rec(30).id));
    }

    #[cfg(unix)]
    #[test]
    fn the_sidecar_is_as_readable_as_the_recording() {
        use std::os::unix::fs::PermissionsExt as _;

        let (_dir, store) = store();
        let saved = store.save(&rec(30), b"audio", true, Via::Ble).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&Sidecar::path_for(&saved.path)),
            mode(&saved.path),
            "a tool that can read the recordings can read their records"
        );
    }

    #[test]
    fn sidecar_round_trips_through_json() {
        let sidecar = Sidecar::describe(b"x", &rec(30), true, Via::Wifi);
        let json = serde_json::to_string(&sidecar).unwrap();
        assert_eq!(serde_json::from_str::<Sidecar>(&json).unwrap(), sidecar);
    }
}
