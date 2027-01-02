//! Which kernel systemd-boot starts.
//!
//! Each kernel has an entry: a file with settings, or a unified image. `bootctl` saves the id of
//! the chosen one in a variable of UEFI, which everyone can read. If that entry is gone, the
//! settings of systemd-boot count again, which normally start the newest kernel.
//!
//! Pop!_OS is different. Its `kernelstub` copies only the two newest kernels, always to the same
//! two entries, so an entry is another kernel after each installation.

use std::fs;
use std::path::{Path, PathBuf};

use kua_core::protocol::Action;
use kua_core::{Family, Kernel, Problem, BOOT_PLACES};

use crate::boot_menu::{images_in, is_image_of};
use crate::grub::is_plain;
use crate::pacman::on_disk;
use crate::{apt, dnf, CommandRunner, SystemRunner};

// Absolute paths, so that `PATH` cannot replace the programs.
pub(crate) const BOOTCTL: &str = "/usr/bin/bootctl";
const KERNELSTUB: &str = "/usr/bin/kernelstub";

/// A variable of systemd-boot, and the command of `bootctl` that changes it.
pub(crate) type Choice = (&'static str, &'static str);
const DEFAULT: Choice = ("LoaderEntryDefault", "set-default");
pub(crate) const ONCE: Choice = ("LoaderEntryOneShot", "set-oneshot");

/// An entry of the menu.
pub(crate) struct Entry {
    id: String,
    /// The image of its kernel, as the entry has it.
    pub image: String,
    /// The same image, as a file of this system.
    file: PathBuf,
}

/// The entries of this system. There are none if only root can read them.
pub(crate) fn entries(root: &Path) -> Vec<Entry> {
    let machine = fs::read_to_string(root.join("etc/machine-id")).unwrap_or_default();
    let mut found = Vec::new();
    for place in BOOT_PLACES.map(|place| root.join(place)) {
        for (name, file) in files_in(&place.join("loader/entries"), ".conf") {
            let Ok(text) = fs::read_to_string(file) else {
                continue;
            };
            // Another system on the same disk can have the same kernel.
            let owner = text.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next()? == "machine-id").then(|| words.next())?
            });
            if owner.is_some_and(|id| !machine.is_empty() && id != machine.trim()) {
                continue;
            }
            if let Some(image) = images_in(&text).into_iter().next() {
                found.push(Entry {
                    id: format!("{name}.conf"),
                    file: place.join(image.trim_start_matches('/')),
                    image,
                });
            }
        }
        for (name, file) in files_in(&place.join("EFI/Linux"), ".efi") {
            let id = format!("{name}.efi");
            found.push(Entry {
                image: id.clone(),
                id,
                file,
            });
        }
    }
    found
}

/// The files with this ending, and their names without it.
fn files_in(folder: &Path, ending: &str) -> Vec<(String, PathBuf)> {
    let Ok(files) = fs::read_dir(folder) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let name = without_tries(name.strip_suffix(ending)?);
            Some((name.to_string(), file.path()))
        })
        .collect()
}

/// The id has no numbers of tries, such as `+3` or `+2-1`, which systemd-boot counts in the name.
fn without_tries(name: &str) -> &str {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    match name.rsplit_once('+') {
        Some((id, tries)) if tries.splitn(2, '-').all(is_number) => id,
        _ => name,
    }
}

#[derive(Debug, Clone)]
pub struct SystemdBoot<R = SystemRunner> {
    runner: R,
    /// Where the system starts, `/` except in tests.
    root: PathBuf,
    family: Family,
}

impl<R: CommandRunner> SystemdBoot<R> {
    pub(crate) fn new(runner: R, root: &Path, family: Family) -> Self {
        Self {
            runner,
            root: root.to_path_buf(),
            family,
        }
    }

    pub(crate) fn is_used(&self) -> bool {
        self.path(BOOTCTL).exists()
    }

    fn has_kernelstub(&self) -> bool {
        self.path(KERNELSTUB).exists()
    }

    /// Whether the kernel of `package` starts by default because someone chose it. Needs no root.
    pub(crate) fn is_default(&self, package: &str) -> bool {
        let Some(id) = self.chosen(DEFAULT) else {
            return false;
        };
        if self.has_kernelstub() {
            return false;
        }
        let entries = entries(&self.root);
        if entries.is_empty() {
            // Only root can read them, but the id often has the name too.
            let name = id.trim_end_matches(".conf");
            return self.names(package).iter().any(|n| is_image_of(name, n));
        }
        entries
            .iter()
            .any(|entry| entry.id.eq_ignore_ascii_case(&id) && self.starts(entry, package))
    }

