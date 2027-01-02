//! Which kernel GRUB starts.
//!
//! On Debian, Arch and derived distros the choice is a small file next to the settings of GRUB,
//! which the program that makes its menu reads after them. It has the whole id of the menu
//! entry. `GRUB_DEFAULT=saved` would need a second place, and every start from the menu can
//! change it if `GRUB_SAVEDEFAULT` is set. If the kernel is gone, GRUB starts the newest one.
//! Deleting the file gives back the settings that were there before.
//!
//! Fedora does use `saved`, and its menu is not made again, see [`crate::grub_saved`].

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use kua_core::protocol::Action;
use kua_core::{boot_loader, BootLoader, Family, Kernel, Problem};

use crate::boot_menu::update_menu;
use crate::language::{in_language, system_language, ENV};
use crate::pacman::on_disk;
use crate::{apt, dnf, CommandRunner, SystemRunner};

/// The names that the distros give to the parts of GRUB. Absolute paths, so that `PATH` cannot
/// replace the programs.
#[derive(Debug)]
pub(crate) struct Names {
    /// What changes the default: the program that makes the menu, or the one that saves it.
    pub change: &'static str,
    reboot: &'static str,
    editenv: &'static str,
    probe: &'static str,
    folder: &'static str,
    /// Where the kernels of the menu are. It can be seen without root.
    pub menu: &'static str,
    /// The file with the choice, and its permissions. Everyone can read it, as the window shows
    /// the default.
    pub setting: &'static str,
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
}

const DEBIAN: Names = Names {
    change: "/usr/sbin/update-grub",
    reboot: "/usr/sbin/grub-reboot",
    editenv: "/usr/bin/grub-editenv",
    probe: "/usr/sbin/grub-probe",
    folder: "/boot/grub",
    menu: "/boot/grub/grub.cfg",
    // Named to be read after the other files, as the last value counts.
    setting: "/etc/default/grub.d/zz-kua.cfg",
    mode: 0o644,
};
const ARCH: Names = Names {
    change: "/usr/bin/grub-mkconfig",
    reboot: "/usr/bin/grub-reboot",
    probe: "/usr/bin/grub-probe",
    ..DEBIAN
};
const FEDORA: Names = Names {
    change: "/usr/bin/grub2-set-default",
    reboot: "/usr/bin/grub2-reboot",
    editenv: "/usr/bin/grub2-editenv",
    probe: "/usr/bin/grub2-probe",
    folder: "/boot/grub2",
    menu: "/boot/loader/entries",
    // Runs after the one that saves each new kernel as the default, number 95.
    setting: "/etc/kernel/install.d/96-kua-default.install",
    mode: 0o755,
};
const FINDMNT: &str = "/usr/bin/findmnt";

/// The file systems that GRUB is known to write to, as `grub-probe` and `findmnt` call them.
const WRITABLE: [&str; 6] = ["ext2", "ext3", "ext4", "fat", "vfat", "xfs"];

#[derive(Debug, Clone)]
pub struct Grub<R = SystemRunner> {
    pub(crate) runner: R,
    /// Where the system starts, `/` except in tests.
    root: PathBuf,
    family: Family,
}

impl<R: CommandRunner> Grub<R> {
    pub fn new(runner: R, root: &Path, family: Family) -> Self {
        Self {
            runner,
            root: root.to_path_buf(),
            family,
        }
    }

