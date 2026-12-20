//! Package manager backends for KUA.

mod apt;
mod command;

pub use apt::AptBackend;
pub use command::{CommandOutput, CommandRunner, SystemRunner};
