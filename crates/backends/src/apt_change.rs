//! Installing and removing kernels with `apt-get`. Only the helper, which runs as root,
//! makes changes, and only after the safety checks allowed them.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use kua_core::Kernel;

use crate::apt::{to_install, to_remove, APT_GET, DPKG_QUERY};
use crate::download::{download, DownloadError};
use crate::language::{in_language, system_language, ENV};
use crate::{CommandRunner, SystemRunner};

/// Options for every change. Nothing may ask a question, as nobody can answer, and an
/// old configuration file is kept instead of replaced. Without an own terminal, `dpkg`
/// stays in the process group of `apt-get`, and is stopped with it after a timeout.
const COMMON: [&str; 7] = [
    "-y",
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
    "-o",
    "Dpkg::Use-Pty=0",
];
/// Another `apt` that is running is waited for, and not an error at once.
const WAIT: &str = "DPkg::Lock::Timeout=120";
const DO_NOT_WAIT: &str = "DPkg::Lock::Timeout=0";

/// `apt-get` arguments. The packages come after `--`, so that no name can be an option.
fn arguments<'a>(before: &[&'a str], packages: &'a [String]) -> Vec<&'a str> {
    let mut args: Vec<&str> = before.to_vec();
    args.extend(COMMON);
    args.push("--");
    args.extend(packages.iter().map(String::as_str));
    args
}

/// Where the packages are downloaded. `apt` checks the hash of what it downloads, but trusts a
/// file that is in its own cache already if it has the right size. One that is damaged, as after
/// a power cut, would only fail in the middle of the installation. So each download starts
/// with an empty folder.
pub const DOWNLOADS: &str = "/var/cache/kua";

#[derive(Debug, Clone)]
pub struct AptChanger<R = SystemRunner> {
    runner: R,
    /// The running kernel, as `uname -r` prints it.
    release: String,
    downloads: PathBuf,
    /// The scripts of the packages write the boot menu in it.
    language: String,
}

impl<R: CommandRunner> AptChanger<R> {
    /// `downloads` is an own folder for the packages, such as [`DOWNLOADS`].
    pub fn new(runner: R, release: &str, downloads: &Path) -> Self {
        Self {
            runner,
            release: release.to_string(),
            downloads: downloads.to_path_buf(),
            language: system_language(Path::new("/")),
        }
    }

    /// The option that makes `apt-get` use the folder.
    fn folder(&self) -> String {
        format!("Dir::Cache::archives={}", self.downloads.display())
    }

    fn delete_downloads(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.downloads) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Downloads what [`Self::install`] needs, and changes nothing else.
    pub fn download(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), DownloadError> {
        let packages = to_install(&self.runner, kernel, &self.release)?;
        // `apt-get` makes the folder again.
        self.delete_downloads().map_err(|error| {
            let folder = self.downloads.display();
            DownloadError::NotStarted(format!("could not empty {folder}: {error}"))
        })?;
        let folder = self.folder();
        let options = [
            "install",
            "--download-only",
            "--no-remove",
            "-o",
            WAIT,
            "-o",
            &folder,
        ];
        let args = arguments(&options, &packages);
        let result = download(&self.runner, APT_GET, &args, progress);
        if result.is_err() {
            let _ = self.delete_downloads();
        }
        result
    }

    /// Installs the kernel with what it depends on, and with the packages that the running
    /// kernel has too. `progress` gets each line `apt-get` prints. Everything must be
    /// downloaded already.
    ///
    /// `--no-remove` makes `apt-get` give up instead of removing other packages.
    pub fn install(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let packages =
            to_install(&self.runner, kernel, &self.release).map_err(|e| e.to_string())?;
        let folder = self.folder();
        let options = [
            "install",
            "--no-download",
            "--no-remove",
            "-o",
            WAIT,
            "-o",
            &folder,
        ];
        let result = self.run(&arguments(&options, &packages), progress);
        let _ = self.delete_downloads();
        result?;
        self.require_state(&kernel.package, true)
    }

    /// Removes the kernel and the packages that belong only to it: its modules, its
    /// headers and so on. Before that, `apt-get` simulates it, and nothing happens if it
    /// would remove anything else.
    ///
    /// No option makes `purge` refuse other packages, so the simulation must still be true
    /// when it runs. That is why another `apt` is waited for before the simulation, and
    /// not after it.
    pub fn remove(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        self.run(&["check", "-o", WAIT], progress)?;
        let removal = to_remove(&self.runner, kernel).map_err(|e| e.to_string())?;
        if !removal.own.contains(&kernel.package) {
            return Err("that kernel is not installed".to_string());
        }
        if !removal.others.is_empty() {
            return Err(format!(
                "apt would also remove {}, so nothing was changed",
                removal.others.join(", ")
            ));
        }

        let args = arguments(&["purge", "-o", DO_NOT_WAIT], &removal.own);
        self.run(&args, progress)?;
        self.require_state(&kernel.package, false)
    }

