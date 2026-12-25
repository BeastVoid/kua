//! Gathering what the safety checks need.

use std::path::Path;

use kua_core::{Backend, BackendError, Facts};

use crate::disk::{boot_files, disk_space};
use crate::CommandRunner;

/// Reads the state of the system. Only the kernel list is required: if the
/// free space cannot be read, the checks warn about it.
pub fn gather_facts(
    backend: &dyn Backend,
    runner: &dyn CommandRunner,
    boot_dir: &Path,
    running_release: &str,
) -> Result<Facts, BackendError> {
    Ok(Facts {
        running_release: running_release.to_string(),
        installed: backend.installed()?,
        disk: disk_space(runner).ok(),
        boot_files: boot_files(boot_dir),
        // Asked for a kernel to install, when there is one.
        install_size: None,
        // Only known with GRUB.
        default_release: None,
    })
}

/// Whether the program runs as root.
pub fn is_root() -> bool {
    #[cfg(unix)]
    return rustix::process::geteuid().is_root();
    #[cfg(not(unix))]
    false
}
