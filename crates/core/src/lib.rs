//! Core logic for KUA (Kernel Upgrade App).

mod detect;
mod os_release;

pub use detect::{detect, Family, System, Unsupported};
pub use os_release::OsRelease;
