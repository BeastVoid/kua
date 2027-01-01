//! Installing and removing kernels with `dnf5`. Only the helper, which runs as root, makes
//! changes, and only after the safety checks allowed them.

use std::path::{Path, PathBuf};

use kua_core::Kernel;

use crate::disk::boot_files;
use crate::dnf::{
    download_moved, forget_unfinished, release_of, removal_args, simulate_install, to_install,
    to_remove, to_remove_only, DNF, INSTALL_OPTIONS, RPM,
};
use crate::download::{download, DownloadError};
use crate::{CommandRunner, SystemRunner};

#[derive(Debug, Clone)]
pub struct DnfChanger<R = SystemRunner> {
    runner: R,
    /// The running kernel, as `uname -r` prints it.
    release: String,
    boot_dir: PathBuf,
}

impl<R: CommandRunner> DnfChanger<R> {
    pub fn new(runner: R, release: &str, boot_dir: &Path) -> Self {
        Self {
            runner,
            release: release.to_string(),
            boot_dir: boot_dir.to_path_buf(),
        }
    }

    /// Downloads what [`Self::install`] needs, and changes nothing else. The package lists of
    /// the simulation are used, so that the result is the same.
    pub fn download(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), DownloadError> {
        let packages = to_install(&self.runner, kernel, &self.release)?;
        simulate_install(&self.runner, &packages)?;
        let mut args = vec![
            "install",
            "--downloadonly",
            "-y",
            "--setopt=cacheonly=metadata",
        ];
        args.extend(INSTALL_OPTIONS);
        args.push("--");
        args.extend(packages.iter().map(String::as_str));
        let result = download(&self.runner, DNF, &args, progress);
        if result.is_err() {
            forget_unfinished(&self.runner);
        }
        result
    }

    /// Installs the kernel with what it depends on, and with the packages that the running
    /// kernel has too. `progress` gets each line `dnf5` prints. Another `dnf5` that is
    /// running is waited for. Everything must be downloaded already.
    ///
    /// It is simulated first, as `dnf5` has no option to never remove a package.
    pub fn install(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let packages =
            to_install(&self.runner, kernel, &self.release).map_err(|e| e.to_string())?;
        simulate_install(&self.runner, &packages).map_err(|e| e.to_string())?;

        let mut args = vec!["install", "-y", "--setopt=cacheonly=all"];
        args.extend(INSTALL_OPTIONS);
        args.push("--");
        args.extend(packages.iter().map(String::as_str));
        self.run(&args, progress)?;
        self.require_state(&kernel.package, true)?;
        self.require_boot_files(&kernel.package)
    }

    /// Removes the kernel and the packages that belong only to it. Before that, `dnf5`
    /// simulates it, and nothing happens if it would remove anything else.
    ///
    /// The simulation waits for another `dnf5` that is running. No option keeps the real
    /// removal from waiting too, if one starts right between both. `dnf5` itself never
    /// removes the running kernel.
    pub fn remove(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let mut removal = to_remove(&self.runner, kernel).map_err(|e| e.to_string())?;
        if !removal.own.contains(&kernel.package) {
            return Err("that kernel is not installed".to_string());
        }
        if let Some(package) = removal.moved.as_deref() {
            // The kernel can go without it, if nothing needs what goes with it.
            if !download_moved(&self.runner, &removal.own, package) {
                removal = to_remove_only(&self.runner, removal.own).map_err(|e| e.to_string())?;
            }
        }
        if !removal.others.is_empty() {
            return Err(format!(
                "dnf would also change {}, so nothing was changed",
                removal.others.join(", ")
            ));
        }

        // Everything is there, so it does not depend on the network.
        let options: &[&str] = match removal.moved {
            Some(_) => &["-y", "--setopt=cacheonly=all"],
            None => &["-y"],
        };
        let args = removal_args(options, &removal.own, removal.moved.as_deref());
        self.run(&args, progress)?;
        self.require_state(&kernel.package, false)
    }

