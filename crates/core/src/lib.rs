//! Core logic for KUA (Kernel Upgrade App).

mod backend;
mod detect;
mod loader;
mod os_release;
pub mod protocol;
mod safety;
mod version;

pub use backend::{Backend, BackendError, InstallPlan, InstallSize, Kernel};
pub use detect::{detect, Family, System, Unsupported};
pub use loader::{boot_loader, limine_files, BootLoader, BOOT_PLACES, LOADER_INFO};
pub use os_release::OsRelease;
pub use safety::{
    check, Area, AreaSpace, BootFile, DiskSpace, Facts, Mount, Operation, Problem, Report,
};
pub use version::KernelVersion;
