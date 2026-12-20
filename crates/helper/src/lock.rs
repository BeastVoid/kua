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
    /// Takes the lock. A lock whose owner is not a running helper is replaced: the
    /// process is gone, or its id was given to another program, or it is this process.
    pub fn acquire(path: &Path, is_helper: &dyn Fn(u32) -> bool) -> Result<Self, LockError> {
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
                    let own = std::process::id();
                    if let Some(pid) = owner.filter(|pid| *pid != own && is_helper(*pid)) {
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

/// The name of the helper, as `/proc/<pid>/comm` shows it.
const HELPER_NAME: &str = "kua-helper";

/// Whether the process with this id is a running `kua-helper`, according to `/proc`.
/// A process with another name has the id of a helper that is gone.
pub fn is_helper(pid: u32) -> bool {
    let comm = Path::new("/proc").join(pid.to_string()).join("comm");
    fs::read_to_string(comm).is_ok_and(|name| name.trim() == HELPER_NAME)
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
        // The id of another running helper.
        fs::write(&path, "4242").unwrap();
        let second = Lock::acquire(&path, &|pid| pid == 4242);
        assert_eq!(second.unwrap_err(), LockError::Busy(4242));
        // The lock of the other helper is left alone.
        assert_eq!(fs::read_to_string(&path).unwrap(), "4242");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn releases_the_lock_when_done() {
        let path = lock_path("release");
        let lock = Lock::acquire(&path, &|_| true).unwrap();
        assert!(path.exists());
        drop(lock);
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
    fn replaces_the_lock_of_a_process_that_reused_the_id() {
        // The id is alive, but it is another program than a helper.
        let path = lock_path("reused");
        fs::write(&path, "4242").unwrap();
        assert!(Lock::acquire(&path, &|_| false).is_ok());
    }

    #[test]
    fn replaces_a_lock_that_names_this_process() {
        // A helper that crashed, and whose id this process got.
        let path = lock_path("own");
        fs::write(&path, std::process::id().to_string()).unwrap();
        assert!(Lock::acquire(&path, &|_| true).is_ok());
    }

    #[test]
    fn knows_helpers_by_their_name() {
        // The test program is not called `kua-helper`, and nothing has this id.
        assert!(!is_helper(std::process::id()));
        assert!(!is_helper(u32::MAX));
    }

    #[test]
    fn replaces_a_lock_without_a_valid_owner() {
        let path = lock_path("garbage");
        fs::write(&path, "not a number").unwrap();
        assert!(Lock::acquire(&path, &|_| true).is_ok());
    }
}
