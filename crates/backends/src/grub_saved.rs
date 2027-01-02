//! The default kernel of GRUB on Fedora and derived distros.
//!
//! Each kernel has a file in `/boot/loader/entries`, and the menu is not made again when they
//! change. GRUB keeps the id of the default in its environment, and the system writes each new
//! kernel there. So the file of KUA is a script that runs right after that, and writes the chosen
//! one again. Deleting it is enough to undo the choice for the next kernels.

use std::fs;

use kua_core::protocol::Action;
use kua_core::KernelVersion;

use crate::grub::{default_of, is_plain, Grub};
use crate::CommandRunner;

/// The kernels of Nobara for games with Easy Anti-Cheat have it in their release.
const ANTI_CHEAT: &str = ".eac.";

impl<R: CommandRunner> Grub<R> {
    /// The id of the entry of a kernel. `None` also if the menu does not use the saved default
    /// or these files.
    pub(crate) fn saved_id(&self, config: &str, release: &str) -> Option<String> {
        let uses_them = default_of(config) == Some("${saved_entry}") && config.contains("blscfg");
        uses_them
            .then(|| self.entries())?
            .into_iter()
            .find(|id| self.kernel_in(id) == Some(release))
    }

    /// The ids of every entry, such as `<id of the machine>-7.3.11-300.fc45.x86_64`. Only root
    /// can read them.
    fn entries(&self) -> Vec<String> {
        let Ok(files) = fs::read_dir(self.path(self.names().menu)) else {
            return Vec::new();
        };
        files
            .flatten()
            .filter_map(|file| {
                let name = file.file_name().into_string().ok()?;
                let id = name.strip_suffix(".conf")?;
                is_plain(id).then(|| id.to_string())
            })
            .collect()
    }

    pub(crate) fn save_default(
        &self,
        id: &str,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let text = format!(
            "#!/bin/sh\n\
             # Written by KUA: the kernel that starts by default, also after another one is\n\
             # installed. To undo it, delete this file.\n\
             GRUB_DEFAULT='{id}'\n\
             if [ \"$1\" = add ] && [ -e \"/boot/loader/entries/$GRUB_DEFAULT.conf\" ]; then\n\
             \x20   /usr/bin/grub2-editenv - set \"saved_entry=$GRUB_DEFAULT\"\n\
             fi\n\
             exit 0\n"
        );
        let before = self.read_setting()?;
        self.write_setting(Some(text.as_bytes()))?;
        self.save(id, progress)
            .map_err(|reason| match self.write_setting(before.as_deref()) {
                Ok(()) => reason,
                Err(error) => format!("{reason}, and going back failed too: {error}"),
            })
    }

    /// Back to what the system does: the newest kernel starts.
    pub(crate) fn save_newest(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let entries = self.entries();
        let newest = entries
            .iter()
            .filter_map(|id| Some((KernelVersion::parse(self.kernel_in(id)?)?, id)))
            // Neither a debug kernel nor one for games starts by itself. The one for rescue
            // has no version.
            .filter(|(version, _)| {
                let release = version.to_string();
                !release.contains('+') && !release.contains(ANTI_CHEAT)
            })
            .max_by(|(one, _), (other, _)| one.cmp(other));
        self.write_setting(None)?;
        match newest {
            Some((_, id)) => self.save(id, progress),
            None => Ok(()),
        }
    }

    fn save(&self, id: &str, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        self.run(self.names().change, &[id])?;
        if self.variable("saved_entry").as_deref() != Some(id) {
            return Err("GRUB did not save the kernel".to_string());
        }
        progress(&format!("GRUB starts {id}"));
        Ok(())
    }

