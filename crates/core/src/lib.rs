//! Core logic for KUA (Kernel Upgrade App).

mod backend;
mod detect;
mod os_release;
mod version;

pub use backend::{Backend, BackendError, Kernel};
pub use detect::{detect, Family, System, Unsupported};
pub use os_release::OsRelease;
pub use version::{KernelVersion, Stage};