    fn run(&self, args: &[&str], progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        match self.runner.run_streaming(DNF, args, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err("dnf5 failed".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Checks what `dnf5` did, as it can exit well and still not have done it.
    fn require_state(&self, package: &str, installed: bool) -> Result<(), String> {
        // It fails for a package that is not installed.
        let output = self
            .runner
            .run(RPM, &["-q", "--", package])
            .map_err(|e| e.to_string())?;
        match (installed, output.success) {
            (true, true) | (false, false) => Ok(()),
            (true, false) => Err(format!("{package} is not installed")),
            (false, true) => Err(format!("{package} is still installed")),
        }
    }

    /// `dnf5` exits well even if the initramfs could not be built, and that kernel does not
    /// start. Only the files that the running kernel has in `/boot` are expected, as other
    /// boot loaders keep them elsewhere.
    fn require_boot_files(&self, package: &str) -> Result<(), String> {
        let files = boot_files(&self.boot_dir);
        let present = |name: &str| files.iter().any(|file| file.name == name && file.size > 0);
        let release = release_of(package).unwrap_or_default();
        for (start, end) in [("vmlinuz-", ""), ("initramfs-", ".img")] {
            let name = format!("{start}{release}{end}");
            if present(&format!("{start}{}{end}", self.release)) && !present(&name) {
                return Err(format!(
                    "{package} was installed, but {name} is missing in {}, so it does not \
                     start: remove it",
                    self.boot_dir.display()
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use kua_core::{BackendError, KernelVersion};

    use crate::CommandOutput;

    use super::*;

    const RUNNING: &str = "7.2.11-300.fc45.x86_64";
    const NEW: &str = "7.3.11-300.fc45.x86_64";

    fn kernel(release: &str) -> Kernel {
        Kernel {
            package: format!("kernel-core-{release}"),
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    /// Answers like a system with the running and the new kernel, and remembers every call.
    struct FakeSystem {
        /// The changes that a simulation shows.
        simulation: String,
        /// The same, if another kernel gets the package that all share.
        moving: String,
        move_downloads: bool,
        /// Whether the real `dnf5` succeeds.
        dnf_succeeds: bool,
        /// Whether the kernel is installed after the change.
        installed_after: bool,
        calls: RefCell<Vec<String>>,
    }

    impl FakeSystem {
        fn new(simulation: &str, installed_after: bool) -> Self {
            Self {
                simulation: format!("{simulation}\nTransaction Summary:\n"),
                moving: String::new(),
                move_downloads: true,
                dnf_succeeds: true,
                installed_after,
                calls: RefCell::default(),
            }
        }

        /// The calls that change the system.
        fn real_calls(&self) -> Vec<String> {
            let calls = self.calls.borrow();
            let real = |call: &&String| call.contains(" -y ");
            calls.iter().filter(real).cloned().collect()
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let name = program.rsplit('/').next().unwrap();
            self.calls
                .borrow_mut()
                .push(format!("{name} {}", args.join(" ")));
            let (success, stdout) = match (name, args[0]) {
                ("rpm", "-qa") => {
                    let kinds = ["kernel-core", "kernel-modules", "kernel-tools"];
                    let mut lines = kinds
                        .map(|kind| format!("{kind}-{RUNNING}\n{kind}-{NEW}\n"))
                        .concat();
                    if !self.moving.is_empty() {
                        lines += &format!("kernel-devel-{RUNNING}\nkernel-devel-matched-{NEW}\n");
                    }
                    (true, lines)
                }
                ("rpm", "-q") => (self.installed_after, String::new()),
                ("timeout", _) if args.contains(&"--downloadonly") => {
                    (self.move_downloads, String::new())
                }
                ("timeout", _) => (false, self.moving.clone()),
                ("dnf5", "repoquery") => (true, format!("kernel-modules-{NEW}\n")),
                ("dnf5", _) if args.contains(&"--assumeno") => (false, self.simulation.clone()),
                ("dnf5", _) => (self.dnf_succeeds, "Running transaction\n".to_string()),
                _ => panic!("unexpected command {name}"),
            };
            Ok(CommandOutput {
                success,
                stdout,
                stderr: String::new(),
            })
        }
    }

    fn changer(system: &FakeSystem) -> DnfChanger<&FakeSystem> {
        DnfChanger::new(system, RUNNING, Path::new("/nonexistent/kua-boot"))
    }

    const INSTALL: &str = "Installing:\n kernel-core x86_64 0:7.3.11-300.fc45 updates 1 B\n";
    const REMOVAL: &str = "Removing:\n kernel-core x86_64 0:7.3.11-300.fc45 updates 1 B\n\
                           \x20kernel-modules x86_64 0:7.3.11-300.fc45 updates 1 B\n";

    #[test]
    fn installs_with_safe_options() {
        let system = FakeSystem::new(INSTALL, true);
        let mut log = Vec::new();
        changer(&system)
            .install(&kernel(NEW), &mut |line| log.push(line.to_string()))
            .unwrap();
        // It never asks, keeps the other kernels, and no package can be an option.
        assert_eq!(
            system.real_calls(),
            [format!(
                "dnf5 install -y --setopt=cacheonly=all --setopt=installonly_limit=0 \
                 --setopt=allow_downgrade=0 -- kernel-core-{NEW} kernel-modules-{NEW}"
            )]
        );
        assert_eq!(log, ["Running transaction"]);
    }

    #[test]
    fn downloads_the_same_without_installing() {
        let mut system = FakeSystem::new(INSTALL, true);
        let run = |system: &FakeSystem| changer(system).download(&kernel(NEW), &mut |_| {});
        assert_eq!(run(&system), Ok(()));
        assert_eq!(
            system.real_calls(),
            [format!(
                "dnf5 install --downloadonly -y --setopt=cacheonly=metadata \
                 --setopt=installonly_limit=0 --setopt=allow_downgrade=0 -- \
                 kernel-core-{NEW} kernel-modules-{NEW}"
            )]
        );
        system.dnf_succeeds = false;
        assert!(matches!(run(&system), Err(DownloadError::Failed(_))));
    }

    #[test]
    fn refuses_an_installation_that_removes_something() {
        let eviction =
            format!("{INSTALL}Removing:\n kernel-core x86_64 0:6.19.10-300.fc44 <unknown> 1 B\n");
        let system = FakeSystem::new(&eviction, true);
        let error = changer(&system)
            .install(&kernel(NEW), &mut |_| {})
            .unwrap_err();
        assert!(
            error.contains("kernel-core-6.19.10-300.fc44.x86_64"),
            "{error}"
        );
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn an_installation_that_failed_or_did_not_happen_is_an_error() {
        let mut system = FakeSystem::new(INSTALL, false);
        let install = |system: &FakeSystem| {
            changer(system)
                .install(&kernel(NEW), &mut |_| {})
                .unwrap_err()
        };
        assert!(install(&system).contains("is not installed"));
        system.dnf_succeeds = false;
        assert_eq!(install(&system), "dnf5 failed");
    }

    #[test]
    fn a_kernel_without_its_initramfs_is_an_error() {
        let dir = std::env::temp_dir().join(format!("kua-dnf-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let write = |name: String| fs::write(dir.join(name), "x").unwrap();
        write(format!("vmlinuz-{RUNNING}"));
        write(format!("initramfs-{RUNNING}.img"));
        write(format!("vmlinuz-{NEW}"));

        let system = FakeSystem::new(INSTALL, true);
        let changer = DnfChanger::new(&system, RUNNING, &dir);
        let broken = changer.install(&kernel(NEW), &mut |_| {});
        write(format!("initramfs-{NEW}.img"));
        let good = changer.install(&kernel(NEW), &mut |_| {});
        let _ = fs::remove_dir_all(&dir);

        let error = broken.unwrap_err();
        assert!(
            error.contains(&format!("initramfs-{NEW}.img is missing")),
            "{error}"
        );
        assert_eq!(good, Ok(()));
    }

    #[test]
    fn removes_the_kernel_and_what_belongs_only_to_it() {
        let system = FakeSystem::new(REMOVAL, false);
        changer(&system).remove(&kernel(NEW), &mut |_| {}).unwrap();
        // The protection of the running kernel is only off in the simulation.
        assert_eq!(
            system.real_calls(),
            [format!(
                "dnf5 remove -y --setopt=clean_requirements_on_remove=0 -- \
                 kernel-core-{NEW} kernel-modules-{NEW}"
            )]
        );
        // Nothing comes between the simulation and the removal.
        let calls = system.calls.borrow();
        assert!(
            calls[1].starts_with("dnf5 remove --assumeno "),
            "{}",
            calls[1]
        );
        assert!(calls[2].starts_with("dnf5 remove -y "), "{}", calls[2]);
    }

    #[test]
    fn a_removal_moves_the_package_that_all_kernels_share() {
        let needed = format!("{REMOVAL} akmods noarch 0:1-1 updates 1 B\n");
        let mut system = FakeSystem::new(&needed, false);
        system.moving = format!(
            "{REMOVAL}Downgrading:\n kernel-devel-matched x86_64 0:7.2.11-300.fc45 updates 1 B\n\
             Transaction Summary:\n"
        );
        changer(&system).remove(&kernel(NEW), &mut |_| {}).unwrap();
        assert_eq!(
            system.real_calls(),
            [
                "timeout --signal=INT --kill-after=5 60 /usr/bin/dnf5 do --downloadonly -y \
                 --setopt=cacheonly=metadata",
                "dnf5 do -y --setopt=cacheonly=all",
            ]
            .map(|start| format!(
                "{start} --setopt=clean_requirements_on_remove=0 \
                 --setopt=installonly_limit=0 --action=remove kernel-core-{NEW} \
                 kernel-modules-{NEW} --action=install kernel-devel-matched-{RUNNING}"
            ))
        );
    }

    #[test]
    fn a_removal_works_without_the_shared_package() {
        // It is offered, but cannot be downloaded.
        let mut system = FakeSystem::new(REMOVAL, false);
        system.moving = format!("{REMOVAL}Transaction Summary:\n");
        system.move_downloads = false;
        changer(&system).remove(&kernel(NEW), &mut |_| {}).unwrap();
        let calls = system.real_calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains(" do --downloadonly "), "{calls:?}");
        assert!(calls[1].starts_with("dnf5 remove -y "), "{calls:?}");
        // And not if something needs it.
        system.simulation =
            format!("{REMOVAL} akmods noarch 0:1-1 updates 1 B\n\nTransaction Summary:\n");
        system.calls.borrow_mut().clear();
        let error = changer(&system).remove(&kernel(NEW), &mut |_| {});
        assert!(error.unwrap_err().contains("akmods"));
        assert_eq!(system.real_calls().len(), 1);
    }

    #[test]
    fn refuses_a_removal_that_takes_other_packages_with_it() {
        let more =
            format!("{REMOVAL}Removing dependent packages:\n needs-it noarch 0:1-1 updates 1 B\n");
        let system = FakeSystem::new(&more, false);
        let error = changer(&system)
            .remove(&kernel(NEW), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("needs-it-1-1.noarch"), "{error}");
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn refuses_to_remove_a_kernel_that_is_not_installed() {
        let system = FakeSystem::new(REMOVAL, false);
        let error = changer(&system)
            .remove(&kernel("7.3.1-300.fc45.x86_64"), &mut |_| {})
            .unwrap_err();
        assert_eq!(error, "that kernel is not installed");
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn a_removal_that_did_not_happen_is_an_error() {
        let system = FakeSystem::new(REMOVAL, true);
        let error = changer(&system)
            .remove(&kernel(NEW), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("still installed"), "{error}");
    }
}
