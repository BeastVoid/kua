//! Only one change runs at a time.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

/// Whoever can read a file can lock it too, and would stop every change.
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;

/// Takes the lock, or returns `None` if another helper has it. It is held for as long as
/// the file is open, so the system releases it even if the helper crashes.
///
/// The file is never deleted: another helper could have it open, and lock a file that
/// nobody else sees.
pub fn acquire(path: &Path) -> std::io::Result<Option<File>> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, FILE_MODE);
    let file = options.open(path)?;
    // One that an older version made.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(FILE_MODE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_change_at_a_time() {
        let path = std::env::temp_dir().join(format!("kua-lock-{}", std::process::id()));
        // A file that is left over does not count.
        std::fs::write(&path, "4242").unwrap();

        let first = acquire(&path).unwrap();
        assert!(first.is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(acquire(&path).unwrap().is_none());
        drop(first);
        assert!(acquire(&path).unwrap().is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_lock_that_cannot_be_opened_is_an_error() {
        assert!(acquire(Path::new("/nonexistent/kua/helper.lock")).is_err());
    }
}
