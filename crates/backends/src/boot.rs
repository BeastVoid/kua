//! The choice of the kernel that starts, with the boot loader of the system.

use std::path::Path;

use kua_core::protocol::Action;
use kua_core::{boot_loader, BootLoader, Family, Kernel, Problem};

use crate::grub::Grub;
use crate::limine::Limine;
use crate::systemd_boot::SystemdBoot;
use crate::{CommandRunner, SystemRunner};

#[derive(Debug, Clone)]
pub enum Boot<R = SystemRunner> {
    /// Also for the boot loaders that are not supported, as it says that it is not used.
    Grub(Grub<R>),
    SystemdBoot(SystemdBoot<R>),
    Limine(Limine<R>),
}

impl<R: CommandRunner> Boot<R> {
    pub fn new(runner: R, root: &Path, family: Family) -> Self {
        match boot_loader(root) {
            Some(BootLoader::SystemdBoot) => {
                Self::SystemdBoot(SystemdBoot::new(runner, root, family))
            }
            Some(BootLoader::Limine) => Self::Limine(Limine::new(runner, root, family)),
            _ => Self::Grub(Grub::new(runner, root, family)),
        }
    }

    /// Whether KUA can choose what starts on this system. Needs no root.
    pub fn is_used(&self) -> bool {
        match self {
            Self::Grub(grub) => grub.is_used(),
            Self::SystemdBoot(systemd) => systemd.is_used(),
            Self::Limine(limine) => limine.is_used(),
        }
    }

    /// Whether the kernel of `package` was chosen to start by default. Needs no root.
    pub fn is_default(&self, package: &str) -> bool {
        match self {
            Self::Grub(grub) => grub.is_default(package),
            Self::SystemdBoot(systemd) => systemd.is_default(package),
            Self::Limine(limine) => limine.is_default(package),
        }
    }

    /// Whether [`Self::always_newest`] has something to undo. Needs no root.
    pub fn has_choice(&self) -> bool {
        match self {
            Self::Grub(grub) => grub.has_choice(),
            Self::SystemdBoot(systemd) => systemd.has_choice(),
            Self::Limine(limine) => limine.has_choice(),
        }
    }

    /// Why `action` would not work, if it is about what starts.
    pub fn refusal(&self, action: Action, kernel: &Kernel, as_root: bool) -> Option<Problem> {
        match self {
            Self::Grub(grub) => grub.refusal(action, kernel, as_root),
            Self::SystemdBoot(systemd) => systemd.refusal(action, kernel, as_root),
            Self::Limine(limine) => limine.refusal(action, kernel, as_root),
        }
    }

    pub fn set_default(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        match self {
            Self::Grub(grub) => grub.set_default(kernel, progress),
            Self::SystemdBoot(systemd) => systemd.start(kernel, false),
            Self::Limine(limine) => limine.set_default(kernel),
        }
    }

    pub fn start_once(&self, kernel: &Kernel) -> Result<(), String> {
        match self {
            Self::Grub(grub) => grub.start_once(kernel),
            Self::SystemdBoot(systemd) => systemd.start(kernel, true),
            Self::Limine(limine) => limine.start_once(kernel),
        }
    }

    pub fn always_newest(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        match self {
            Self::Grub(grub) => grub.always_newest(progress),
            Self::SystemdBoot(systemd) => systemd.always_newest(),
            Self::Limine(limine) => limine.always_newest(),
        }
    }

    /// Cleans up after `kernel` was removed.
    pub fn forget(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        match self {
            Self::Grub(grub) => grub.forget(kernel),
            Self::SystemdBoot(systemd) => systemd.forget(progress),
            Self::Limine(limine) => limine.forget(),
        }
    }

    /// A warning if the menu is not right after `action`. Only known with systemd-boot. With `pacman`, the
    /// changer checks the others.
    pub fn warning(&self, action: Action, kernel: &Kernel) -> Option<Problem> {
        match self {
            Self::Grub(_) | Self::Limine(_) => None,
            Self::SystemdBoot(systemd) => systemd.warning(action, kernel),
        }
    }
}