    /// Whether GRUB still starts the chosen kernel, as other programs can save another one. If
    /// only root can read that, it is no when another kernel started after the choice.
    pub(crate) fn is_saved(&self, id: &str, release: &str) -> bool {
        if self.environment().is_some() {
            return self.variable("saved_entry").as_deref() == Some(id);
        }
        let read = |file: &str| fs::read_to_string(self.path(file)).unwrap_or_default();
        let started = read("/proc/stat")
            .lines()
            .find_map(|line| line.strip_prefix("btime ")?.trim().parse::<u64>().ok());
        let chosen = fs::metadata(self.path(self.names().setting))
            .and_then(|data| data.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        let (Some(started), Some(chosen)) = (started, chosen) else {
            return false;
        };
        started <= chosen.as_secs() || read("/proc/sys/kernel/osrelease").trim() == release
    }

    /// Whether Nobara chooses the kernel: until an update is confirmed, or for games. A change
    /// of KUA would stop its way back from a bad update, or be undone.
    pub(crate) fn is_managed(&self, action: Action) -> bool {
        let updates = ["nobara_fallback", "nobara_trial"];
        if updates.iter().any(|name| self.variable(name).is_some()) {
            return true;
        }
        let read = |file: &str| fs::read_to_string(self.path(file)).ok();
        let Some(settings) = read("/etc/sysconfig/nobara-eac") else {
            return false;
        };
        let choice = settings
            .lines()
            .filter_map(|line| line.trim().strip_prefix("EAC_DEFAULT="))
            .next_back()
            .map_or("auto", |value| value.trim_matches(['"', '\'']));
        let by_system = match choice {
            "yes" | "true" | "1" => true,
            "no" | "false" | "0" => false,
            // Only if everything for it is ready, and then it is the one that started.
            _ => read("/proc/sys/kernel/osrelease").is_some_and(|name| name.contains(ANTI_CHEAT)),
        };
        by_system && action != Action::StartOnce
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use kua_core::{BackendError, Family, Kernel, Problem};

    use crate::CommandOutput;

    use super::*;

    const MACHINE: &str = "4d518bdae43c43308c6b3e907406f58b";
    const OLD: &str = "7.2.11-300.fc45.x86_64";
    const NEW: &str = "7.3.11-300.fc45.x86_64";
    const CONFIG: &str = "if [ \"${next_entry}\" ] ; then\n   set default=\"${next_entry}\"\n   \
                          save_env next_entry\nelse\n   set default=\"${saved_entry}\"\nfi\n\
                          insmod blscfg\nblscfg\n";

    /// Fedora in a folder, removed afterwards. It answers the commands too.
    struct FakeSystem {
        root: PathBuf,
        /// What the programs of GRUB really write.
        ignores: RefCell<bool>,
    }

    impl FakeSystem {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("kua-saved-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let system = Self {
                root,
                ignores: RefCell::new(false),
            };
            for program in ["grub2-set-default", "grub2-reboot", "grub2-editenv"] {
                system.write(&format!("usr/bin/{program}"), "");
            }
            system.write("boot/grub2/grub.cfg", CONFIG);
            system.write(
                "boot/grub2/grubenv",
                &format!("saved_entry={MACHINE}-{NEW}\n"),
            );
            for release in [
                OLD,
                NEW,
                "7.3.11-300.fc45.x86_64+debug",
                "7.3.11-301.eac.nobara.fc44.x86_64",
                &format!("0-rescue-{MACHINE}"),
            ] {
                system.write(&format!("boot/loader/entries/{MACHINE}-{release}.conf"), "");
                system.write(&format!("boot/vmlinuz-{release}"), "");
            }
            system
        }

        fn write(&self, file: &str, text: &str) {
            let path = self.root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, file: &str) -> String {
            fs::read_to_string(self.root.join(file)).unwrap_or_default()
        }

        fn grub(&self) -> Grub<&Self> {
            Grub::new(self, &self.root, Family::Dnf)
        }
    }

    impl Drop for FakeSystem {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let environment = "boot/grub2/grubenv";
            let saved = self.read(environment);
            let saved = saved.lines().find(|line| line.starts_with("saved_entry="));
            let saved = saved.unwrap_or_default();
            let mut stdout = "ext2\n".to_string();
            match (program, args) {
                _ if *self.ignores.borrow() => {}
                ("/usr/bin/grub2-set-default", [id]) => {
                    self.write(environment, &format!("saved_entry={id}\n"));
                }
                ("/usr/bin/grub2-reboot", [id]) => {
                    self.write(environment, &format!("{saved}\nnext_entry={id}\n"));
                }
                ("/usr/bin/grub2-editenv", [_, "unset", "next_entry"]) => {
                    self.write(environment, &format!("{saved}\n"));
                }
                ("/usr/bin/grub2-probe", ["--target=abstraction", _]) => stdout.clear(),
                ("/usr/bin/grub2-probe", _) => {}
                _ => panic!("unexpected {program} {args:?}"),
            }
            Ok(CommandOutput {
                success: true,
                stdout,
                stderr: String::new(),
            })
        }
    }