    pub(crate) fn names(&self) -> &'static Names {
        match self.family {
            Family::Apt => &DEBIAN,
            Family::Dnf => &FEDORA,
            Family::Pacman => &ARCH,
        }
    }

    /// Whether GRUB starts this system, as far as can be known. Needs no root.
    pub fn is_used(&self) -> bool {
        let names = self.names();
        let files = [names.change, names.reboot, names.menu];
        boot_loader(&self.root) == Some(BootLoader::Grub)
            && files.iter().all(|file| self.path(file).exists())
    }

    /// Whether the user chose the kernel of `package` to start by default. Needs no root, as
    /// it comes from the file of KUA: only root can read the menu of GRUB. It is no when it is
    /// not sure that GRUB follows the choice.
    pub fn is_default(&self, package: &str) -> bool {
        let Some(id) = self.chosen_id() else {
            return false;
        };
        let Some(kernel) = self.kernel_in(&id) else {
            return false;
        };
        self.kernel_of(package).as_deref() == Some(kernel)
            && self.is_used()
            && self.has_files(kernel)
            && match self.family {
                Family::Dnf => self.is_saved(&id, kernel),
                Family::Apt | Family::Pacman => self.menu_has_choice() && !self.is_overridden(),
            }
    }

    /// Whether the menu is newer than the choice. Its time can be read without root.
    fn menu_has_choice(&self) -> bool {
        let changed = |path| fs::metadata(path).and_then(|data| data.modified()).ok();
        let menu = changed(self.path(self.names().menu));
        menu.is_some() && menu >= changed(self.setting())
    }

    /// Whether [`Self::always_newest`] has something to undo. Needs no root. It is yes if only
    /// root can know it.
    pub fn has_choice(&self) -> bool {
        self.setting().exists() || self.next_entry().is_some() || self.environment().is_none()
    }

    /// Why `action` would not work, if it is about the default kernel. With `as_root`
    /// everything can be read, so what cannot be found out is a reason too.
    pub fn refusal(&self, action: Action, kernel: &Kernel, as_root: bool) -> Option<Problem> {
        match action {
            Action::Install | Action::Remove | Action::UpdateMenu => return None,
            _ if !self.is_used() => return Some(Problem::NotInBootMenu),
            _ if self.is_managed(action) => return Some(Problem::BootManaged),
            Action::AlwaysNewest => return None,
            Action::SetDefault | Action::StartOnce => {}
        }
        if !self.has_files(&self.kernel_of(&kernel.package)?) {
            return Some(Problem::NotInBootMenu);
        }
        let once = action == Action::StartOnce;
        if once && self.would_stay(as_root) {
            return Some(Problem::OnceWouldStay);
        }
        let config = match fs::read_to_string(self.config()) {
            Ok(config) => config,
            // Asked again as root.
            Err(error) if error.kind() == ErrorKind::PermissionDenied && !as_root => return None,
            Err(_) => return Some(Problem::NotInBootMenu),
        };
        if self.entry_id(&config, kernel).is_none() {
            return Some(Problem::NotInBootMenu);
        }
        // The menu itself forgets the choice, before it starts the kernel.
        (once && !config.contains("save_env next_entry")).then_some(Problem::OnceWouldStay)
    }

    /// Makes GRUB start `kernel` from now on. `progress` gets what its programs print.
    pub fn set_default(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let id = self.menu_id(kernel)?;
        if self.family == Family::Dnf {
            return self.save_default(&id, progress);
        }
        let update = match self.family {
            Family::Pacman => "sudo grub-mkconfig -o /boot/grub/grub.cfg",
            _ => "sudo update-grub",
        };
        let text = format!(
            "# Written by KUA: the kernel that starts by default.\n\
             # To undo it, delete this file and run: {update}\n\
             GRUB_DEFAULT='{id}'\n"
        );
        self.change_setting(Some(text.as_bytes()), progress, &|config| {
            // The new menu can be another one, for example without the kernel.
            default_of(config) == Some(&id) && self.entry_id(config, kernel).as_ref() == Some(&id)
        })
    }

    /// Makes GRUB start `kernel` on the next start only.
    pub fn start_once(&self, kernel: &Kernel) -> Result<(), String> {
        let id = self.menu_id(kernel)?;
        self.run(self.names().reboot, &[&id])?;
        if self.next_entry().as_ref() == Some(&id) {
            Ok(())
        } else {
            Err("GRUB did not save the kernel".to_string())
        }
    }

    /// Forgets what the user chose, so that the settings of the system count again.
    pub fn always_newest(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        if self.family == Family::Dnf {
            self.save_newest(progress)?;
        } else if self.setting().exists() {
            let old = self.chosen_id();
            self.change_setting(None, progress, &|config| {
                default_of(config).is_some_and(|now| Some(now) != old.as_deref())
            })?;
        }
        self.forget_next()
    }

    /// Forgets the kernel for the next start if it is this one, which was removed. GRUB
    /// would start the newest one instead of the default.
    pub fn forget(&self, kernel: &Kernel) -> Result<(), String> {
        let next = self.next_entry();
        let next = next.as_deref().and_then(|id| self.kernel_in(id));
        if next.is_some() && next == self.kernel_of(&kernel.package).as_deref() {
            self.forget_next()?;
        }
        Ok(())
    }

    fn forget_next(&self) -> Result<(), String> {
        if self.next_entry().is_none() {
            return Ok(());
        }
        let file = self.environment_file();
        self.run(
            self.names().editenv,
            &[&file.to_string_lossy(), "unset", "next_entry"],
        )
    }

    /// Replaces or deletes the file of KUA, and updates the menu. If that fails, or
    /// `is_right` does not accept the new menu, everything is put back.
    fn change_setting(
        &self,
        text: Option<&[u8]>,
        progress: &mut dyn FnMut(&str),
        is_right: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        let before = self.read_setting()?;
        self.write_setting(text)?;
        let result = self.update(progress).and_then(|()| {
            // It can end well with a menu that has no kernels.
            match fs::read_to_string(self.config()) {
                Ok(config) if is_right(&config) => Ok(()),
                Ok(_) => Err("the new menu of GRUB is not the expected one".to_string()),
                Err(error) => Err(format!("could not read the menu of GRUB: {error}")),
            }
        });
        result.map_err(|reason| {
            let restored = self
                .write_setting(before.as_deref())
                .and_then(|()| self.update(progress));
            match restored {
                Ok(()) => format!("{reason}, so the old setting is back"),
                Err(error) => format!("{reason}, and going back failed too: {error}"),
            }
        })
    }

    pub(crate) fn read_setting(&self) -> Result<Option<Vec<u8>>, String> {
        let path = self.setting();
        match fs::read(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("could not read {}: {error}", path.display())),
        }
    }

    /// The new file takes the place of the old one in one step, so there is never half a file.
    pub(crate) fn write_setting(&self, text: Option<&[u8]>) -> Result<(), String> {
        let path = self.setting();
        // With another ending, so that nothing ever reads it.
        let new = path.with_extension("new");
        let write = |text: &[u8]| {
            // Arch has no folder for them until someone makes it.
            fs::create_dir_all(path.parent().unwrap_or(&self.root))?;
            let mut file = fs::File::create(&new)?;
            #[cfg(unix)]
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(
                self.names().mode,
            ))?;
            file.write_all(text)?;
            file.sync_all()?;
            fs::rename(&new, &path)
        };
        let result = match text {
            Some(text) => write(text),
            None => match fs::remove_file(&path) {
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                result => result,
            },
        };
        result.map_err(|error| {
            let _ = fs::remove_file(&new);
            format!("could not change {}: {error}", path.display())
        })
    }

    fn update(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        if self.family == Family::Pacman {
            let packages: Vec<String> = on_disk(&self.root).into_iter().map(|(_, p)| p).collect();
            return update_menu(&self.runner, &self.root, &packages, progress);
        }
        let language = system_language(&self.root);
        let args = in_language(&language, self.names().change, &[]);
        match self.runner.run_streaming(ENV, &args, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err("update-grub failed".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub(crate) fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        match self.runner.run(program, args) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(format!("{program} failed: {}", output.stderr.trim())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Whether GRUB cannot forget the kernel for the next start, and would start it for
    /// ever. `grub-reboot` only warns about some of these cases.
    fn would_stay(&self, as_root: bool) -> bool {
        let Names { probe, folder, .. } = *self.names();
        let ask = |program: &str, args: &[&str]| match self.runner.run(program, args) {
            Ok(output) if output.success => Some(output.stdout),
            _ => None,
        };
        let writable = |name: &str| WRITABLE.contains(&name.trim());
        if !as_root {
            let name = ask(FINDMNT, &["-n", "-o", "FSTYPE", "-T", folder]);
            return name.is_some_and(|name| !writable(&name));
        }
        // LVM, RAID and encryption are layers below the file system.
        let layers = ask(probe, &["--target=abstraction", folder]);
        let name = ask(probe, &["--target=fs", folder]);
        !(layers.is_some_and(|layers| layers.trim().is_empty())
            && name.is_some_and(|name| writable(&name)))
    }

    fn menu_id(&self, kernel: &Kernel) -> Result<String, String> {
        let config = fs::read_to_string(self.config())
            .map_err(|error| format!("could not read the menu of GRUB: {error}"))?;
        self.entry_id(&config, kernel)
            .ok_or_else(|| "the kernel is not in the menu of GRUB".to_string())
    }

    fn entry_id(&self, config: &str, kernel: &Kernel) -> Option<String> {
        let name = self.kernel_of(&kernel.package)?;
        match self.family {
            Family::Dnf => self.saved_id(config, &name),
            Family::Apt | Family::Pacman => entry_id(config, &name),
        }
    }

    /// What the menu and the files in `/boot` call a kernel: its release, or its package on
    /// Arch.
    fn kernel_of(&self, package: &str) -> Option<String> {
        match self.family {
            Family::Apt => apt::release_of(package).map(String::from),
            Family::Dnf => dnf::release_of(package),
            Family::Pacman => Some(package.to_string()),
        }
    }

    /// The kernel in the id of a menu entry, as [`Self::kernel_of`] gives it.
    pub(crate) fn kernel_in<'a>(&self, id: &'a str) -> Option<&'a str> {
        if self.family == Family::Dnf {
            // After the id of the machine.
            return id.split_once('-').map(|(_, release)| release);
        }
        let entry = id.rsplit('>').next()?;
        let (kernel, _) = entry.strip_prefix("gnulinux-")?.split_once("-advanced-")?;
        Some(kernel)
    }

    /// The id in the file of KUA.
    fn chosen_id(&self) -> Option<String> {
        let text = fs::read_to_string(self.setting()).ok()?;
        text.lines().find_map(|line| {
            let id = line.strip_prefix("GRUB_DEFAULT='")?.strip_suffix('\'')?;
            Some(id.to_string())
        })
    }

    /// The menu entry for the next start only, if there is one.
    fn next_entry(&self) -> Option<String> {
        self.variable("next_entry")
    }

    /// What GRUB keeps between starts. `None` if only root can read it.
    pub(crate) fn environment(&self) -> Option<String> {
        match fs::read_to_string(self.environment_file()) {
            Err(error) if error.kind() == ErrorKind::PermissionDenied => None,
            text => Some(text.unwrap_or_default()),
        }
    }

    /// One of its values, if it is not empty.
    pub(crate) fn variable(&self, name: &str) -> Option<String> {
        let text = self.environment()?;
        let value = text
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))?;
        (!value.is_empty()).then(|| value.to_string())
    }

    /// Whether a file that is read after the one of KUA sets another default, or could.
    fn is_overridden(&self) -> bool {
        let setting = self.setting();
        let Some(Ok(files)) = setting.parent().map(fs::read_dir) else {
            return true;
        };
        files.flatten().any(|file| {
            let path = file.path();
            path.extension().is_some_and(|end| end == "cfg")
                && path > setting
                && fs::read_to_string(path).map_or(true, |text| {
                    text.lines().any(|line| {
                        !line.trim_start().starts_with('#') && line.contains("GRUB_DEFAULT=")
                    })
                })
        })
    }

    fn has_files(&self, kernel: &str) -> bool {
        self.path(&format!("/boot/vmlinuz-{kernel}")).exists()
    }

    fn setting(&self) -> PathBuf {
        self.path(self.names().setting)
    }

    fn config(&self) -> PathBuf {
        self.path(self.names().folder).join("grub.cfg")
    }

    fn environment_file(&self) -> PathBuf {
        self.path(self.names().folder).join("grubenv")
    }

    pub(crate) fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }
}

