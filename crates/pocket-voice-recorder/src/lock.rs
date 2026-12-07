//! One process at a time per device.
//!
//! The Pocket takes one connection at a time, and two processes downloading or deleting
//! at once (a `watch` service and a manual `download-all`, say) would fight over it. A
//! [`DeviceLock`] is an advisory lock on a file: held until dropped, released by the OS if
//! the process dies.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// An exclusive advisory lock on a file, held until dropped.
#[derive(Debug)]
pub struct DeviceLock {
    file: File,
    path: PathBuf,
}

impl DeviceLock {
    /// Takes the lock at `path`, creating the file (and its folder) if needed, and writes
    /// `holder` into it so a process that finds it taken can say who has it.
    ///
    /// Fails at once with [`Error::Locked`] if another process holds it.
    pub fn acquire(path: &Path, holder: &str) -> Result<Self> {
        let context = |what: &str| format!("could not {what} the lock file {}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| Error::io(context("create the folder of"), e))?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| Error::io(context("open"), e))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut text = String::new();
                let _ = file.read_to_string(&mut text);
                let holder = text.trim();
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
        let written = file
            .set_len(0)
            .and_then(|()| file.seek(SeekFrom::Start(0)))
            .and_then(|_| writeln!(file, "{holder}"))
            .and_then(|()| file.flush());
        if let Err(error) = written {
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

impl Drop for DeviceLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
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
}