    pub(crate) fn has_choice(&self) -> bool {
        [DEFAULT, ONCE]
            .iter()
            .any(|choice| self.chosen(*choice).is_some())
    }

    /// Why `action` would not work. The entries are only checked as root, as others may not
    /// read all of them.
    pub(crate) fn refusal(
        &self,
        action: Action,
        kernel: &Kernel,
        as_root: bool,
    ) -> Option<Problem> {
        match action {
            Action::SetDefault | Action::StartOnce if !self.is_used() => {
                Some(Problem::NotInBootMenu)
            }
            Action::SetDefault if self.has_kernelstub() => Some(Problem::OnlyOnce),
            Action::SetDefault | Action::StartOnce if as_root => self
                .entry_id(&kernel.package)
                .is_none()
                .then_some(Problem::NotInBootMenu),
            _ => None,
        }
    }

    /// Makes systemd-boot start `kernel`, always or `once`.
    pub(crate) fn start(&self, kernel: &Kernel, once: bool) -> Result<(), String> {
        let id = self
            .entry_id(&kernel.package)
            .ok_or("the kernel is not in the menu of systemd-boot")?;
        self.choose(if once { ONCE } else { DEFAULT }, &id)
    }

    /// Forgets both choices, so that the settings of systemd-boot count again.
    pub(crate) fn always_newest(&self) -> Result<(), String> {
        self.choose(DEFAULT, "")?;
        self.choose(ONCE, "")
    }

    /// Cleans up after a kernel was removed.
    pub(crate) fn forget(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        if self.has_kernelstub() {
            // Nothing else does it, and the menu would go on starting the removed kernel.
            let args = ["--verbose", "--preserve-live-mode"];
            match self.runner.run_streaming(KERNELSTUB, &args, progress) {
                Ok(true) => {}
                Ok(false) => return Err("kernelstub failed".to_string()),
                Err(error) => return Err(error.to_string()),
            }
            // It can be another kernel now.
            return self.choose(ONCE, "");
        }
        let Some(id) = self.chosen(ONCE) else {
            return Ok(());
        };
        let entries = entries(&self.root);
        if entries.iter().any(|e| e.id.eq_ignore_ascii_case(&id)) {
            return Ok(());
        }
        self.choose(ONCE, "")
    }

    /// A warning if the menu lacks a kernel that was installed, or still starts one that was
    /// removed. Nothing is said if it cannot be known.
    pub(crate) fn warning(&self, action: Action, kernel: &Kernel) -> Option<Problem> {
        let entries = entries(&self.root);
        if entries.is_empty() {
            return None;
        }
        let in_menu = entries.iter().any(|e| self.starts(e, &kernel.package));
        match action {
            Action::Install => (!in_menu).then_some(Problem::NotInBootMenu),
            Action::Remove => {
                let is_old = |entry: &Entry| {
                    entry.id.ends_with("-current.conf") && !self.is_installed(&entry.file)
                };
                let is_left = in_menu || (self.has_kernelstub() && entries.iter().any(is_old));
                is_left.then_some(Problem::StillInBootMenu)
            }
            _ => None,
        }
    }

    fn choose(&self, choice: Choice, id: &str) -> Result<(), String> {
        choose(&self.runner, &self.root, choice, id)
    }

    fn chosen(&self, choice: Choice) -> Option<String> {
        chosen(&self.root, choice)
    }

    /// The id of the normal entry of a kernel. Some distros add another one, with an initramfs
    /// that has every driver.
    fn entry_id(&self, package: &str) -> Option<String> {
        entries(&self.root)
            .into_iter()
            .filter(|entry| is_plain(&entry.id) && !entry.id.starts_with('-'))
            .filter(|entry| self.starts(entry, package))
            .map(|entry| entry.id)
            .min_by_key(|id| (id.contains("fallback"), id.len(), id.clone()))
    }

    fn starts(&self, entry: &Entry, package: &str) -> bool {
        self.names(package).iter().any(|name| {
            is_image_of(&entry.image, name)
                || (self.has_kernelstub()
                    && is_same(&entry.file, &self.path(&format!("/boot/vmlinuz-{name}"))))
        })
    }

