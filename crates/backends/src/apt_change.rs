//! Installing and removing kernels with `apt-get`. Only the helper, which runs as root,
//! makes changes, and only after the safety checks allowed them.

use std::collections::HashSet;

use kua_core::Kernel;

use crate::apt::{checked, release_of, APT_GET};
use crate::apt_plan::Plan;
use crate::{CommandRunner, SystemRunner};

const DPKG_QUERY: &str = "/usr/bin/dpkg-query";

/// Options for every change. Nothing may ask a question, as nobody can answer, and an
/// old configuration file is kept instead of replaced. Another `apt` that holds the lock
/// is waited for, and not an error at once.
const COMMON: [&str; 6] = [
    "-y",
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
    "-o",
];
const LOCK_WAIT: &str = "DPkg::Lock::Timeout=120";

/// `apt-get` arguments. The packages come after `--`, so that no name can be an option.
fn arguments<'a>(before: &[&'a str], packages: &'a [String]) -> Vec<&'a str> {
    let mut args: Vec<&str> = before.to_vec();
    args.extend(COMMON);
    args.push(LOCK_WAIT);
    args.push("--");
    args.extend(packages.iter().map(String::as_str));
    args
}

#[derive(Debug, Clone, Default)]
pub struct AptChanger<R = SystemRunner> {
    runner: R,
}

impl<R: CommandRunner> AptChanger<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }

    /// Installs the kernel with what it depends on. `progress` gets each line `apt-get`
    /// prints.
    ///
    /// `--no-remove` makes `apt-get` give up instead of removing other packages.
    pub fn install(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let packages = [kernel.package.clone()];
        let args = arguments(&["install", "--no-remove"], &packages);
        self.run(&args, progress)?;
        self.require_state(&kernel.package, true)
    }

    /// Removes the kernel and the packages that belong only to it: its modules, its
    /// headers and so on. Before that, `apt-get` simulates it, and nothing happens if it
    /// would remove anything else. That is what happens when the kernel is the newest and
    /// a metapackage such as `linux-image-generic` depends on it.
    pub fn remove(&self, kernel: &Kernel, progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        let release =
            release_of(&kernel.package).ok_or("not the package of a kernel image".to_string())?;
        let own = self.packages_of(release)?;
        if !own.contains(&kernel.package) {
            return Err("that kernel is not installed".to_string());
        }
        let mut own: Vec<String> = own.into_iter().collect();
        own.sort();

        let args = arguments(&["-s", "purge"], &own);
        let output = self.runner.run(APT_GET, &args).map_err(|e| e.to_string())?;
        let plan = Plan::parse(&checked(APT_GET, output).map_err(|e| e.to_string())?);
        let others: Vec<&str> = plan
            .remove
            .iter()
            .map(String::as_str)
            .filter(|name| !own.iter().any(|own| own == name))
            .collect();
        if !others.is_empty() {
            return Err(format!(
                "apt would also remove {}, so nothing was changed",
                others.join(", ")
            ));
        }

        let args = arguments(&["purge"], &own);
        self.run(&args, progress)?;
        self.require_state(&kernel.package, false)
    }

    fn run(&self, args: &[&str], progress: &mut dyn FnMut(&str)) -> Result<(), String> {
        match self.runner.run_streaming(APT_GET, args, progress) {
            Ok(true) => Ok(()),
            Ok(false) => Err("apt-get failed, see the log".to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The installed packages that belong to the kernel `release`: the ones whose name
    /// ends with it, such as `linux-image-<release>` and `linux-modules-<release>`.
    /// Packages for a whole series, such as `linux-headers-7.3.0-9`, are shared by
    /// flavours, and stay.
    fn packages_of(&self, release: &str) -> Result<HashSet<String>, String> {
        let format = "-f=${Package}\t${db:Status-Status}\n";
        let output = self
            .runner
            .run(DPKG_QUERY, &["-W", format, "linux-*"])
            .map_err(|e| e.to_string())?;
        let stdout = checked(DPKG_QUERY, output).map_err(|e| e.to_string())?;
        let ending = format!("-{release}");

        Ok(stdout
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(name, status)| {
                *status != "not-installed" && name.starts_with("linux-") && name.ends_with(&ending)
            })
            .map(|(name, _)| name.to_string())
            .collect())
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

    use crate::CommandOutput;

    use super::*;

    /// Lets a test hand a runner to the changer and still look at it afterwards.
    impl<R: CommandRunner + ?Sized> CommandRunner for &R {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            (**self).run(program, args)
        }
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
                apt_succeeds: true,
                status: Some("installed"),
                calls: RefCell::default(),
            }
        }

        fn real_calls(&self) -> Vec<String> {
            let calls = self.calls.borrow();
            calls
                .iter()
                .filter(|call| call.starts_with("apt-get") && !call.contains(" -s "))
                .cloned()
                .collect()
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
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
        let changer = AptChanger::new(&system);
        changer
            .install(&kernel("7.3.0-11-generic"), &mut |line| {
                log.push(line.to_string())
            })
            .unwrap();

        let calls = system.real_calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(
            call.starts_with("apt-get install --no-remove -y "),
            "{call}"
        );
        // Nothing can ask a question, and the package cannot be taken for an option.
        assert!(call.contains("Dpkg::Options::=--force-confold"));
        assert!(call.ends_with(" -- linux-image-7.3.0-11-generic"), "{call}");
        // What apt printed reaches the caller.
        assert_eq!(log, ["Setting up the kernel ...", "Warning: a warning"]);
    }

    #[test]
    fn an_installation_that_fails_is_an_error() {
        let mut system = FakeSystem::new("");
        system.apt_succeeds = false;
        let error = AptChanger::new(&system)
            .install(&kernel("7.3.0-11-generic"), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("apt-get failed"), "{error}");
    }

    #[test]
    fn an_installation_that_did_not_happen_is_an_error() {
        // `apt-get` exited well, but the package is not there.
        let mut system = FakeSystem::new("");
        system.status = Some("config-files");
        let error = AptChanger::new(&system)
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
        AptChanger::new(&system)
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap();

        let calls = system.real_calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(call.starts_with("apt-get purge -y "), "{call}");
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
        AptChanger::new(&system)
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
        let error = AptChanger::new(&system)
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
        let error = AptChanger::new(&system)
            .remove(&kernel("7.3.0-8-generic"), &mut |_| {})
            .unwrap_err();
        assert_eq!(error, "that kernel is not installed");
        assert!(system.real_calls().is_empty());
    }

    #[test]
    fn a_removal_that_did_not_happen_is_an_error() {
        let system = FakeSystem::new(LISTING);
        // dpkg still says it is installed.
        let error = AptChanger::new(&system)
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("still installed"), "{error}");
    }

    #[test]
    fn the_simulation_comes_before_the_real_removal() {
        let mut system = FakeSystem::new(LISTING);
        system.status = None;
        AptChanger::new(&system)
            .remove(&kernel("7.3.0-9-generic"), &mut |_| {})
            .unwrap();
        let calls = system.calls.borrow();
        let kinds: Vec<&str> = lines_of(&calls)
            .into_iter()
            .map(|call| call.split(' ').take(2).collect::<Vec<_>>())
            .map(|words| match words[..] {
                ["apt-get", "-s"] => "simulate",
                ["apt-get", _] => "real",
                _ => "query",
            })
            .collect();
        assert_eq!(kinds, ["query", "simulate", "real", "query"]);
    }
}