    fn kernel(release: &str) -> Kernel {
        let package = match release.strip_suffix("+debug") {
            Some(release) => format!("kernel-debug-core-{release}"),
            None => format!("kernel-core-{release}"),
        };
        Kernel {
            package,
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    const SCRIPT: &str = "etc/kernel/install.d/96-kua-default.install";

    #[test]
    fn sets_a_default_and_goes_back() {
        let system = FakeSystem::new("default");
        let grub = system.grub();
        assert!(grub.is_used() && !grub.has_choice());
        for release in [OLD, "7.3.11-300.fc45.x86_64+debug"] {
            let kernel = kernel(release);
            assert_eq!(grub.refusal(Action::SetDefault, &kernel, true), None);
            grub.set_default(&kernel, &mut |_| {}).unwrap();
            assert!(system
                .read(SCRIPT)
                .contains(&format!("\nGRUB_DEFAULT='{MACHINE}-{release}'\n")));
            assert!(grub.is_default(&kernel.package));
            assert!(!grub.is_default(&format!("kernel-core-{NEW}")));
        }
        // Another program chose another one.
        system.write("boot/grub2/grubenv", "saved_entry=other\n");
        assert!(!grub.is_default(&format!("kernel-debug-core-{NEW}")));
        assert!(grub.has_choice());

        // Not the debug one, nor the one for games.
        grub.always_newest(&mut |_| {}).unwrap();
        assert_eq!(
            grub.variable("saved_entry"),
            Some(format!("{MACHINE}-{NEW}"))
        );
        assert!(!grub.has_choice());
    }

    #[test]
    fn a_default_that_is_not_saved_is_an_error() {
        let system = FakeSystem::new("failed");
        let grub = system.grub();
        *system.ignores.borrow_mut() = true;
        let error = grub.set_default(&kernel(OLD), &mut |_| {}).unwrap_err();
        assert_eq!(error, "GRUB did not save the kernel");
        assert!(!system.root.join(SCRIPT).exists());
    }

    #[test]
    fn starts_a_kernel_once() {
        let system = FakeSystem::new("once");
        let grub = system.grub();
        assert_eq!(grub.refusal(Action::StartOnce, &kernel(OLD), true), None);
        grub.start_once(&kernel(OLD)).unwrap();
        let next = grub.variable("next_entry");
        assert_eq!(next, Some(format!("{MACHINE}-{OLD}")));
        assert!(!system.root.join(SCRIPT).exists());
        grub.forget(&kernel(NEW)).unwrap();
        assert_eq!(grub.variable("next_entry"), next);
        grub.forget(&kernel(OLD)).unwrap();
        assert_eq!(grub.variable("next_entry"), None);
    }

    #[test]
    fn refuses_a_menu_that_works_in_another_way() {
        let system = FakeSystem::new("menu");
        let grub = system.grub();
        let refused = Some(Problem::NotInBootMenu);
        let ask = |release: &str| grub.refusal(Action::SetDefault, &kernel(release), true);
        system.write("boot/vmlinuz-7.3.9-300.fc45.x86_64", "");
        assert_eq!(ask("7.3.9-300.fc45.x86_64"), refused);
        assert_eq!(ask(OLD), None);
        for config in [
            CONFIG.replace("${saved_entry}", "0"),
            CONFIG.replace("blscfg", ""),
        ] {
            system.write("boot/grub2/grub.cfg", &config);
            assert_eq!(ask(OLD), refused);
        }
    }

    #[test]
    fn leaves_the_choice_to_nobara_when_it_makes_it() {
        let system = FakeSystem::new("nobara");
        // Its menu goes back to the system before an update that was not confirmed.
        let config = format!(
            "{CONFIG}if [ -n \"${{nobara_fallback}}\" ]; then\n\
             \x20   set default=\"${{nobara_fallback}}\"\nfi\n"
        );
        system.write("boot/grub2/grub.cfg", &config);
        let grub = system.grub();
        let ask = |action| grub.refusal(action, &kernel(OLD), true);
        let managed = Some(Problem::BootManaged);
        let eac = "etc/sysconfig/nobara-eac";
        let running = "proc/sys/kernel/osrelease";
        system.write(eac, "# EAC_DEFAULT=yes\nEAC_DEFAULT=auto\n");
        system.write(running, &format!("{NEW}\n"));
        assert_eq!(ask(Action::SetDefault), None);
        for (setting, release) in [("yes", NEW), ("auto", "7.3.11-301.eac.nobara.fc44.x86_64")] {
            system.write(eac, &format!("EAC_DEFAULT={setting}\n"));
            system.write(running, release);
            assert_eq!(ask(Action::SetDefault), managed);
            assert_eq!(ask(Action::AlwaysNewest), managed);
            assert_eq!(ask(Action::StartOnce), None);
        }
        system.write(eac, "EAC_DEFAULT=\"no\"\n");
        assert_eq!(ask(Action::SetDefault), None);
        // An update that is not confirmed yet.
        system.write("boot/grub2/grubenv", "saved_entry=x\nnobara_fallback=y\n");
        for action in [Action::SetDefault, Action::StartOnce, Action::AlwaysNewest] {
            assert_eq!(ask(action), managed);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_user_sees_the_default_until_another_kernel_starts() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, UNIX_EPOCH};

        let system = FakeSystem::new("user");
        let grub = system.grub();
        grub.set_default(&kernel(OLD), &mut |_| {}).unwrap();
        let mode = |file: &str| {
            let data = fs::metadata(system.root.join(file)).unwrap();
            data.permissions().mode() & 0o777
        };
        assert_eq!(mode(SCRIPT), 0o755);
        let environment = system.root.join("boot/grub2/grubenv");
        fs::set_permissions(&environment, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&environment).is_ok() {
            return; // Root reads it anyway.
        }
        let chosen = fs::metadata(system.root.join(SCRIPT))
            .unwrap()
            .modified()
            .unwrap();
        let chosen = chosen.duration_since(UNIX_EPOCH).unwrap();
        for (started, running, shown) in [
            (chosen - Duration::from_secs(60), NEW, true),
            (chosen + Duration::from_secs(60), OLD, true),
            (chosen + Duration::from_secs(60), NEW, false),
        ] {
            system.write(
                "proc/stat",
                &format!("cpu 1\nbtime {}\n", started.as_secs()),
            );
            system.write("proc/sys/kernel/osrelease", &format!("{running}\n"));
            assert_eq!(grub.is_default(&format!("kernel-core-{OLD}")), shown);
        }
        assert!(grub.has_choice());
    }
}