    fn run(&self, args: &[&str], progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let args = in_language(&self.language, APT_GET, args);
        match self.runner.run_streaming(ENV, &args, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err("apt-get failed".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Checks what `apt-get` did, as it can exit well and still not have done it.
    fn require_state(&self, package: &str, installed: bool) -> Result<(), String> {
        let format = "-f=${db:Status-Status}";
        let output = self
            .runner
            .run(DPKG_QUERY, &["-W", format, package])
            .map_err(|e| e.to_string())?;
        // A package dpkg does not know is not installed, and the query fails.
        let status = if output.success {
            output.stdout.trim().to_string()
        } else {
            "not-installed".to_string()
        };
        let is_installed = status == "installed";
        match (installed, is_installed) {
            (true, true) | (false, false) => Ok(()),
            (true, false) => Err(format!(
                "{package} is not installed, its status is {status}"
            )),
            (false, true) => Err(format!("{package} is still installed")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::{BackendError, KernelVersion};

    use crate::language::tests::real_command;
    use crate::CommandOutput;

    use super::*;

    /// Lets a test hand a runner to the changer and still look at it afterwards.
    impl<R: CommandRunner + ?Sized> CommandRunner for &R {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            (**self).run(program, args)
        }
    }

    const RUNNING: &str = "7.3.0-15-generic";

    /// A folder that is not there.
    fn downloads() -> PathBuf {
        std::env::temp_dir().join("kua-no-downloads")
    }

    fn kernel(release: &str) -> Kernel {
        Kernel {
            package: format!("linux-image-{release}"),
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    fn ok(stdout: &str) -> CommandOutput {
        CommandOutput {
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn failed() -> CommandOutput {
        CommandOutput {
            success: false,
            stdout: String::new(),
            stderr: "E: failed".to_string(),
        }
    }

    /// Answers like a system, and remembers every call. `states` are the answers of
    /// `dpkg-query` for one package, one for each call, last one repeated.
    struct FakeSystem {
        /// `<package>\t<status>` lines for `linux-*`.
        listing: String,
        /// What `apt-get -s` prints.
        simulation: String,
        /// What `apt-cache policy` prints.
        policy: String,
        /// Whether the real `apt-get` succeeds.
        apt_succeeds: bool,
        /// The status `dpkg-query` reports for one package after the change.
        status: Option<&'static str>,
        calls: RefCell<Vec<String>>,
    }

    impl FakeSystem {
        fn new(listing: &str) -> Self {
            Self {
                listing: listing.to_string(),
                simulation: String::new(),
                policy: String::new(),
                apt_succeeds: true,
                status: Some("installed"),
                calls: RefCell::default(),
            }
        }

        fn real_calls(&self) -> Vec<String> {
            let calls = self.calls.borrow();
            calls
                .iter()
                .filter(|call| call.starts_with("apt-get install") || call.contains(" purge -o "))
                .cloned()
                .collect()
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let (program, args) = real_command(program, args);
            let name = program.rsplit('/').next().unwrap();
            self.calls
                .borrow_mut()
                .push(format!("{name} {}", args.join(" ")));
            match (name, args.first()) {
                ("apt-get", Some(&"-s")) => Ok(ok(&self.simulation)),
                ("apt-get", _) if self.apt_succeeds => {
                    let mut output = ok("Setting up the kernel ...\n");
                    output.stderr = "Warning: a warning\n".to_string();
                    Ok(output)
                }
                ("apt-get", _) => Ok(failed()),
                ("apt-cache", Some(&"policy")) => Ok(ok(&self.policy)),
                ("dpkg-query", _) if args.contains(&"linux-*") => Ok(ok(&self.listing)),
                ("dpkg-query", _) => match self.status {
                    Some(status) => Ok(ok(status)),
                    None => Ok(failed()),
                },
                _ => panic!("unexpected command {name}"),
            }
        }
    }

    fn lines_of(calls: &[String]) -> Vec<&str> {
        calls.iter().map(String::as_str).collect()
    }

    #[test]
    fn installs_with_safe_options() {
        let system = FakeSystem::new("");
        let mut log = Vec::new();
        let changer = AptChanger::new(&system, RUNNING, &downloads());
        changer
            .install(&kernel("7.3.0-11-generic"), &mut |line| {
                log.push(line.to_string())
            })
            .unwrap();

        let calls = system.real_calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(
            call.starts_with(
                "apt-get install --no-download --no-remove -o DPkg::Lock::Timeout=120 -o "
            ),
            "{call}"
        );
        // Or a timeout would not stop `dpkg`.
        assert!(call.contains("Dpkg::Use-Pty=0"));
        // Nothing can ask a question, and the package cannot be taken for an option.
        assert!(call.contains("Dpkg::Options::=--force-confold"));
        assert!(call.ends_with(" -- linux-image-7.3.0-11-generic"), "{call}");
        // What apt printed reaches the caller.
        assert_eq!(log, ["Setting up the kernel ...", "Warning: a warning"]);
    }

    #[test]
    fn downloads_the_same_without_installing() {
        let mut system = FakeSystem::new("");
        let changer = |system: &FakeSystem| {
            let new = kernel("7.3.0-11-generic");
            AptChanger::new(system, RUNNING, &downloads()).download(&new, &mut |_| {})
        };
        assert_eq!(changer(&system), Ok(()));
        let call = &system.real_calls()[0];
        assert!(
            call.starts_with("apt-get install --download-only --no-remove "),
            "{call}"
        );
        assert!(call.ends_with(" -- linux-image-7.3.0-11-generic"), "{call}");

        system.apt_succeeds = false;
        assert!(matches!(changer(&system), Err(DownloadError::Failed(_))));
    }

    #[test]
    fn never_uses_packages_of_another_time() {
        let folder = std::env::temp_dir().join(format!("kua-downloads-{}", std::process::id()));
        let old = folder.join("old.deb");
        let put_old = || {
            fs::create_dir_all(&folder).unwrap();
            fs::write(&old, "damaged").unwrap();
        };
        let system = FakeSystem::new("");
        let changer = AptChanger::new(&system, RUNNING, &folder);
        let new = kernel("7.3.0-11-generic");
        put_old();
        changer.download(&new, &mut |_| {}).unwrap();
        assert!(!old.exists());
        // Nothing is left after the installation either.
        put_old();
        changer.install(&new, &mut |_| {}).unwrap();
        assert!(!folder.exists());
        // Both use the folder, and not the cache of `apt`.
        let option = format!(" -o Dir::Cache::archives={} ", folder.display());
        let calls = system.real_calls();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call.contains(&option)), "{calls:?}");
    }

    #[test]
    fn installs_what_the_running_kernel_has_too() {
        let mut system = FakeSystem::new(
            "linux-image-7.3.0-15-generic\tinstalled\n\
             linux-modules-extra-7.3.0-15-generic\tinstalled\n\
             linux-headers-7.3.0-15-generic\tinstalled\n\
             linux-headers-7.3.0-15\tinstalled\n\
             linux-tools-7.3.0-15-generic\tconfig-files\n\
             linux-modules-nvidia-580-7.3.0-15-generic\tinstalled\n",
        );
        // The driver is not offered for this kernel.
        system.policy = "linux-modules-extra-7.3.0-11-generic:\n        500 http://archive main\n\
                         linux-headers-7.3.0-11-generic:\n        500 http://archive main\n"
            .to_string();
        AptChanger::new(&system, RUNNING, &downloads())
            .install(&kernel("7.3.0-11-generic"), &mut |_| {})
            .unwrap();

        // Only the packages of the kernel itself that are really installed count.
        assert!(system.calls.borrow().contains(
            &"apt-cache policy linux-image-7.3.0-11-generic linux-modules-extra-7.3.0-11-generic \
              linux-headers-7.3.0-11-generic linux-modules-nvidia-580-7.3.0-11-generic"
                .to_string()
        ));
        let call = &system.real_calls()[0];
        assert!(
            call.ends_with(
                " -- linux-image-7.3.0-11-generic linux-modules-extra-7.3.0-11-generic \
                 linux-headers-7.3.0-11-generic"
            ),
            "{call}"
        );
    }

    #[test]
    fn installs_a_kernel_of_the_backports_with_what_it_needs_from_there() {
        let mut system = FakeSystem::new("linux-headers-7.3.0-15-generic\tinstalled\n");
        system.policy = ["linux-image", "linux-headers"]
            .map(|kind| {
                format!(
                    "{kind}-7.3.8-1-generic:\n  Candidate: 7.3.8-1\n  Version table:\n\
                     \x20    7.3.8-1 100\n        100 http://archive trixie-backports/main\n"
                )
            })
            .concat();
        AptChanger::new(&system, RUNNING, &downloads())
            .install(&kernel("7.3.8-1-generic"), &mut |_| {})
            .unwrap();
        let call = &system.real_calls()[0];
        assert!(
            call.ends_with(
                " -- linux-image-7.3.8-1-generic/trixie-backports \
                 linux-headers-7.3.8-1-generic/trixie-backports"
            ),
            "{call}"
        );
    }

    #[test]
    fn an_installation_that_fails_is_an_error() {
        let mut system = FakeSystem::new("");
        system.apt_succeeds = false;
        let error = AptChanger::new(&system, RUNNING, &downloads())
            .install(&kernel("7.3.0-11-generic"), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("apt-get failed"), "{error}");
    }

    #[test]
    fn an_installation_that_did_not_happen_is_an_error() {
        // `apt-get` exited well, but the package is not there.
        let mut system = FakeSystem::new("");
        system.status = Some("config-files");
        let error = AptChanger::new(&system, RUNNING, &downloads())
            .install(&kernel("7.3.0-11-generic"), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("is not installed"), "{error}");
    }

    const LISTING: &str = "\
linux-image-7.3.0-9-generic\tinstalled
linux-modules-7.3.0-9-generic\tinstalled
linux-modules-extra-7.3.0-9-generic\tconfig-files
linux-headers-7.3.0-9-generic\tinstalled
linux-headers-7.3.0-9\tinstalled
linux-image-7.3.0-19-generic\tinstalled
linux-modules-7.3.0-19-generic\tinstalled
linux-image-7.3.0-9-lowlatency\tinstalled
linux-image-generic\tinstalled
linux-libc-dev\tinstalled
linux-firmware\tinstalled
linux-headers-7.3.0-9-gcp\tnot-installed
";

    #[test]
    fn removes_the_kernel_and_what_belongs_only_to_it() {
        let mut system = FakeSystem::new(LISTING);
        system.simulation = "Purg linux-image-7.3.0-9-generic [7.3.0-9.9]\n\
                             Purg linux-modules-7.3.0-9-generic [7.3.0-9.9]\n"
            .to_string();
        system.status = None;
        AptChanger::new(&system, RUNNING, &downloads())
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap();

        let calls = system.real_calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(
            call.starts_with("apt-get purge -o DPkg::Lock::Timeout=0 -y "),
            "{call}"
        );
        // This kernel only: not the other ones, the metapackage or the shared headers.
        assert!(
            call.ends_with(
                " -- linux-headers-7.3.0-9-generic linux-image-7.3.0-9-generic \
                 linux-modules-7.3.0-9-generic linux-modules-extra-7.3.0-9-generic"
            ),
            "{call}"
        );
    }

    #[test]
    fn does_not_touch_the_neighbour_with_a_longer_number() {
        // `7.3.0-9` must not take `7.3.0-19`.
        let mut system = FakeSystem::new(LISTING);
        system.status = None;
        AptChanger::new(&system, RUNNING, &downloads())
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap();
        let calls = system.real_calls();
        assert!(!calls[0].contains("7.3.0-19"), "{}", calls[0]);
    }

    #[test]
    fn refuses_a_removal_that_takes_other_packages_with_it() {
        // The newest kernel, which `linux-image-generic` depends on.
        let mut system = FakeSystem::new(LISTING);
        system.simulation = "Purg linux-image-7.3.0-19-generic [7.3.0-19.19]\n\
                             Remv linux-image-generic [7.3.0.19.19]\n\
                             Remv linux-generic [7.3.0.19.19]\n"
            .to_string();
        let error = AptChanger::new(&system, RUNNING, &downloads())
            .remove(&kernel("7.3.0-19-generic"), &mut |_| {})
            .unwrap_err();
        assert!(
            error.contains("linux-image-generic, linux-generic"),
            "{error}"
        );
        assert!(error.contains("nothing was changed"));
        // Only the simulation ran.
        assert!(system.real_calls().is_empty(), "{:?}", system.real_calls());
    }

    #[test]
    fn refuses_to_remove_a_kernel_that_is_not_installed() {
        let system = FakeSystem::new(LISTING);
        let error = AptChanger::new(&system, RUNNING, &downloads())
            .remove(&kernel("7.3.0-8-generic"), &mut |_| {})
            .unwrap_err();
        assert_eq!(error, "that kernel is not installed");
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn a_removal_that_did_not_happen_is_an_error() {
        let system = FakeSystem::new(LISTING);
        // dpkg still says it is installed.
        let error = AptChanger::new(&system, RUNNING, &downloads())
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("still installed"), "{error}");
    }

    #[test]
    fn the_simulation_comes_between_waiting_and_the_real_removal() {
        let mut system = FakeSystem::new(LISTING);
        system.status = None;
        AptChanger::new(&system, RUNNING, &downloads())
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap();
        let calls = system.calls.borrow();
        let kinds: Vec<&str> = lines_of(&calls)
            .into_iter()
            .map(|call| call.split(' ').take(2).collect::<Vec<_>>())
            .map(|words| match words[..] {
                ["apt-get", "check"] => "wait",
                ["apt-get", "-s"] => "simulate",
                ["apt-get", _] => "real",
                _ => "query",
            })
            .collect();
        assert_eq!(kinds, ["wait", "query", "simulate", "real", "query"]);
    }
}
