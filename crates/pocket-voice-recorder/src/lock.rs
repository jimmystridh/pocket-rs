//! One process at a time per device.
//!
//! The Pocket takes one connection at a time, and two processes downloading or deleting
//! at once (a `watch` service and a manual `download-all`, say) would fight over it. A
//! [`DeviceLock`] is an advisory lock on a file: held until dropped, released by the OS if
//! the process dies.
//!
//! Who holds it is noted in a file beside it, `<lock>.holder`: Windows locks are
//! mandatory, so no other process could read a note inside the locked file itself.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// An exclusive advisory lock on a file, held until dropped.
#[derive(Debug)]
pub struct DeviceLock {
    file: File,
    path: PathBuf,
}

impl DeviceLock {
    /// Takes the lock at `path`, creating the file (and its folder) if needed, and notes
    /// `holder` beside it so a process that finds it taken can say who has it.
    ///
    /// Fails at once with [`Error::Locked`] if another process holds it.
    pub fn acquire(path: &Path, holder: &str) -> Result<Self> {
        let context = |what: &str| format!("could not {what} the lock file {}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| Error::io(context("create the folder of"), e))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| Error::io(context("open"), e))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let noted = std::fs::read_to_string(holder_path(path)).unwrap_or_default();
                let holder = noted.trim();
                return Err(Error::Locked {
                    holder: if holder.is_empty() {
                        "unknown".into()
                    } else {
                        holder.into()
                    },
                });
            }
            Err(TryLockError::Error(e)) => return Err(Error::io(context("lock"), e)),
        }
        if let Err(error) = std::fs::write(holder_path(path), format!("{holder}\n")) {
            tracing::debug!(%error, "could not note the lock holder");
        }
        Ok(Self {
            file,
            path: path.to_owned(),
        })
    }

    /// The lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Where the holder of the lock at `path` is noted.
fn holder_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(".holder");
    PathBuf::from(name)
}

impl Drop for DeviceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(holder_path(&self.path));
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_holder_is_refused_and_told_who_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("device.lock");
        let first = DeviceLock::acquire(&path, "pid 1 (watch)").unwrap();
        assert_eq!(first.path(), path);
        let error = DeviceLock::acquire(&path, "pid 2 (download-all)").unwrap_err();
        assert!(
            matches!(&error, Error::Locked { holder } if holder == "pid 1 (watch)"),
            "{error}"
        );
        drop(first);
        DeviceLock::acquire(&path, "pid 2 (download-all)").unwrap();
    }

    #[test]
    fn a_holder_that_left_no_note_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.lock");
        let _first = DeviceLock::acquire(&path, "pid 1 (watch)").unwrap();
        std::fs::remove_file(holder_path(&path)).unwrap();
        let error = DeviceLock::acquire(&path, "pid 2").unwrap_err();
        assert!(
            matches!(&error, Error::Locked { holder } if holder == "unknown"),
            "{error}"
        );
    }

    #[test]
    fn releasing_removes_the_note() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.lock");
        drop(DeviceLock::acquire(&path, "pid 1 (watch)").unwrap());
        assert!(path.exists());
        assert!(!holder_path(&path).exists());
    }
}
