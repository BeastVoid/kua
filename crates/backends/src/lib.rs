//! Package manager backends for KUA.

mod apt;
mod apt_change;
mod apt_plan;
mod command;
mod disk;
mod facts;
mod grub;
mod helper_client;

pub use apt::AptBackend;
pub use apt_change::AptChanger;
pub use command::{CommandOutput, CommandRunner, SystemRunner};
pub use facts::{gather_facts, is_root};
pub use grub::Grub;
pub use helper_client::{HelperClient, Outcome};
