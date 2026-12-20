//! Only one change runs at a time.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Lock {
    path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LockError {
    /// A running change holds the lock.
    Busy(u32),
    Io(String),
}

impl Lock {
    /// Takes the lock. A lock left by a process that no longer runs is replaced.
    pub fn acquire(path: &Path, is_running: &dyn Fn(u32) -> bool) -> Result<Self, LockError> {
        // The second try is after removing a stale lock.
        for _ in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut file) => {
                    file.write_all(std::process::id().to_string().as_bytes())
                        .map_err(|error| LockError::Io(error.to_string()))?;
                    return Ok(Self {
                        path: path.to_path_buf(),
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let owner = fs::read_to_string(path)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok());
                    if let Some(pid) = owner.filter(|pid| is_running(*pid)) {
                        return Err(LockError::Busy(pid));
                    }
                    fs::remove_file(path).map_err(|error| LockError::Io(error.to_string()))?;
                }
                Err(error) => return Err(LockError::Io(error.to_string())),
            }
        }
        Err(LockError::Io("could not replace a stale lock".to_string()))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Whether a process with this id exists, according to `/proc`.
pub fn process_exists(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("kua-lock-{}-{name}", std::process::id()))
    }

    #[test]
    fn a_second_change_waits_for_the_first() {
        let path = lock_path("busy");
        let first = Lock::acquire(&path, &|_| true).unwrap();
        let second = Lock::acquire(&path, &|_| true);
        assert_eq!(second.unwrap_err(), LockError::Busy(std::process::id()));

        drop(first);
        assert!(!path.exists());
        assert!(Lock::acquire(&path, &|_| true).is_ok());
    }

    #[test]
    fn replaces_the_lock_of_a_process_that_is_gone() {
        let path = lock_path("stale");
        fs::write(&path, "999999").unwrap();
        let lock = Lock::acquire(&path, &|_| false).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            std::process::id().to_string()
        );
        drop(lock);
    }

    #[test]
    fn replaces_a_lock_without_a_valid_owner() {
        let path = lock_path("garbage");
        fs::write(&path, "not a number").unwrap();
        assert!(Lock::acquire(&path, &|_| true).is_ok());
    }
}