/// The id of the normal menu entry of a kernel, after the ids of the submenus it is in, as
/// GRUB takes it. `None` if the text is not understood.
///
/// The lines are written by `/etc/grub.d/10_linux`: `menuentry 'title' ... $menuentry_id_option
/// 'gnulinux-<kernel>-advanced-<disk>' {`. Entries of other systems and for recovery have
/// other ids.
fn entry_id(config: &str, kernel: &str) -> Option<String> {
    let start = format!("gnulinux-{kernel}-advanced-");
    // The ids of the blocks around a line. A function has none.
    let mut blocks: Vec<Option<&str>> = Vec::new();
    let mut found = None;
    for line in config.lines().map(str::trim) {
        if line == "}" {
            blocks.pop()?;
        }
        if !line.ends_with('{') || line.starts_with('#') {
            continue;
        }
        let is_entry = line.starts_with("menuentry ");
        let id = (is_entry || line.starts_with("submenu "))
            .then(|| {
                line.split_once("$menuentry_id_option '")?
                    .1
                    .split_once('\'')
            })
            .flatten()
            .map(|(id, _)| id);
        blocks.push(id);
        // GRUB takes the first one too.
        if found.is_none() && is_entry && id.is_some_and(|id| id.starts_with(&start)) {
            found = Some(blocks.iter().copied().collect::<Option<Vec<&str>>>()?);
        }
    }
    let ids = found.filter(|_| blocks.is_empty())?;
    // `>` separates the ids.
    ids.iter().all(|id| is_plain(id)).then(|| ids.join(">"))
}

