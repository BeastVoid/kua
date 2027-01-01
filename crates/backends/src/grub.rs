//! Which kernel GRUB starts, on Debian and derived distros.
//!
//! The choice is a small file next to the settings of GRUB, which `update-grub` reads after
//! them. It has the whole id of the menu entry. `GRUB_DEFAULT=saved` would need a second
//! place, and every start from the menu can change it if `GRUB_SAVEDEFAULT` is set. If the
//! kernel is gone, GRUB starts the newest one. Deleting the file gives back the settings
//! that were there before.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use kua_core::protocol::Action;
use kua_core::{Kernel, Problem};

use crate::apt::release_of;
use crate::language::{in_language, system_language, ENV};
use crate::{CommandRunner, SystemRunner};

// Absolute paths, so that `PATH` cannot replace the programs.
const UPDATE_GRUB: &str = "/usr/sbin/update-grub";
const GRUB_REBOOT: &str = "/usr/sbin/grub-reboot";
const GRUB_PROBE: &str = "/usr/sbin/grub-probe";
const GRUB_EDITENV: &str = "/usr/bin/grub-editenv";
const FINDMNT: &str = "/usr/bin/findmnt";

const FOLDER: &str = "/boot/grub";
const CONFIG: &str = "/boot/grub/grub.cfg";
/// Where GRUB keeps the kernel for the next start.
const ENVIRONMENT: &str = "/boot/grub/grubenv";
const SETTINGS: &str = "/etc/default/grub.d";
/// Named to be read after the other files, as the last value counts.
const SETTING: &str = "zz-kua.cfg";
/// What a boot loader with this interface tells about itself, with UEFI.
pub(crate) const LOADER: &str =
    "/sys/firmware/efi/efivars/LoaderInfo-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// The file systems that GRUB is known to write to, as `grub-probe` and `findmnt` call them.
const WRITABLE: [&str; 6] = ["ext2", "ext3", "ext4", "fat", "vfat", "xfs"];

/// What the boot loader says that it is, if it does.
pub(crate) fn loader_name(root: &Path) -> Option<String> {
    let bytes = fs::read(root.join(LOADER.trim_start_matches('/'))).ok()?;
    // Some flags, and then text of two bytes for each letter.
    let name: Vec<u8> = bytes.into_iter().filter(|byte| *byte != 0).collect();
    Some(String::from_utf8_lossy(&name).into_owned())
}

#[derive(Debug, Clone)]
pub struct Grub<R = SystemRunner> {
    runner: R,
    /// Where the system starts, `/` except in tests.
    root: PathBuf,
}

impl Default for Grub {
    fn default() -> Self {
        Self::new(SystemRunner::default(), Path::new("/"))
    }
}

impl<R: CommandRunner> Grub<R> {
    pub fn new(runner: R, root: &Path) -> Self {
        Self {
            runner,
            root: root.to_path_buf(),
        }
    }

    /// Whether GRUB starts this system, as far as can be known. Needs no root.
    pub fn is_used(&self) -> bool {
        // systemd-boot leaves the files of GRUB where they are. GRUB may not say its name.
        let other = loader_name(&self.root).is_some_and(|name| !name.contains("GRUB"));
        let programs = [UPDATE_GRUB, GRUB_REBOOT, CONFIG];
        !other && programs.iter().all(|file| self.path(file).exists())
    }

    /// The release of the kernel that the user chose to start by default. Needs no root, as
    /// it comes from the file of KUA: only root can read the menu of GRUB. `None` when there
    /// is no choice, or when it is not sure that GRUB follows it.
    pub fn default_release(&self) -> Option<String> {
        let id = self.chosen_id()?;
        let release = release_in(&id)?;
        // The menu must be newer than the choice. Its time can be read without root.
        let changed = |path| fs::metadata(path).and_then(|data| data.modified()).ok();
        let in_menu = changed(self.path(CONFIG))? >= changed(self.setting())?;
        let starts = in_menu && self.is_used() && self.has_files(release) && !self.is_overridden();
        starts.then(|| release.to_string())
    }

    /// Whether the kernel of `package` is the one of [`Self::default_release`].
    pub fn is_default(&self, package: &str) -> bool {
        let release = self.default_release();
        release.is_some() && release.as_deref() == release_of(package)
    }

    /// Whether [`Self::always_newest`] has something to undo. Needs no root.
    pub fn has_choice(&self) -> bool {
        self.setting().exists() || self.next_entry().is_some()
    }

