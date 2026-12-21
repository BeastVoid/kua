//! Package manager backends for KUA.

mod apt;
mod apt_change;
mod apt_plan;
mod command;
mod disk;
mod facts;
mod helper_client;

pub use apt::AptBackend;
pub use apt_change::AptChanger;
pub use command::{CommandOutput, CommandRunner, SystemRunner};
pub use disk::{boot_files, disk_space};
pub use facts::gather_facts;
pub use helper_client::{HelperClient, Outcome};