/// Whether an id can go to a file that a shell reads.
pub(crate) fn is_plain(id: &str) -> bool {
    id.chars()
        .all(|c| c.is_ascii_alphanumeric() || ".+~_-:/".contains(c))
}

/// What the menu only starts sometimes: a kernel for one start, and what the updates of Nobara
/// use until they are confirmed.
const SOMETIMES: [&str; 3] = ["${next_entry}", "${nobara_fallback}", "${nobara_trial}"];

/// What the menu starts normally.
pub(crate) fn default_of(config: &str) -> Option<&str> {
    config
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("set default=\"")?
                .strip_suffix('"')
        })
        .rfind(|value| !SOMETIMES.contains(value))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::{BackendError, KernelVersion, LOADER_INFO};

    use crate::language::tests::real_command;
    use crate::CommandOutput;

    use super::*;

    // Written by the `grub-mkconfig` of Debian 13 and Ubuntu 26.10 for three kernels.
    const DEBIAN: &str = include_str!("../testdata/grub-debian.cfg");
    const UBUNTU: &str = include_str!("../testdata/grub-ubuntu-fixed.cfg");
    const NO_SUBMENU: &str = include_str!("../testdata/grub-no-submenu.cfg");
    const MENU: &str = "/boot/grub/grub.cfg";
    const SAVED: &str = "/boot/grub/grubenv";
    const DISK: &str = "bf1cd840-c2ba-4e91-a3e0-487a779e3344";

    /// The kernel that is shown as the default.
    fn default_release(grub: &Grub<&FakeSystem>) -> Option<String> {
        ["7.3.0-1-generic", "7.3.0-9-generic", "7.3.0-11-generic"]
            .into_iter()
            .find(|release| grub.is_default(&kernel(release).package))
            .map(String::from)
    }

    fn kernel(release: &str) -> Kernel {
        Kernel {
            package: format!("linux-image-{release}"),
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    fn id(release: &str) -> String {
        format!("gnulinux-advanced-{DISK}>gnulinux-{release}-advanced-{DISK}")
    }

    #[test]
    fn finds_the_entry_of_a_kernel() {
        for config in [DEBIAN, UBUNTU] {
            for release in ["7.3.0-1-generic", "7.3.0-11-generic", "7.3.0-9-generic"] {
                assert_eq!(entry_id(config, release), Some(id(release)));
            }
            // The beginning of others, and one that is not there.
            for release in ["7.3.0-1", "7.3.0-19-generic", "7.3.0"] {
                assert_eq!(entry_id(config, release), None, "{release}");
            }
        }
    }

    #[test]
    fn finds_the_entry_without_a_submenu() {
        assert_eq!(
            entry_id(NO_SUBMENU, "7.3.0-1-generic"),
            Some(format!("gnulinux-7.3.0-1-generic-advanced-{DISK}"))
        );
    }

    #[test]
    fn never_takes_a_recovery_entry_or_one_of_another_system() {
        let normal = "gnulinux-7.3.0-9-generic-advanced-";
        let config = DEBIAN.replace(normal, &format!("osprober-{normal}"));
        assert_ne!(config, DEBIAN);
        assert!(config.contains("'gnulinux-7.3.0-9-generic-recovery-"));
        assert_eq!(entry_id(&config, "7.3.0-9-generic"), None);
    }

    #[test]
    fn refuses_a_menu_that_it_does_not_understand() {
        let kernel = "7.3.0-9-generic";
        assert!(entry_id(DEBIAN, kernel).is_some());
        let without_id = DEBIAN.replace(
            &format!("$menuentry_id_option 'gnulinux-advanced-{DISK}'"),
            "",
        );
        for config in [
            // Cut in the middle, with one brace too many, and a submenu without an id.
            DEBIAN.trim_end().rsplit_once("\n}").unwrap().0.to_string(),
            format!("{DEBIAN}\n}}\n"),
            without_id,
            // What a shell would run.
            DEBIAN.replace(DISK, "$(reboot)"),
            DEBIAN.replace(DISK, "a>b"),
            String::new(),
        ] {
            assert_eq!(entry_id(&config, kernel), None);
        }
    }

    #[test]
    fn reads_the_default_of_a_menu() {
        assert_eq!(default_of(DEBIAN), Some("0"));
        assert_eq!(default_of(UBUNTU), Some(id("7.3.0-1-generic").as_str()));
        assert_eq!(default_of(""), None);
    }

    /// A system with GRUB in a folder, removed afterwards. It answers the commands too.
    struct FakeSystem {
        root: PathBuf,
        calls: RefCell<Vec<String>>,
        /// `update-grub` fails, or writes a menu without this text.
        update_fails: bool,
        lost: String,
        layers: &'static str,
        file_system: &'static str,
    }

    impl FakeSystem {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("kua-grub-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let system = Self {
                root,
                calls: RefCell::default(),
                update_fails: false,
                lost: String::new(),
                layers: "\n",
                file_system: "ext2\n",
            };
            for file in [super::DEBIAN.change, super::DEBIAN.reboot] {
                system.write(file, "");
            }
            for release in ["7.3.0-1-generic", "7.3.0-9-generic", "7.3.0-11-generic"] {
                system.write(&format!("/boot/vmlinuz-{release}"), "");
            }
            system.write(MENU, DEBIAN);
            system.write(SAVED, "# GRUB Environment Block\nnext_entry=\n####");
            system.write("/etc/default/grub.d/50_other.cfg", "GRUB_DEFAULT=0\n");
            system
        }

        fn file(&self, path: &str) -> PathBuf {
            self.root.join(path.trim_start_matches('/'))
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.file(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.file(path)).unwrap_or_default()
        }

        fn setting(&self) -> String {
            self.read("/etc/default/grub.d/zz-kua.cfg")
        }

        fn grub(&self) -> Grub<&Self> {
            Grub::new(self, &self.root, Family::Apt)
        }
    }

    impl Drop for FakeSystem {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let (program, args) = real_command(program, args);
            let name = program.rsplit('/').next().unwrap();
            self.calls.borrow_mut().push(name.to_string());
            let mut output = CommandOutput {
                success: true,
                ..CommandOutput::default()
            };
            match (name, args) {
                ("update-grub", []) if self.update_fails => output.success = false,
                ("update-grub", []) => {
                    let setting = self.setting();
                    let chosen = setting.split('\'').nth(1).unwrap_or("0");
                    let config = DEBIAN
                        .replace(&self.lost, "")
                        .replace("set default=\"0\"", &format!("set default=\"{chosen}\""));
                    self.write(MENU, &config);
                }
                ("grub-reboot", [id]) => self.write(SAVED, &format!("next_entry={id}\n##")),
                ("grub-editenv", [_, "unset", "next_entry"]) => self.write(SAVED, "##"),
                ("grub-probe", ["--target=abstraction", _]) => {
                    output.stdout = self.layers.to_string()
                }
                ("grub-probe", _) | ("findmnt", _) => output.stdout = self.file_system.to_string(),
                _ => panic!("unexpected {name} {args:?}"),
            }
            Ok(output)
        }
    }

    #[test]
    fn sets_a_default_and_goes_back() {
        let system = FakeSystem::new("default");
        let grub = system.grub();
        assert_eq!(default_release(&grub), None);
        assert!(!grub.has_choice());

        for release in ["7.3.0-9-generic", "7.3.0-1-generic"] {
            grub.set_default(&kernel(release), &mut |_| {}).unwrap();
            let line = format!("\nGRUB_DEFAULT='{}'\n", id(release));
            assert!(system.setting().ends_with(&line), "{}", system.setting());
            assert_eq!(default_release(&grub).as_deref(), Some(release));
            assert!(grub.is_default(&kernel(release).package));
            assert!(!grub.is_default("linux-image-7.3.0-11-generic"));
            assert!(!grub.is_default("linux-image-generic"));
        }
        assert!(grub.has_choice());

        grub.start_once(&kernel("7.3.0-9-generic")).unwrap();
        grub.always_newest(&mut |_| {}).unwrap();
        assert_eq!(system.setting(), "");
        assert_eq!(default_of(&system.read(MENU)), Some("0"));
        assert_eq!(grub.next_entry(), None);
        assert_eq!(default_release(&grub), None);
        assert!(!grub.has_choice());
        let files = fs::read_dir(system.file("/etc/default/grub.d"))
            .unwrap()
            .count();
        assert_eq!(files, 1, "a file was left");
    }

    /// `grub-mkconfig` of Arch, which names the entries after the packages.
    struct Arch<'a>(&'a FakeSystem);

    impl CommandRunner for Arch<'_> {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let (program, args) = real_command(program, args);
            if program != ARCH.change {
                return self.0.run(program, args);
            }
            let chosen = self.0.setting();
            let chosen = chosen.split('\'').nth(1).unwrap_or("0");
            let menu = arch_menu().replace("default=\"0\"", &format!("default=\"{chosen}\""));
            fs::write(args[1], menu).unwrap();
            Ok(CommandOutput {
                success: true,
                ..CommandOutput::default()
            })
        }
    }

    fn arch_menu() -> String {
        DEBIAN
            .replace("gnulinux-7.3.0-1-generic-", "gnulinux-linux-")
            .replace("gnulinux-7.3.0-9-generic-", "gnulinux-linux-lts-")
            .replace("/vmlinuz-7.3.0-1-generic", "/vmlinuz-linux")
            .replace("/vmlinuz-7.3.0-9-generic", "/vmlinuz-linux-lts")
    }

    #[test]
    fn works_on_arch_with_the_names_of_the_packages() {
        let system = FakeSystem::new("arch");
        for program in [ARCH.change, ARCH.reboot] {
            system.write(program, "");
        }
        for (release, package) in [("7.3.11-arch1-2", "linux"), ("6.18.71-2-lts", "linux-lts")] {
            system.write(&format!("/usr/lib/modules/{release}/pkgbase"), package);
            system.write(&format!("/boot/vmlinuz-{package}"), "");
        }
        system.write(MENU, &arch_menu());
        // Nobody made the folder yet.
        fs::remove_dir_all(system.file("/etc/default/grub.d")).unwrap();
        let grub = Grub::new(Arch(&system), &system.root, Family::Pacman);
        let lts = Kernel {
            package: "linux-lts".to_string(),
            version: KernelVersion::parse("6.18.71-2").unwrap(),
        };
        assert_eq!(grub.refusal(Action::SetDefault, &lts, true), None);
        grub.set_default(&lts, &mut |_| {}).unwrap();
        let id = format!("gnulinux-advanced-{DISK}>gnulinux-linux-lts-advanced-{DISK}");
        assert!(system
            .setting()
            .ends_with(&format!("GRUB_DEFAULT='{id}'\n")));
        assert!(grub.is_default("linux-lts"));
        assert!(!grub.is_default("linux"));

        grub.start_once(&lts).unwrap();
        assert_eq!(grub.next_entry(), Some(id));
        grub.forget(&lts).unwrap();
        assert_eq!(grub.next_entry(), None);
        grub.always_newest(&mut |_| {}).unwrap();
        assert_eq!(default_of(&system.read(MENU)), Some("0"));
        assert!(!grub.has_choice());
    }

    #[test]
    fn a_failed_update_puts_the_old_setting_back() {
        let mut system = FakeSystem::new("failed");
        let set = |system: &FakeSystem, release: &str| {
            system.grub().set_default(&kernel(release), &mut |_| {})
        };
        system.update_fails = true;
        let error = set(&system, "7.3.0-9-generic").unwrap_err();
        assert!(error.starts_with("update-grub failed"), "{error}");
        assert_eq!(system.setting(), "");
        // Once with the new setting, and once with the old one.
        assert_eq!(*system.calls.borrow(), ["update-grub", "update-grub"]);

        system.update_fails = false;
        set(&system, "7.3.0-9-generic").unwrap();
        let old = system.setting();
        // `update-grub` ends well, but the kernel is not in the new menu, or the menu does not
        // use the setting.
        for lost in ["gnulinux-7.3.0-1-generic-advanced-", "set default=\"0\""] {
            system.write(MENU, DEBIAN);
            system.lost = lost.to_string();
            let error = set(&system, "7.3.0-1-generic").unwrap_err();
            assert!(error.ends_with("so the old setting is back"), "{error}");
            assert_eq!(system.setting(), old);
        }

        system.update_fails = true;
        assert!(system.grub().always_newest(&mut |_| {}).is_err());
        assert_eq!(system.setting(), old);
    }

    #[test]
    fn shows_no_default_that_grub_does_not_start() {
        let system = FakeSystem::new("stale");
        let grub = system.grub();
        let set = || {
            grub.set_default(&kernel("7.3.0-9-generic"), &mut |_| {})
                .unwrap();
            assert!(default_release(&grub).is_some());
        };
        // Another file is read later.
        set();
        system.write("/etc/default/grub.d/zzz.cfg", "#GRUB_DEFAULT=2\n");
        assert!(default_release(&grub).is_some());
        system.write("/etc/default/grub.d/zzz.cfg", " GRUB_DEFAULT=2\n");
        assert_eq!(default_release(&grub), None);
        fs::remove_file(system.file("/etc/default/grub.d/zzz.cfg")).unwrap();

        // The menu is older than the choice.
        set();
        let config = fs::File::options()
            .write(true)
            .open(system.file(MENU))
            .unwrap();
        config.set_modified(std::time::UNIX_EPOCH).unwrap();
        drop(config);
        assert_eq!(default_release(&grub), None);

        // The kernel is gone, but the choice can still be undone.
        set();
        fs::remove_file(system.file("/boot/vmlinuz-7.3.0-9-generic")).unwrap();
        assert_eq!(default_release(&grub), None);
        assert!(grub.has_choice());
    }

    #[test]
    fn starts_a_kernel_once() {
        let system = FakeSystem::new("once");
        let grub = system.grub();
        let kernel = kernel("7.3.0-1-generic");
        assert_eq!(grub.refusal(Action::StartOnce, &kernel, true), None);
        grub.start_once(&kernel).unwrap();
        assert_eq!(grub.next_entry(), Some(id("7.3.0-1-generic")));
        // The default is not touched, and the menu is not written again.
        assert_eq!(system.setting(), "");
        assert!(!system.calls.borrow().contains(&"update-grub".to_string()));
    }

    #[test]
    fn a_removed_kernel_is_not_started_once() {
        let system = FakeSystem::new("forget");
        let grub = system.grub();
        grub.start_once(&kernel("7.3.0-11-generic")).unwrap();
        grub.forget(&kernel("7.3.0-1-generic")).unwrap();
        assert!(grub.next_entry().is_some());
        grub.forget(&kernel("7.3.0-11-generic")).unwrap();
        assert_eq!(grub.next_entry(), None);
    }

    #[test]
    fn refuses_to_start_once_when_grub_cannot_forget_it() {
        let mut system = FakeSystem::new("stays");
        let kernel = kernel("7.3.0-1-generic");
        let stays = Some(Problem::OnceWouldStay);
        let refusal =
            |system: &FakeSystem, root| system.grub().refusal(Action::StartOnce, &kernel, root);
        for (layers, file_system) in [
            ("lvm\n", "ext2\n"),
            ("diskfilter mdraid1x\n", "ext2\n"),
            ("cryptodisk luks2\n", "ext2\n"),
            ("\n", "btrfs\n"),
            ("\n", "zfs\n"),
            ("\n", ""),
        ] {
            (system.layers, system.file_system) = (layers, file_system);
            assert_eq!(refusal(&system, true), stays, "{layers} {file_system}");
            // A default is only read by GRUB, so it always works.
            let default = system.grub().refusal(Action::SetDefault, &kernel, true);
            assert_eq!(default, None);
        }
        // Without root, only the file system is known.
        (system.layers, system.file_system) = ("lvm\n", "ext4\n");
        assert_eq!(refusal(&system, false), None);
        system.file_system = "btrfs\n";
        assert_eq!(refusal(&system, false), stays);

        (system.layers, system.file_system) = ("\n", "ext2\n");
        assert_eq!(refusal(&system, true), None);
        system.write(MENU, &DEBIAN.replace("save_env next_entry", ""));
        assert_eq!(refusal(&system, true), stays);
    }

    #[test]
    fn refuses_what_is_not_in_the_menu() {
        let system = FakeSystem::new("menu");
        let grub = system.grub();
        let refusal = |action, release| grub.refusal(action, &kernel(release), true);
        assert_eq!(refusal(Action::SetDefault, "7.3.0-9-generic"), None);
        let refused = Some(Problem::NotInBootMenu);
        // Without files, and then with files but without an entry.
        assert_eq!(refusal(Action::SetDefault, "7.3.0-8-generic"), refused);
        system.write("/boot/vmlinuz-7.3.0-8-generic", "");
        assert_eq!(refusal(Action::SetDefault, "7.3.0-8-generic"), refused);
        assert!(grub
            .set_default(&kernel("7.3.0-8-generic"), &mut |_| {})
            .is_err());
        assert!(system.calls.borrow().is_empty());
        // Other changes are not its business.
        assert_eq!(refusal(Action::Remove, "7.3.0-8-generic"), None);
    }

    #[test]
    fn is_only_used_when_grub_starts_the_system() {
        let system = FakeSystem::new("loader");
        let grub = system.grub();
        let loader = |name: &str| {
            let text: String = name.chars().flat_map(|c| [c, '\0']).collect();
            system.write(LOADER_INFO, &format!("\u{6}\0\0\0{text}\0\0"));
        };
        assert!(grub.is_used());
        loader("GRUB 2.12-9+deb13u4");
        assert!(grub.is_used());
        loader("systemd-boot 257.9-1~deb13u1");
        assert!(!grub.is_used());
        for action in [Action::SetDefault, Action::StartOnce, Action::AlwaysNewest] {
            let refusal = grub.refusal(action, &kernel("7.3.0-9-generic"), true);
            assert_eq!(refusal, Some(Problem::NotInBootMenu));
        }
        fs::remove_file(system.file(LOADER_INFO)).unwrap();
        // Fedora has no `update-grub`.
        fs::remove_file(system.file(super::DEBIAN.change)).unwrap();
        assert!(!grub.is_used());
    }
}