    /// Whether a copy in the menu is of a kernel that is still in `/boot`.
    fn is_installed(&self, copy: &Path) -> bool {
        let Ok(files) = fs::read_dir(self.path("/boot")) else {
            return true;
        };
        files
            .flatten()
            .filter(|file| file.file_name().to_string_lossy().starts_with("vmlinuz-"))
            .any(|file| is_same(copy, &file.path()))
    }

    fn names(&self, package: &str) -> Vec<String> {
        kernel_names(&self.root, self.family, package)
    }

    fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }
}

/// Saves an id in a variable of the Boot Loader Interface, or forgets it if it is empty. Limine
/// reads them too. `bootctl` takes every text, and can also end well without a change, so the
/// result is checked.
pub(crate) fn choose(
    runner: &impl CommandRunner,
    root: &Path,
    choice: Choice,
    id: &str,
) -> Result<(), String> {
    if id.is_empty() && chosen(root, choice).is_none() {
        return Ok(());
    }
    match runner.run(BOOTCTL, &[choice.1, id]) {
        Ok(output) if output.success => {}
        Ok(output) => return Err(format!("bootctl failed: {}", output.stderr.trim())),
        Err(error) => return Err(error.to_string()),
    }
    if chosen(root, choice).unwrap_or_default() == id {
        Ok(())
    } else {
        Err("the boot loader did not save the choice".to_string())
    }
}

/// The id that one of the variables has, if it is not empty. Everyone can read them.
pub(crate) fn chosen(root: &Path, choice: Choice) -> Option<String> {
    let file = format!(
        "sys/firmware/efi/efivars/{}-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f",
        choice.0
    );
    let bytes = fs::read(root.join(file)).ok()?;
    // Four bytes with flags, and then two for each letter.
    let letters: Vec<u16> = bytes
        .get(4..)?
        .as_chunks()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|letter| *letter != 0)
        .collect();
    (!letters.is_empty()).then(|| String::from_utf16_lossy(&letters))
}

/// What a menu entry can call a kernel: its release, or on Arch also its package.
pub(crate) fn kernel_names(root: &Path, family: Family, package: &str) -> Vec<String> {
    match family {
        Family::Apt => apt::release_of(package)
            .map(String::from)
            .into_iter()
            .collect(),
        Family::Dnf => dnf::release_of(package).into_iter().collect(),
        Family::Pacman => on_disk(root)
            .into_iter()
            .filter(|(_, name)| name == package)
            .map(|(release, _)| release)
            .chain([package.to_string()])
            .collect(),
    }
}

