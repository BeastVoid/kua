//! Installing and removing kernels with `pacman`. Only the helper, which runs as root, makes
//! changes, and only after the safety checks allowed them.

use std::path::Path;

use kua_core::protocol::Action;
use kua_core::{Backend, Kernel, Problem};

use crate::boot_menu::{is_in_menu, update_menu};
use crate::disk::boot_files;
use crate::download::{download, DownloadError};
use crate::language::{in_language, system_language, ENV};
use crate::pacman::{arguments, PacmanBackend, PACMAN};
use crate::{CommandRunner, SystemRunner};

#[derive(Debug, Clone)]
pub struct PacmanChanger<R = SystemRunner> {
    backend: PacmanBackend<R>,
    /// The running kernel, as `uname -r` prints it.
    release: String,
}

impl<R: CommandRunner> PacmanChanger<R> {
    pub fn new(runner: R, release: &str, root: &Path) -> Self {
        Self {
            backend: PacmanBackend::new(runner, root),
            release: release.to_string(),
        }
    }

    /// Downloads what [`Self::install`] needs, and changes nothing else.
    pub fn download(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), DownloadError> {
        let packages = self.backend.to_install(kernel, &self.release)?;
        self.backend.simulate_install(kernel, &packages)?;
        let options = [
            "-S",
            "--downloadonly",
            "--needed",
            "--noconfirm",
            "--noprogressbar",
        ];
        let args = arguments(&options, &packages);
        download(&self.backend.runner, PACMAN, &args, progress)
    }

    /// Installs the kernel with what it depends on, and with the packages that the running
    /// kernel has too. `progress` gets each line `pacman` prints. What is downloaded already is
    /// not downloaded again.
    ///
    /// It is simulated first, as nothing else tells about packages that would be upgraded.
    /// `--noconfirm` answers no when `pacman` asks whether to remove a package that is in
    /// conflict, so it gives up then.
    pub fn install(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let packages = self.backend.to_install(kernel, &self.release);
        let packages = packages.map_err(|e| e.to_string())?;
        self.backend
            .simulate_install(kernel, &packages)
            .map_err(|e| e.to_string())?;

        self.run(&["-S", "--needed"], &packages, progress)?;
        self.require_state(&kernel.package, true)?;
        self.require_files(&kernel.package)
    }

    /// Removes the kernel and the packages that belong only to it. `pacman` refuses if
    /// another package needs one of them, and this is asked before.
    pub fn remove(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let removal = self.backend.to_remove(kernel).map_err(|e| e.to_string())?;
        if !removal.own.contains(&kernel.package) {
            return Err("that kernel is not installed".to_string());
        }
        if !removal.others.is_empty() {
            return Err(format!(
                "{} would be affected too, so nothing was changed",
                removal.others.join(", ")
            ));
        }
        self.run(&["-R"], &removal.own, progress)?;
        self.require_state(&kernel.package, false)
    }

    /// A warning if the boot menu lacks a kernel that was installed, or still has one that was
    /// removed. GRUB can start that one by default, and stops with an error. On Arch the user
    /// may have to update the menu. Nothing is said if it cannot be known.
    pub fn boot_warning(&self, action: Action, kernel: &Kernel) -> Option<Problem> {
        let on_disk = self.backend.on_disk();
        let mut names = vec![kernel.package.as_str()];
        let own = on_disk.iter().filter(|(_, name)| *name == kernel.package);
        names.extend(own.map(|(release, _)| release.as_str()));
        match (action, is_in_menu(&self.backend.root, &names)?) {
            (Action::Install, false) => Some(Problem::NotInBootMenu),
            (Action::Remove, true) => Some(Problem::StillInBootMenu),
            _ => None,
        }
    }

    /// Makes the menu of GRUB again, see [`update_menu`].
    pub fn update_menu(&self, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let installed = self.backend.installed().map_err(|e| e.to_string())?;
        let packages: Vec<String> = installed.into_iter().map(|k| k.package).collect();
        update_menu(
            &self.backend.runner,
            &self.backend.root,
            &packages,
            progress,
        )
    }

