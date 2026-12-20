//! Package manager backends for KUA.

mod apt;
mod command;
mod disk;
mod facts;

pub use apt::AptBackend;
pub use command::{CommandOutput, CommandRunner, SystemRunner};
pub use disk::{boot_files, disk_space};
pub use facts::gather_facts;
