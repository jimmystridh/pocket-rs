//! The live copy of a recording under way: what the device streamed, written as it
//! arrives, so it can be listened to or transcribed before the recording ends. The
//! download afterwards replaces it.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::types::is_safe_id;

/// Where the live copy of `name` is written in `dir`.
pub(crate) fn path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.mp3"))
}

/// Removes the live copy of `name`, once a verified download has replaced it.
pub(crate) fn remove(dir: &Path, name: &str) {
    let path = path(dir, name);
    match fs::remove_file(&path) {
        Ok(()) => tracing::debug!(path = %path.display(), "removed the live copy"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not remove the live copy");
        }
    }
}

/// Writes one live copy at a time.
#[derive(Debug)]
pub(crate) struct LiveCopy {
    dir: PathBuf,
    open: Option<(PathBuf, File)>,
    len: u64,
}

impl LiveCopy {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            open: None,
            len: 0,
        }
    }

    /// Starts writing the copy of `name`; `append` continues one written before the
    /// connection dropped. Returns its path, or `None` if it cannot be written.
    pub(crate) fn open(&mut self, name: &str, append: bool) -> Option<PathBuf> {
        self.close();
        self.len = 0;
        if !is_safe_id(name) {
            tracing::warn!(
                name,
                "no live copy: the recording's name cannot name a file"
            );
            return None;
        }
        let path = path(&self.dir, name);
        let opened = fs::create_dir_all(&self.dir).and_then(|()| {
            OpenOptions::new()
                .create(true)
                .append(append)
                .write(true)
                .truncate(!append)
                .open(&path)
        });
        match opened {
            Ok(file) => {
                self.len = file.metadata().map_or(0, |m| m.len());
                self.open = Some((path.clone(), file));
                Some(path)
            }
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "cannot write the live copy");
                None
            }
        }
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        let Some((path, file)) = &mut self.open else {
            return;
        };
        if let Err(error) = file.write_all(bytes) {
            tracing::warn!(%error, path = %path.display(), "writing the live copy failed");
            self.open = None;
            return;
        }
        self.len += bytes.len() as u64;
    }

    /// Bytes in the copy being written.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn close(&mut self) {
        if let Some((_, mut file)) = self.open.take() {
            let _ = file.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_leads_out_of_the_folder_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.mp3");
        fs::write(&outside, b"precious").unwrap();
        let mut copy = LiveCopy::new(dir.path().join("live"));
        assert_eq!(copy.open("../outside", false), None);
        copy.write(b"audio");
        assert_eq!(fs::read(&outside).unwrap(), b"precious");
    }

    #[test]
    fn a_copy_is_written_continued_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let mut copy = LiveCopy::new(live.clone());
        let path = copy.open("PH261207223429", false).unwrap();
        assert_eq!(path, live.join("PH261207223429.mp3"));
        copy.write(b"abc");
        copy.close();
        copy.write(b"ignored once closed");
        copy.open("PH261207223429", true).unwrap();
        assert_eq!(copy.len(), 3);
        copy.write(b"def");
        copy.close();
        assert_eq!(fs::read(&path).unwrap(), b"abcdef");
        copy.open("PH261207223429", false).unwrap();
        copy.close();
        assert_eq!(
            fs::read(&path).unwrap(),
            b"",
            "a new recording starts afresh"
        );
        remove(&live, "PH261207223429");
        assert!(!path.exists());
        remove(&live, "PH261207223429");
    }
}
