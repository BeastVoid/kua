//! Package manager backends for KUA.

mod apt;
mod apt_change;
mod apt_plan;
mod boot;
mod boot_menu;
mod command;
mod disk;
mod dnf;
mod dnf_change;
mod dnf_plan;
mod download;
mod facts;
mod grub;
mod grub_saved;
mod helper_client;
mod language;
mod limine;
mod pacman;
mod pacman_change;
mod systemd_boot;

pub use apt::AptBackend;
pub use apt_change::{AptChanger, DOWNLOADS};
pub use boot::Boot;
pub use boot_menu::can_update_menu;
pub use command::{CommandOutput, CommandRunner, SystemRunner};
pub use dnf::DnfBackend;
pub use dnf_change::DnfChanger;
pub use download::DownloadError;
pub use facts::{gather_facts, is_root};
pub use helper_client::{Canceller, HelperClient, Outcome};
pub use pacman::PacmanBackend;
pub use pacman_change::PacmanChanger;

use std::path::Path;

use kua_core::{Backend, Family};

/// The backend of a package manager, which runs its commands with `runner`. `None` if KUA cannot
/// use it, or its version, yet.
pub fn backend_for(family: Family, runner: SystemRunner) -> Option<Box<dyn Backend + Send + Sync>> {
    match family {
        Family::Apt => Some(Box::new(AptBackend::new(runner))),
        Family::Dnf if dnf::is_dnf5() => Some(Box::new(DnfBackend::for_system(runner))),
        Family::Dnf => None,
        Family::Pacman => Some(Box::new(PacmanBackend::new(runner, Path::new("/")))),
    }
}