/// Whether both files can be read and have the same content.
fn is_same(one: &Path, other: &Path) -> bool {
    let size = |file| fs::metadata(file).map(|data| data.len()).ok();
    size(one).is_some()
        && size(one) == size(other)
        && matches!((fs::read(one), fs::read(other)), (Ok(one), Ok(other)) if one == other)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use kua_core::{BackendError, KernelVersion};

    use crate::pacman::tests::FakeRoot;
    use crate::CommandOutput;

    use super::*;

    const OLD: &str = "7.2.15-76070215-generic";
    const MIDDLE: &str = "7.3.0-23-generic";
    const NEW: &str = "7.3.9-76070309-generic";

    /// A system in a folder, which answers the commands too.
    struct FakeSystem {
        root: FakeRoot,
        calls: RefCell<Vec<String>>,
        /// `bootctl` ends well and changes nothing.
        ignores: Cell<bool>,
    }

    impl FakeSystem {
        fn new(name: &str, kernels: &[(&str, &str)], files: &[(&str, &str)]) -> Self {
            let root = FakeRoot::new(&format!("systemd-{name}"), kernels);
            root.write("usr/bin/bootctl", "");
            for (file, text) in files {
                root.write(file, text);
            }
            Self {
                root,
                calls: RefCell::default(),
                ignores: Cell::new(false),
            }
        }

        /// Pop!_OS with these kernels in `/boot`, and the menu for the first two.
        fn pop(name: &str, kernels: &[&str]) -> Self {
            let system = Self::new(name, &[], &[("usr/bin/kernelstub", "")]);
            for kernel in kernels {
                system
                    .root
                    .write(&format!("boot/vmlinuz-{kernel}"), &image(kernel));
            }
            system.write_pop_menu(kernels);
            system
        }

        fn write_pop_menu(&self, kernels: &[&str]) {
            for (kernel, (entry, file)) in kernels
                .iter()
                .zip([("current", "vmlinuz"), ("oldkern", "vmlinuz-previous")])
            {
                let path = format!("EFI/Pop_OS-7507944c/{file}.efi");
                self.root.write(&format!("boot/efi/{path}"), &image(kernel));
                self.root.write(
                    &format!("boot/efi/loader/entries/Pop_OS-{entry}.conf"),
                    &format!("title Pop!_OS\nlinux /{path}\noptions quiet\n"),
                );
            }
        }

        fn boot(&self, family: Family) -> SystemdBoot<&Self> {
            SystemdBoot::new(self, &self.root.0, family)
        }
    }

    /// All of the same size.
    fn image(kernel: &str) -> String {
        format!("{kernel:>40}")
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            self.calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            match (program, args) {
                (BOOTCTL, [command, id]) if !self.ignores.get() => {
                    let choice = [DEFAULT, ONCE].into_iter().find(|c| c.1 == *command);
                    let file = format!(
                        "sys/firmware/efi/efivars/{}-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f",
                        choice.unwrap().0
                    );
                    if id.is_empty() {
                        fs::remove_file(self.root.0.join(file)).unwrap();
                    } else {
                        let wide: String = id.chars().flat_map(|c| [c, '\0']).collect();
                        self.root.write(&file, &format!("\u{7}\0\0\0{wide}\0\0"));
                    }
                }
                // Takes the two newest ones in `/boot`.
                (KERNELSTUB, _) => {
                    let boot = self.root.0.join("boot");
                    let mut left = [NEW, MIDDLE, OLD].to_vec();
                    left.retain(|kernel| boot.join(format!("vmlinuz-{kernel}")).exists());
                    self.write_pop_menu(&left);
                }
                _ => {}
            }
            Ok(CommandOutput {
                success: true,
                ..CommandOutput::default()
            })
        }
    }

    fn kernel(package: &str) -> Kernel {
        Kernel {
            package: package.to_string(),
            version: KernelVersion::parse("7.3.9").unwrap(),
        }
    }

    fn image_package(release: &str) -> Kernel {
        kernel(&format!("linux-image-{release}"))
    }

    #[test]
    fn chooses_the_entry_of_a_kernel() {
        let system = FakeSystem::new(
            "choose",
            &[],
            &[
                ("etc/machine-id", "0a1b\n"),
                (
                    "boot/efi/loader/entries/0a1b-7.3.0-23-generic+3-0.conf",
                    "title Ubuntu\nmachine-id 0a1b\nlinux /0a1b/7.3.0-23-generic/linux\n",
                ),
                (
                    "boot/efi/loader/entries/0a1b-7.3.9-76070309-generic.conf",
                    "title Ubuntu\nmachine-id 0a1b\nlinux /0a1b/7.3.9-76070309-generic/linux\n",
                ),
                // Another system has this one.
                (
                    "boot/efi/loader/entries/ffff-7.2.15-76070215-generic.conf",
                    "title Debian\nmachine-id ffff\nlinux /ffff/7.2.15-76070215-generic/linux\n",
                ),
            ],
        );
        let boot = system.boot(Family::Apt);
        let [old, middle, new] = [OLD, MIDDLE, NEW].map(image_package);
        assert!(boot.is_used() && !boot.has_choice());
        assert_eq!(boot.refusal(Action::SetDefault, &middle, true), None);
        for action in [Action::SetDefault, Action::StartOnce] {
            let refusal = boot.refusal(action, &old, true);
            assert_eq!(refusal, Some(Problem::NotInBootMenu));
        }

        assert_eq!(boot.start(&middle, false), Ok(()));
        assert!(boot.is_default(&middle.package) && !boot.is_default(&new.package));
        assert_eq!(boot.start(&new, true), Ok(()));
        assert!(boot.start(&old, true).is_err());
        assert_eq!(
            *system.calls.borrow(),
            [
                "/usr/bin/bootctl set-default 0a1b-7.3.0-23-generic.conf",
                "/usr/bin/bootctl set-oneshot 0a1b-7.3.9-76070309-generic.conf",
            ]
        );

        // The kernel for the next start was removed.
        assert_eq!(boot.forget(&mut |_| {}), Ok(()));
        assert!(boot.chosen(ONCE).is_some());
        let entry = "boot/efi/loader/entries/0a1b-7.3.9-76070309-generic.conf";
        fs::remove_file(system.root.0.join(entry)).unwrap();
        assert_eq!(boot.forget(&mut |_| {}), Ok(()));
        assert_eq!(boot.chosen(ONCE), None);

        assert_eq!(boot.always_newest(), Ok(()));
        assert!(!boot.has_choice() && !boot.is_default(&middle.package));
        // `bootctl` did nothing.
        system.ignores.set(true);
        assert!(boot.start(&middle, false).is_err());
    }

    #[test]
    fn finds_the_kernels_of_arch() {
        let system = FakeSystem::new(
            "arch",
            &[
                ("7.3.11-arch1-2", "linux"),
                ("7.3.11-zen1-1-zen", "linux-zen"),
                ("6.18.71-2-lts", "linux-lts"),
            ],
            &[
                (
                    "boot/loader/entries/arch-fallback.conf",
                    "linux /vmlinuz-linux\n",
                ),
                (
                    "boot/loader/entries/arch-main.conf",
                    "linux /vmlinuz-linux\n",
                ),
                (
                    "boot/loader/entries/id-6.18.71-2-lts.conf",
                    "linux /id/6.18.71-2-lts/linux\n",
                ),
                ("boot/EFI/Linux/arch-linux-zen+2-1.efi", ""),
            ],
        );
        let boot = system.boot(Family::Pacman);
        for (package, id) in [
            ("linux", "arch-main.conf"),
            ("linux-lts", "id-6.18.71-2-lts.conf"),
            ("linux-zen", "arch-linux-zen.efi"),
        ] {
            assert_eq!(boot.entry_id(package).as_deref(), Some(id));
            assert_eq!(boot.start(&kernel(package), false), Ok(()));
            assert!(boot.is_default(package), "{package}");
        }
        assert!(!boot.is_default("linux"));

        // Without root, only the id is known.
        assert_eq!(boot.start(&kernel("linux-lts"), false), Ok(()));
        fs::remove_dir_all(system.root.0.join("boot")).unwrap();
        assert!(boot.is_default("linux-lts") && !boot.is_default("linux"));
    }

    #[test]
    fn knows_the_two_entries_of_pop() {
        let system = FakeSystem::pop("pop", &[NEW, OLD]);
        let boot = system.boot(Family::Apt);
        let [old, middle, new] = [OLD, MIDDLE, NEW].map(image_package);
        for as_root in [false, true] {
            let refusal = boot.refusal(Action::SetDefault, &old, as_root);
            assert_eq!(refusal, Some(Problem::OnlyOnce));
            assert_eq!(boot.refusal(Action::StartOnce, &old, as_root), None);
        }
        assert_eq!(boot.entry_id(&old.package).unwrap(), "Pop_OS-oldkern.conf");
        assert_eq!(boot.entry_id(&new.package).unwrap(), "Pop_OS-current.conf");
        assert_eq!(boot.warning(Action::Install, &old), None);

        // It is not one of the two newest.
        system
            .root
            .write("boot/vmlinuz-7.3.0-23-generic", &image(MIDDLE));
        let warning = boot.warning(Action::Install, &middle);
        assert_eq!(warning, Some(Problem::NotInBootMenu));
        let refusal = boot.refusal(Action::StartOnce, &middle, true);
        assert_eq!(refusal, Some(Problem::NotInBootMenu));

        // The newest one is removed, and the menu would still start it.
        assert_eq!(boot.start(&old, true), Ok(()));
        fs::remove_file(system.root.0.join(format!("boot/vmlinuz-{NEW}"))).unwrap();
        let warning = boot.warning(Action::Remove, &new);
        assert_eq!(warning, Some(Problem::StillInBootMenu));
        assert_eq!(boot.forget(&mut |_| {}), Ok(()));
        assert_eq!(boot.warning(Action::Remove, &new), None);
        assert_eq!(
            boot.entry_id(&middle.package).unwrap(),
            "Pop_OS-current.conf"
        );
        // That entry has another kernel now.
        assert!(!boot.has_choice());
    }

    #[test]
    fn only_numbers_are_tries() {
        for (name, id) in [
            ("a-7.3.0+3", "a-7.3.0"),
            ("a-7.3.0+2-1", "a-7.3.0"),
            ("a-7.3.0+deb13-amd64", "a-7.3.0+deb13-amd64"),
            ("a-7.3.0+debug", "a-7.3.0+debug"),
            ("a-7.3.0+", "a-7.3.0+"),
        ] {
            assert_eq!(without_tries(name), id);
        }
    }
}
