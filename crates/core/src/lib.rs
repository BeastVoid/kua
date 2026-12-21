//! Core logic for KUA (Kernel Upgrade App).

mod backend;
mod detect;
mod os_release;
pub mod protocol;
mod safety;
mod version;

pub use backend::{Backend, BackendError, InstallSize, Kernel};
pub use detect::{detect, Family, System, Unsupported};
pub use os_release::OsRelease;
pub use safety::{
    boot_estimate, check, Area, AreaSpace, BootFile, DiskSpace, Facts, Mount, Operation, Problem,
    Report, BOOT_SPACE, MIN_BOOT_SPACE, ROOT_SPACE, TEMP_SPACE, USR_SPACE, VAR_SPACE,
};
pub use version::{KernelVersion, Stage};