    /// Why `action` would not work, if it is about the default kernel. With `as_root`
    /// everything can be read, so what cannot be found out is a reason too.
    pub fn refusal(&self, action: Action, kernel: &Kernel, as_root: bool) -> Option<Problem> {
        match action {
            Action::Install | Action::Remove | Action::UpdateMenu => return None,
            _ if !self.is_used() => return Some(Problem::NotInBootMenu),
            Action::AlwaysNewest => return None,
            Action::SetDefault | Action::StartOnce => {}
        }
        if !self.has_files(release_of(&kernel.package)?) {
            return Some(Problem::NotInBootMenu);
        }
        let once = action == Action::StartOnce;
        if once && self.would_stay(as_root) {
            return Some(Problem::OnceWouldStay);
        }
        match fs::read_to_string(self.path(CONFIG)) {
            Ok(config) if entry_id(&config, kernel).is_none() => Some(Problem::NotInBootMenu),
            // The menu itself forgets the choice, before it starts the kernel.
            Ok(config) if once && !config.contains("save_env next_entry") => {
                Some(Problem::OnceWouldStay)
            }
            Ok(_) => None,
            // Asked again as root.
            Err(error) if error.kind() == ErrorKind::PermissionDenied && !as_root => None,
            Err(_) => Some(Problem::NotInBootMenu),
        }
    }

    /// Makes GRUB start `kernel` from now on. `progress` gets what `update-grub` prints.
    pub fn set_default(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let id = self.menu_id(kernel)?;
        let text = format!(
            "# Written by KUA: the kernel that starts by default.\n\
             # To undo it, delete this file and run: sudo update-grub\n\
             GRUB_DEFAULT='{id}'\n"
        );
        self.change_setting(Some(text.as_bytes()), progress, &|config| {
            // The new menu can be another one, for example without the kernel.
            default_of(config) == Some(&id) && entry_id(config, kernel).as_ref() == Some(&id)
        })
    }

    /// Makes GRUB start `kernel` on the next start only.
    pub fn start_once(&self, kernel: &Kernel) -> Result<(), String> {
        let id = self.menu_id(kernel)?;
        self.run(GRUB_REBOOT, &[&id])?;
        if self.next_entry().as_ref() == Some(&id) {
            Ok(())
        } else {
            Err("grub-reboot did not save the kernel".to_string())
        }
    }