    /// Another `pacman` that is running is an error at once, and nothing is changed. The
    /// file that locks it is never deleted here.
    fn run(
        &self,
        options: &[&str],
        packages: &[String],
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let mut options = options.to_vec();
        options.extend(["--noconfirm", "--noprogressbar"]);
        let args = arguments(&options, packages);
        // Some distros write the boot menu after a change, and it must be in their language.
        let language = system_language(&self.backend.root);
        let args = in_language(&language, PACMAN, &args);
        match self.backend.runner.run_streaming(ENV, &args, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err("pacman failed".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Checks what `pacman` did, as it can exit well and still not have done it.
    fn require_state(&self, package: &str, installed: bool) -> Result<(), String> {
        let packages = self.backend.packages().map_err(|e| e.to_string())?;
        match (installed, packages.contains_key(package)) {
            (true, true) | (false, false) => Ok(()),
            (true, false) => Err(format!("{package} is not installed")),
            (false, true) => Err(format!("{package} is still installed")),
        }
    }

    /// `pacman` exits well even if it could not write the files, or the initramfs could not
    /// be built, and that kernel does not start. The initramfs is only expected if the
    /// kernel is in `/boot` and the running one has both there, as others keep them elsewhere.
    fn require_files(&self, package: &str) -> Result<(), String> {
        let incomplete = |what: &str| {
            Err(format!(
                "{package} was installed, but {what}, so it does not start: remove it"
            ))
        };
        if !self.backend.has_image(package) {
            return incomplete("its files are missing in /usr/lib/modules");
        }
        let files = boot_files(&self.backend.root.join("boot"));
        let present = |name: &str| files.iter().any(|file| file.name == name && file.size > 0);
        let image = |package: &str| present(&format!("vmlinuz-{package}"));
        let initramfs = |package: &str| present(&format!("initramfs-{package}.img"));
        let kernels = self.backend.installed().map_err(|e| e.to_string())?;
        let usual = kernels.iter().any(|kernel| {
            self.backend.is_running(kernel, &self.release)
                && kernel.package != package
                && image(&kernel.package)
                && initramfs(&kernel.package)
        });
        if usual && image(package) && !initramfs(package) {
            return incomplete(&format!("initramfs-{package}.img is missing in /boot"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::BackendError;

    use crate::language::tests::real_command;
    use crate::pacman::tests::{kernel_of, output, FakeRoot};
    use crate::CommandOutput;

    use super::*;

    const RUNNING: &str = "7.3.9-2-cachyos";
    const NEW: &str = "linux-cachyos-server";
    const NEW_RELEASE: &str = "7.3.9-1-cachyos-server";

    /// Answers like a system that runs `linux-cachyos`, and remembers every call.
    struct FakeSystem {
        /// What a simulation prints.
        simulation: CommandOutput,
        /// Whether the real `pacman` succeeds.
        succeeds: bool,
        /// Whether the kernel is installed, before and after the change.
        installed: [bool; 2],
        calls: RefCell<Vec<String>>,
    }

    impl FakeSystem {
        fn new(simulation: &str, installed: [bool; 2]) -> Self {
            Self {
                simulation: output(true, simulation, ""),
                succeeds: true,
                installed,
                calls: RefCell::default(),
            }
        }

        /// The calls that change the system.
        fn real_calls(&self) -> Vec<String> {
            let calls = self.calls.borrow();
            let real = |call: &&String| {
                (call.starts_with("-S ") || call.starts_with("-R ")) && !call.contains("--print ")
            };
            calls.iter().filter(real).cloned().collect()
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let (program, args) = real_command(program, args);
            assert_eq!(program, PACMAN);
            let changed = !self.real_calls().is_empty();
            self.calls.borrow_mut().push(args.join(" "));
            Ok(match args[0] {
                "-Q" => {
                    let mut text = "linux-cachyos 7.3.9-2\nlinux-cachyos-headers 7.3.9-2\n\
                                    linux-firmware 20261110-1\n"
                        .to_string();
                    if self.installed[usize::from(changed)] {
                        text += &format!("{NEW} 7.3.9-1\n{NEW}-headers 7.3.9-1\n");
                    }
                    output(true, &text, "")
                }
                "-Slq" => output(true, &format!("{NEW}\n{NEW}-headers\n"), ""),
                "-S" | "-R" if args.contains(&"--print") => self.simulation.clone(),
                "-S" | "-R" => output(self.succeeds, "installing...\n", ""),
                _ => panic!("unexpected {args:?}"),
            })
        }
    }

    const INSTALL: &str =
        "linux-cachyos-server 7.3.9-1 1\nlinux-cachyos-server-headers 7.3.9-1 1\n";
    const REMOVAL: &str = "linux-cachyos-server-headers\nlinux-cachyos-server\n";

    /// A system where the files of the new kernel are there.
    fn root(name: &str) -> FakeRoot {
        FakeRoot::new(
            &format!("change-{name}"),
            &[(RUNNING, "linux-cachyos"), (NEW_RELEASE, NEW)],
        )
    }

    fn install(system: &FakeSystem, root: &FakeRoot) -> Result<Vec<String>, String> {
        let mut log = Vec::new();
        PacmanChanger::new(system, RUNNING, &root.0)
            .install(&kernel_of(NEW), &mut |line| log.push(line.to_string()))?;
        Ok(log)
    }

    fn remove(system: &FakeSystem, root: &FakeRoot) -> Result<(), String> {
        PacmanChanger::new(system, RUNNING, &root.0).remove(&kernel_of(NEW), &mut |_| {})
    }

    #[test]
    fn installs_with_safe_options() {
        let system = FakeSystem::new(INSTALL, [false, true]);
        assert_eq!(
            install(&system, &root("install")).unwrap(),
            ["installing..."]
        );
        // It never asks or refreshes the lists, and no package can be an option.
        assert_eq!(
            system.real_calls(),
            [format!(
                "-S --needed --noconfirm --noprogressbar -- {NEW} {NEW}-headers"
            )]
        );
    }

    #[test]
    fn downloads_the_same_without_installing() {
        let mut system = FakeSystem::new(INSTALL, [false, false]);
        let root = root("download");
        let run = |system: &FakeSystem| {
            PacmanChanger::new(system, RUNNING, &root.0).download(&kernel_of(NEW), &mut |_| {})
        };
        assert_eq!(run(&system), Ok(()));
        assert_eq!(
            system.real_calls(),
            [format!(
                "-S --downloadonly --needed --noconfirm --noprogressbar -- {NEW} {NEW}-headers"
            )]
        );
        system.succeeds = false;
        assert!(matches!(run(&system), Err(DownloadError::Failed(_))));
    }

    #[test]
    fn refuses_an_installation_that_upgrades_something() {
        let more = format!("linux-firmware 20261201-1 5\n{INSTALL}");
        let system = FakeSystem::new(&more, [false, true]);
        let error = install(&system, &root("upgrade")).unwrap_err();
        assert!(error.contains("linux-firmware"), "{error}");
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn an_installation_that_failed_or_did_not_happen_is_an_error() {
        let root = root("failed");
        let mut system = FakeSystem::new(INSTALL, [false, false]);
        assert!(install(&system, &root)
            .unwrap_err()
            .contains("is not installed"));
        system = FakeSystem::new(INSTALL, [false, false]);
        system.succeeds = false;
        let error = install(&system, &root).unwrap_err();
        assert_eq!(error, "pacman failed");
    }

    #[test]
    fn a_kernel_without_its_files_is_an_error() {
        let system = || FakeSystem::new(INSTALL, [false, true]);
        // `pacman` 7.1 exits well when it cannot write any file.
        let empty = FakeRoot::new("change-empty", &[(RUNNING, "linux-cachyos")]);
        let error = install(&system(), &empty).unwrap_err();
        assert!(error.contains("files are missing"), "{error}");

        let root = root("initramfs");
        root.write("boot/vmlinuz-linux-cachyos", "x");
        root.write("boot/initramfs-linux-cachyos.img", "x");
        // With Limine the new kernel is in another folder, and the old files stay.
        assert!(install(&system(), &root).is_ok());
        root.write(&format!("boot/vmlinuz-{NEW}"), "x");
        let error = install(&system(), &root).unwrap_err();
        assert!(
            error.contains("initramfs-linux-cachyos-server.img is missing"),
            "{error}"
        );
        root.write(&format!("boot/initramfs-{NEW}.img"), "x");
        assert!(install(&system(), &root).is_ok());
    }

    #[test]
    fn removes_the_kernel_and_what_belongs_only_to_it() {
        let system = FakeSystem::new(REMOVAL, [true, false]);
        remove(&system, &root("remove")).unwrap();
        // Without `-s` or `-c`, which take more packages.
        assert_eq!(
            system.real_calls(),
            [format!(
                "-R --noconfirm --noprogressbar -- {NEW} {NEW}-headers"
            )]
        );
    }

    #[test]
    fn refuses_a_removal_that_affects_other_packages() {
        let root = root("others");
        let mut system = FakeSystem::new("", [true, false]);
        system.simulation = output(
            false,
            ":: removing linux-cachyos-server breaks dependency 'x' required by needs-it\n",
            "error: failed to prepare transaction (could not satisfy dependencies)",
        );
        let error = remove(&system, &root).unwrap_err();
        assert!(error.contains("needs-it"), "{error}");
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn a_removal_of_nothing_or_that_did_not_happen_is_an_error() {
        let root = root("not-removed");
        let system = FakeSystem::new(REMOVAL, [false, false]);
        assert_eq!(
            remove(&system, &root).unwrap_err(),
            "that kernel is not installed"
        );
        assert!(system.real_calls().is_empty());
        let system = FakeSystem::new(REMOVAL, [true, true]);
        assert!(remove(&system, &root)
            .unwrap_err()
            .contains("still installed"));
    }

    #[test]
    fn warns_if_the_kernel_is_not_in_the_boot_menu() {
        let root = root("menu");
        let system = FakeSystem::new("", [true, true]);
        let after = |action| {
            PacmanChanger::new(&system, RUNNING, &root.0).boot_warning(action, &kernel_of(NEW))
        };
        let warning = || after(Action::Install);
        assert_eq!(after(Action::Remove), None);
        assert_eq!(warning(), None, "no known boot loader");
        root.write(
            "boot/grub/grub.cfg",
            "linux /boot/vmlinuz-linux-cachyos rw\n",
        );
        assert_eq!(warning(), Some(Problem::NotInBootMenu));
        assert_eq!(after(Action::Remove), None);
        root.write(
            "boot/grub/grub.cfg",
            &format!("linux /boot/vmlinuz-{NEW} rw\n"),
        );
        assert_eq!(warning(), None);
        // After a removal it is the other way round.
        assert_eq!(after(Action::Remove), Some(Problem::StillInBootMenu));
        assert_eq!(after(Action::UpdateMenu), None);
    }
}