    /// Forgets what the user chose, so that the settings of the system count again.
    pub fn always_newest(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        if self.setting().exists() {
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
        let release = next.as_deref().and_then(release_in);
        if release.is_some() && release == release_of(&kernel.package) {
            self.forget_next()?;
        }
        Ok(())
    }

    fn forget_next(&self) -> Result<(), String> {
        if self.next_entry().is_none() {
            return Ok(());
        }
        let file = self.path(ENVIRONMENT);
        self.run(
            GRUB_EDITENV,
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
        let before = match fs::read(self.setting()) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(format!("could not read {SETTING}: {error}")),
        };
        self.write_setting(text)?;
        let result = self.update(progress).and_then(|()| {
            // `update-grub` can end well with a menu that has no kernels.
            match fs::read_to_string(self.path(CONFIG)) {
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

    /// The new file takes the place of the old one in one step, so there is never half a file.
    fn write_setting(&self, text: Option<&[u8]>) -> Result<(), String> {
        let path = self.setting();
        // Without the ending `.cfg`, so that GRUB never reads it.
        let new = path.with_extension("new");
        let write = |text: &[u8]| {
            let mut file = fs::File::create(&new)?;
            // Everyone can read it, as the window shows the default.
            #[cfg(unix)]
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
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
        let language = system_language(&self.root);
        let args = in_language(&language, UPDATE_GRUB, &[]);
        match self.runner.run_streaming(ENV, &args, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err("update-grub failed".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        match self.runner.run(program, args) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(format!("{program} failed: {}", output.stderr.trim())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Whether GRUB cannot forget the kernel for the next start, and would start it for
    /// ever. `grub-reboot` only warns about some of these cases.
    fn would_stay(&self, as_root: bool) -> bool {
        let ask = |program: &str, args: &[&str]| match self.runner.run(program, args) {
            Ok(output) if output.success => Some(output.stdout),
            _ => None,
        };
        let writable = |name: &str| WRITABLE.contains(&name.trim());
        if !as_root {
            let name = ask(FINDMNT, &["-n", "-o", "FSTYPE", "-T", FOLDER]);
            return name.is_some_and(|name| !writable(&name));
        }
        // LVM, RAID and encryption are layers below the file system.
        let layers = ask(GRUB_PROBE, &["--target=abstraction", FOLDER]);
        let name = ask(GRUB_PROBE, &["--target=fs", FOLDER]);
        !(layers.is_some_and(|layers| layers.trim().is_empty())
            && name.is_some_and(|name| writable(&name)))
    }

    fn menu_id(&self, kernel: &Kernel) -> Result<String, String> {
        let config = fs::read_to_string(self.path(CONFIG))
            .map_err(|error| format!("could not read the menu of GRUB: {error}"))?;
        entry_id(&config, kernel).ok_or_else(|| "the kernel is not in the menu of GRUB".to_string())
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
        let text = fs::read_to_string(self.path(ENVIRONMENT)).ok()?;
        let entry = text
            .lines()
            .find_map(|line| line.strip_prefix("next_entry="))?;
        (!entry.is_empty()).then(|| entry.to_string())
    }

    /// Whether a file that is read after the one of KUA sets another default, or could.
    fn is_overridden(&self) -> bool {
        let Ok(files) = fs::read_dir(self.path(SETTINGS)) else {
            return true;
        };
        files.flatten().any(|file| {
            let name = file.file_name();
            let name = name.to_string_lossy();
            name.ends_with(".cfg")
                && *name > *SETTING
                && fs::read_to_string(file.path()).map_or(true, |text| {
                    text.lines().any(|line| {
                        !line.trim_start().starts_with('#') && line.contains("GRUB_DEFAULT=")
                    })
                })
        })
    }

    fn has_files(&self, release: &str) -> bool {
        self.path(&format!("/boot/vmlinuz-{release}")).exists()
    }

    fn setting(&self) -> PathBuf {
        self.path(SETTINGS).join(SETTING)
    }

    fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }
}

/// The id of the normal menu entry of a kernel, after the ids of the submenus it is in, as
/// GRUB takes it. `None` if the text is not understood.
///
/// The lines are written by `/etc/grub.d/10_linux`: `menuentry 'title' ... $menuentry_id_option
/// 'gnulinux-<release>-advanced-<disk>' {`. Entries of other systems and for recovery have
/// other ids.
fn entry_id(config: &str, kernel: &Kernel) -> Option<String> {
    let start = format!("gnulinux-{}-advanced-", release_of(&kernel.package)?);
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
    // The id goes to a file that a shell reads. `>` separates the ids.
    let is_plain = |id: &&str| {
        id.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".+~_-:/".contains(c))
    };
    ids.iter().all(is_plain).then(|| ids.join(">"))
}

/// The release in the id of a menu entry.
fn release_in(id: &str) -> Option<&str> {
    let entry = id.rsplit('>').next()?;
    let (release, _) = entry.strip_prefix("gnulinux-")?.split_once("-advanced-")?;
    Some(release)
}

/// What the menu starts when there is no kernel for one start only.
fn default_of(config: &str) -> Option<&str> {
    config
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("set default=\"")?
                .strip_suffix('"')
        })
        .rfind(|value| *value != "${next_entry}")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::{BackendError, KernelVersion};

    use crate::language::tests::real_command;
    use crate::CommandOutput;

    use super::*;

    // Written by the `grub-mkconfig` of Debian 13 and Ubuntu 26.10 for three kernels.
    const DEBIAN: &str = include_str!("../testdata/grub-debian.cfg");
    const UBUNTU: &str = include_str!("../testdata/grub-ubuntu-fixed.cfg");
    const NO_SUBMENU: &str = include_str!("../testdata/grub-no-submenu.cfg");
    const DISK: &str = "bf1cd840-c2ba-4e91-a3e0-487a779e3344";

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
                assert_eq!(entry_id(config, &kernel(release)), Some(id(release)));
            }
            // The beginning of others, and one that is not there.
            for release in ["7.3.0-1", "7.3.0-19-generic", "7.3.0"] {
                assert_eq!(entry_id(config, &kernel(release)), None, "{release}");
            }
        }
        let mut unsigned = kernel("7.3.0-1-generic");
        unsigned.package = "linux-image-unsigned-7.3.0-1-generic".to_string();
        assert_eq!(entry_id(DEBIAN, &unsigned), Some(id("7.3.0-1-generic")));
    }

    #[test]
    fn finds_the_entry_without_a_submenu() {
        assert_eq!(
            entry_id(NO_SUBMENU, &kernel("7.3.0-1-generic")),
            Some(format!("gnulinux-7.3.0-1-generic-advanced-{DISK}"))
        );
    }

    #[test]
    fn never_takes_a_recovery_entry_or_one_of_another_system() {
        let normal = "gnulinux-7.3.0-9-generic-advanced-";
        let config = DEBIAN.replace(normal, &format!("osprober-{normal}"));
        assert_ne!(config, DEBIAN);
        assert!(config.contains("'gnulinux-7.3.0-9-generic-recovery-"));
        assert_eq!(entry_id(&config, &kernel("7.3.0-9-generic")), None);
    }

    #[test]
    fn refuses_a_menu_that_it_does_not_understand() {
        let kernel = kernel("7.3.0-9-generic");
        assert!(entry_id(DEBIAN, &kernel).is_some());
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
            assert_eq!(entry_id(&config, &kernel), None);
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
            for file in [UPDATE_GRUB, GRUB_REBOOT] {
                system.write(file, "");
            }
            for release in ["7.3.0-1-generic", "7.3.0-9-generic", "7.3.0-11-generic"] {
                system.write(&format!("/boot/vmlinuz-{release}"), "");
            }
            system.write(CONFIG, DEBIAN);
            system.write(ENVIRONMENT, "# GRUB Environment Block\nnext_entry=\n####");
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
            Grub::new(self, &self.root)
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
                    self.write(CONFIG, &config);
                }
                ("grub-reboot", [id]) => self.write(ENVIRONMENT, &format!("next_entry={id}\n##")),
                ("grub-editenv", [_, "unset", "next_entry"]) => self.write(ENVIRONMENT, "##"),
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
        assert_eq!(grub.default_release(), None);
        assert!(!grub.has_choice());

        for release in ["7.3.0-9-generic", "7.3.0-1-generic"] {
            grub.set_default(&kernel(release), &mut |_| {}).unwrap();
            let line = format!("\nGRUB_DEFAULT='{}'\n", id(release));
            assert!(system.setting().ends_with(&line), "{}", system.setting());
            assert_eq!(grub.default_release().as_deref(), Some(release));
            assert!(grub.is_default(&kernel(release).package));
            assert!(!grub.is_default("linux-image-7.3.0-11-generic"));
            assert!(!grub.is_default("linux-image-generic"));
        }
        assert!(grub.has_choice());

        grub.start_once(&kernel("7.3.0-9-generic")).unwrap();
        grub.always_newest(&mut |_| {}).unwrap();
        assert_eq!(system.setting(), "");
        assert_eq!(default_of(&system.read(CONFIG)), Some("0"));
        assert_eq!(grub.next_entry(), None);
        assert_eq!(grub.default_release(), None);
        assert!(!grub.has_choice());
        let files = fs::read_dir(system.file(SETTINGS)).unwrap().count();
        assert_eq!(files, 1, "a file was left");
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
            system.write(CONFIG, DEBIAN);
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
            assert!(grub.default_release().is_some());
        };
        // Another file is read later.
        set();
        system.write("/etc/default/grub.d/zzz.cfg", "#GRUB_DEFAULT=2\n");
        assert!(grub.default_release().is_some());
        system.write("/etc/default/grub.d/zzz.cfg", " GRUB_DEFAULT=2\n");
        assert_eq!(grub.default_release(), None);
        fs::remove_file(system.file("/etc/default/grub.d/zzz.cfg")).unwrap();

        // The menu is older than the choice.
        set();
        let config = fs::File::options()
            .write(true)
            .open(system.file(CONFIG))
            .unwrap();
        config.set_modified(std::time::UNIX_EPOCH).unwrap();
        drop(config);
        assert_eq!(grub.default_release(), None);

        // The kernel is gone, but the choice can still be undone.
        set();
        fs::remove_file(system.file("/boot/vmlinuz-7.3.0-9-generic")).unwrap();
        assert_eq!(grub.default_release(), None);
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
        system.write(CONFIG, &DEBIAN.replace("save_env next_entry", ""));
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
            system.write(LOADER, &format!("\u{6}\0\0\0{text}\0\0"));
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
        fs::remove_file(system.file(LOADER)).unwrap();
        // Fedora has no `update-grub`.
        fs::remove_file(system.file(UPDATE_GRUB)).unwrap();
        assert!(!grub.is_used());
    }
}
