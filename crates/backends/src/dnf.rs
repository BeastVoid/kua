//! Kernels on Fedora, with `dnf5`.

use std::path::Path;
use std::time::Duration;

use kua_core::{Backend, BackendError, InstallPlan, InstallSize, Kernel, KernelVersion};

use crate::apt::checked;
use crate::dnf_plan::Plan;
use crate::{CommandRunner, SystemRunner};

// Absolute paths, so that `PATH` cannot replace the programs.
pub(crate) const DNF: &str = "/usr/bin/dnf5";
pub(crate) const RPM: &str = "/usr/bin/rpm";

/// The first list of packages is a big download.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The package that has the image of a kernel, for each flavour.
const IMAGES: [(&str, &str); 2] = [("", "kernel-core"), ("debug", "kernel-debug-core")];

/// The packages of one kernel, by what follows `kernel` or `kernel-debug`. The first one is
/// the metapackage. Others with the same version, such as `kernel-tools`, belong to no kernel.
const KINDS: [&str; 8] = [
    "",
    "-core",
    "-modules",
    "-modules-core",
    "-modules-extra",
    "-modules-internal",
    "-devel",
    "-devel-matched",
];

/// Many versions of a kernel package can be installed, so its name does not tell which.
/// This is the form that `rpm` and `dnf5` print and take.
const RPM_NAME: &str = "%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}\\n";

/// Installing a kernel makes `dnf5` remove the oldest one when there are more than
/// `installonly_limit`, which is 3. With 0 there is no limit. A dependency must not be
/// downgraded either.
pub(crate) const INSTALL_OPTIONS: [&str; 2] =
    ["--setopt=installonly_limit=0", "--setopt=allow_downgrade=0"];
/// `dnf5` also removes the dependencies that nothing needs any more, unless told otherwise.
pub(crate) const REMOVE_OPTION: &str = "--setopt=clean_requirements_on_remove=0";

/// Whether `dnf` is version 5. Version 4, of RHEL 10 and older, has other options and output.
pub(crate) fn is_dnf5() -> bool {
    Path::new("/usr/bin/dnf")
        .canonicalize()
        .is_ok_and(|program| program == Path::new(DNF))
}

#[derive(Debug, Clone)]
pub struct DnfBackend<R = SystemRunner> {
    runner: R,
}

impl Default for DnfBackend {
    fn default() -> Self {
        Self::new(SystemRunner::default().with_timeout(TIMEOUT))
    }
}

impl<R: CommandRunner> DnfBackend<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }
}

impl<R: CommandRunner> Backend for DnfBackend<R> {
    fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
        let args = ["-qa", "--qf", RPM_NAME, "--", IMAGES[0].1, IMAGES[1].1];
        let output = checked(RPM, self.runner.run(RPM, &args)?)?;
        Ok(newest_first(&output))
    }

    fn available(&self) -> Result<Vec<Kernel>, BackendError> {
        let ask = |cache: &str| {
            let format = "%{name}-%{version}-%{release}.%{arch}\\n";
            let args = [
                "repoquery",
                cache,
                "--available",
                "--qf",
                format,
                "--",
                IMAGES[0].1,
                IMAGES[1].1,
            ];
            checked(DNF, self.runner.run(DNF, &args)?)
        };
        // Each user has an own copy of the package lists, and Fedora only offers the newest
        // update. Without a refresh, root may not know a kernel that the user sees. If that
        // fails, as without a network, the old lists are better than none.
        let output = ask("--refresh").or_else(|_| ask("--cacheonly"))?;
        Ok(newest_first(&output))
    }

    fn flavour(&self, kernel: &Kernel) -> String {
        split(&kernel.package).map_or_else(String::new, |(flavour, _)| flavour.to_string())
    }

    fn is_running(&self, kernel: &Kernel, release: &str) -> bool {
        release_of(&kernel.package).as_deref() == Some(release)
    }

    fn install_plan(
        &self,
        kernel: &Kernel,
        release: &str,
    ) -> Result<Option<InstallPlan>, BackendError> {
        let packages = to_install(&self.runner, kernel, release)?;
        let plan = simulate_install(&self.runner, &packages)?;
        // Nothing to install if it is there already.
        if !plan.install.contains(&kernel.package) {
            return Ok(None);
        }

        let format = "%{downloadsize} %{installsize}\\n";
        let mut args = vec!["repoquery", "--cacheonly", "--available", "--qf", format];
        args.push("--");
        args.extend(plan.install.iter().map(String::as_str));
        let sizes = checked(DNF, self.runner.run(DNF, &args)?)?;
        Ok(Some(InstallPlan {
            size: sum_sizes(&sizes)?,
            upgrades: plan.upgrade,
        }))
    }

    fn needed_by(&self, kernel: &Kernel) -> Result<Vec<String>, BackendError> {
        Ok(to_remove(&self.runner, kernel)?.others)
    }
}

/// The flavour of an image package, and its version, release and architecture. `None` for
/// other packages.
fn split(package: &str) -> Option<(&'static str, &str)> {
    IMAGES.iter().find_map(|(flavour, image)| {
        let version = package.strip_prefix(image)?.strip_prefix('-')?;
        version
            .starts_with(|c: char| c.is_ascii_digit())
            .then_some((*flavour, version))
    })
}

/// The `uname -r` value of an image package, such as `7.3.11-300.fc45.x86_64+debug`.
pub(crate) fn release_of(package: &str) -> Option<String> {
    Some(match split(package)? {
        ("", version) => version.to_string(),
        (flavour, version) => format!("{version}+{flavour}"),
    })
}

/// The packages that a kernel can have, in the order of [`KINDS`].
fn kinds_of(package: &str) -> Vec<String> {
    let Some((flavour, version)) = split(package) else {
        return Vec::new();
    };
    let dash = if flavour.is_empty() { "" } else { "-" };
    KINDS
        .iter()
        .map(|kind| format!("kernel{dash}{flavour}{kind}-{version}"))
        .collect()
}

fn newest_first(output: &str) -> Vec<Kernel> {
    let mut kernels: Vec<Kernel> = output
        .lines()
        .filter_map(|package| {
            Some(Kernel {
                package: package.to_string(),
                version: KernelVersion::parse(&release_of(package)?)?,
            })
        })
        .collect();
    kernels.sort_by(|a, b| b.version.cmp(&a.version));
    // Two repositories can offer the same one.
    kernels.dedup();
    kernels
}

/// The installed packages that belong only to the kernel of the image `package`: its own
/// ones, and the drivers that `akmods` built for it, whose names have its release, as in
/// `kmod-nvidia-7.3.11-300.fc45.x86_64-<version of the driver>`.
fn packages_of(runner: &dyn CommandRunner, package: &str) -> Result<Vec<String>, BackendError> {
    let args = ["-qa", "--qf", RPM_NAME, "--", "kernel*", "kmod-*"];
    let installed = checked(RPM, runner.run(RPM, &args)?)?;
    let kinds = kinds_of(package);
    let release = format!("-{}-", release_of(package).unwrap_or_default());
    let mut own: Vec<String> = installed
        .lines()
        .filter(|name| {
            kinds.iter().any(|kind| kind == name)
                || name.starts_with("kmod-") && name.contains(&release)
        })
        .map(String::from)
        .collect();
    own.sort();
    Ok(own)
}

/// The packages to install for `kernel`: its image, and what the running kernel has besides
/// its own, if the repositories offer it for this one. The image alone lacks most drivers.
/// If `dnf5` did not install the running kernel, the metapackage brings them.
pub(crate) fn to_install(
    runner: &dyn CommandRunner,
    kernel: &Kernel,
    running: &str,
) -> Result<Vec<String>, BackendError> {
    let version = running.split('+').next().unwrap_or_default();
    let image = IMAGES
        .iter()
        .map(|(_, image)| format!("{image}-{version}"))
        .find(|package| release_of(package).as_deref() == Some(running))
        .unwrap_or_default();
    let present = packages_of(runner, &image)?;
    let mut wanted = kinds_of(&kernel.package);
    if present.contains(&image) {
        let mut own = kinds_of(&image).into_iter();
        wanted.retain(|_| own.next().is_some_and(|name| present.contains(&name)));
    } else {
        wanted.truncate(1);
    }
    wanted.retain(|name| *name != kernel.package);
    // It has no files, only what pulls the headers in. Nobara keeps one for all kernels, so
    // an older kernel would downgrade it, and that is refused.
    if KernelVersion::parse(running).is_some_and(|running| kernel.version < running) {
        wanted.retain(|name| !name.contains("-devel-matched-"));
    }

    let mut packages = vec![kernel.package.clone()];
    if wanted.is_empty() {
        return Ok(packages);
    }
    let format = "%{name}-%{version}-%{release}.%{arch}\\n";
    let mut args = vec!["repoquery", "--cacheonly", "--available", "--qf", format];
    args.push("--");
    args.extend(wanted.iter().map(String::as_str));
    let offered = checked(DNF, runner.run(DNF, &args)?)?;
    packages.extend(
        wanted
            .into_iter()
            .filter(|name| offered.lines().any(|line| line == name)),
    );
    Ok(packages)
}

/// Simulates an installation. It is an error if it would remove or downgrade anything.
pub(crate) fn simulate_install(
    runner: &dyn CommandRunner,
    packages: &[String],
) -> Result<Plan, BackendError> {
    let mut args = vec!["install", "--assumeno", "--cacheonly"];
    args.extend(INSTALL_OPTIONS);
    args.push("--");
    args.extend(packages.iter().map(String::as_str));
    let plan = simulate(runner, &args)?;
    if plan.remove.is_empty() {
        Ok(plan)
    } else {
        Err(BackendError::Command {
            program: DNF.to_string(),
            message: format!("it would also remove {}", plan.remove.join(", ")),
        })
    }
}

/// What a removal takes.
pub(crate) struct Removal {
    /// The kernel and the packages that belong only to it.
    pub own: Vec<String>,
    /// Packages that would go too, as they need one of those.
    pub others: Vec<String>,
}

/// Simulates the removal of `kernel`. It waits for another `dnf5` that is running.
pub(crate) fn to_remove(
    runner: &dyn CommandRunner,
    kernel: &Kernel,
) -> Result<Removal, BackendError> {
    let own = packages_of(runner, &kernel.package)?;
    // Without the protection `dnf5` also tells what needs the running kernel. The safety
    // checks refuse that one, and the real removal keeps the protection.
    let unprotected = "--setopt=protect_running_kernel=0";
    let mut args = vec!["remove", "--assumeno", REMOVE_OPTION, unprotected, "--"];
    args.extend(own.iter().map(String::as_str));
    let plan = simulate(runner, &args)?;
    let mut others = plan.remove;
    // A removal has nothing to install.
    others.extend(plan.install);
    others.retain(|name| !own.contains(name));
    Ok(Removal { own, others })
}

/// Runs `dnf5` with `--assumeno`. It exits with an error both when the answer is no and when
/// the change is not possible, so its list of changes tells which.
fn simulate(runner: &dyn CommandRunner, args: &[&str]) -> Result<Plan, BackendError> {
    let output = runner.run(DNF, args)?;
    if let Some(plan) = Plan::parse(&output.stdout) {
        return Ok(plan);
    }
    // It succeeds if there is nothing to do.
    checked(DNF, output).map(|_| Plan::default())
}

/// Adds up lines with a download and an installed size, in bytes. What is offered twice is
/// counted twice, so this is an upper bound.
fn sum_sizes(output: &str) -> Result<InstallSize, BackendError> {
    let mut total = InstallSize {
        download: 0,
        installed: 0,
    };
    for line in output.lines() {
        let sizes = line.split_once(' ').and_then(|(download, installed)| {
            Some((download.parse().ok()?, installed.parse().ok()?))
        });
        let (download, installed): (u64, u64) =
            sizes.ok_or_else(|| BackendError::Parse(line.to_string()))?;
        total.download = total.download.saturating_add(download);
        total.installed = total.installed.saturating_add(installed);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use crate::CommandOutput;

    use super::*;

    const RUNNING: &str = "7.2.11-300.fc45.x86_64";
    const NEW: &str = "kernel-core-7.3.11-300.fc45.x86_64";

    /// Answers a command that has all the words of one of the entries, and remembers it.
    struct FakeRunner {
        answers: Vec<(&'static [&'static str], CommandOutput)>,
        calls: RefCell<Vec<String>>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, _program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            self.calls.borrow_mut().push(args.join(" "));
            let answer = self
                .answers
                .iter()
                .find(|(words, _)| words.iter().all(|word| args.contains(word)));
            Ok(answer
                .unwrap_or_else(|| panic!("unexpected {args:?}"))
                .1
                .clone())
        }
    }

    fn backend(answers: Vec<(&'static [&'static str], CommandOutput)>) -> DnfBackend<FakeRunner> {
        DnfBackend::new(FakeRunner {
            answers,
            calls: RefCell::default(),
        })
    }

    fn output(success: bool, stdout: &str, stderr: &str) -> CommandOutput {
        CommandOutput {
            success,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    fn ok(stdout: &str) -> CommandOutput {
        output(true, stdout, "")
    }

    /// `--assumeno` ends with an error also when the change is possible.
    fn simulated(stdout: &str) -> CommandOutput {
        output(false, stdout, "Operation aborted by the user.")
    }

    fn kernel(package: &str) -> Kernel {
        newest_first(package).remove(0)
    }

    fn packages(kernels: &[Kernel]) -> Vec<&str> {
        kernels.iter().map(|k| k.package.as_str()).collect()
    }

    /// From Fedora 45: `rpm -qa` for `kernel*` and `kmod-*`.
    const INSTALLED: &str = "\
kmod-libs-34.2-6.fc45.x86_64
kernel-core-7.2.11-300.fc45.x86_64
kernel-modules-core-7.2.11-300.fc45.x86_64
kernel-modules-7.2.11-300.fc45.x86_64
kernel-modules-extra-7.2.11-300.fc45.x86_64
kernel-tools-libs-7.2.11-300.fc45.x86_64
kernel-tools-7.2.11-300.fc45.x86_64
kernel-headers-7.3.3-300.fc45.x86_64
kernel-7.2.11-300.fc45.x86_64
";

    #[test]
    fn lists_offered_kernels_newest_first() {
        let backend = backend(vec![(
            &["--refresh"],
            ok("kernel-core-7.2.11-300.fc45.x86_64\n\
                kernel-core-7.3.11-300.fc45.x86_64\n\
                kernel-core-7.3.11-300.fc45.x86_64\n\
                kernel-debug-core-7.2.11-300.fc45.x86_64\n"),
        )]);
        let kernels = backend.available().unwrap();
        assert_eq!(
            packages(&kernels),
            [
                NEW,
                "kernel-debug-core-7.2.11-300.fc45.x86_64",
                "kernel-core-7.2.11-300.fc45.x86_64",
            ]
        );
        assert_eq!(kernels[0].version.to_string(), "7.3.11-300.fc45.x86_64");
        // Not the same version as the normal one, which can be installed next to it.
        assert_eq!(
            kernels[1].version.to_string(),
            "7.2.11-300.fc45.x86_64+debug"
        );
    }

    #[test]
    fn uses_the_old_lists_without_a_network() {
        let answers: Vec<(&'static [&'static str], _)> = vec![
            (&["--refresh"], output(false, "", "Usable URL not found")),
            (&["--cacheonly"], ok(NEW)),
        ];
        assert_eq!(packages(&backend(answers).available().unwrap()), [NEW]);

        let failed = || output(false, "", "no cache");
        let answers: Vec<(&'static [&'static str], _)> =
            vec![(&["--refresh"], failed()), (&["--cacheonly"], failed())];
        assert!(backend(answers).available().is_err());
    }

    #[test]
    fn only_images_are_kernels() {
        let other = "kernel-modules-core-7.3.11-300.fc45.x86_64\n\
                     kernel-7.3.11-300.fc45.x86_64\n\
                     kernel-uki-virt-7.3.11-300.fc45.x86_64\n\
                     kernel-core-uname-r\n\
                     kernel-cachyos-core-7.3.11-1.fc45.x86_64\n";
        assert!(newest_first(other).is_empty());
    }

    #[test]
    fn tells_the_running_kernel_from_its_debug_build() {
        let backend = backend(Vec::new());
        let normal = kernel("kernel-core-7.2.11-300.fc45.x86_64");
        let debug = kernel("kernel-debug-core-7.2.11-300.fc45.x86_64");
        assert_eq!(backend.flavour(&normal), "");
        assert_eq!(backend.flavour(&debug), "debug");
        assert!(backend.is_running(&normal, RUNNING));
        assert!(!backend.is_running(&debug, RUNNING));
        assert!(backend.is_running(&debug, "7.2.11-300.fc45.x86_64+debug"));
        assert!(!backend.is_running(&normal, "7.2.11-300.fc45.x86_64+debug"));
    }

    #[test]
    fn installs_what_the_running_kernel_has_too() {
        let backend = backend(vec![
            (&["-qa"], ok(INSTALLED)),
            // `kernel-modules-extra` is not offered.
            (
                &["repoquery"],
                ok(
                    "kernel-7.3.11-300.fc45.x86_64\nkernel-modules-7.3.11-300.fc45.x86_64\n\
                    kernel-modules-core-7.3.11-300.fc45.x86_64\n",
                ),
            ),
        ]);
        assert_eq!(
            to_install(&backend.runner, &kernel(NEW), RUNNING).unwrap(),
            [
                NEW,
                "kernel-7.3.11-300.fc45.x86_64",
                "kernel-modules-7.3.11-300.fc45.x86_64",
                "kernel-modules-core-7.3.11-300.fc45.x86_64"
            ]
        );
        // The tools are no part of a kernel, and there are no headers to match.
        let calls = backend.runner.calls.borrow();
        assert!(calls[1].contains("kernel-modules-extra-7.3.11"));
        assert!(!calls[1].contains("tools") && !calls[1].contains("devel"));
    }

    #[test]
    fn an_older_kernel_does_not_downgrade_the_package_for_the_headers() {
        // From Nobara 44.
        let running = "7.3.8-201.nobara.fc44.x86_64";
        let installed = format!(
            "kernel-core-{running}\nkernel-devel-{running}\nkernel-devel-matched-{running}\n"
        );
        let packages_for = |release: &str| {
            let devel = format!("kernel-devel-{release}");
            let matched = format!("kernel-devel-matched-{release}");
            let offered = format!("{devel}\n{matched}\n");
            let backend = backend(vec![
                (&["-qa"], ok(&installed)),
                (&["repoquery"], ok(&offered)),
            ]);
            let kernel = kernel(&format!("kernel-core-{release}"));
            let packages = to_install(&backend.runner, &kernel, running).unwrap();
            assert_eq!(packages[..2], [kernel.package, devel]);
            packages.contains(&matched)
        };
        assert!(packages_for("7.3.10-200.nobara.fc44.x86_64"));
        assert!(!packages_for("7.2.11-200.nobara.fc44.x86_64"));
    }

    #[test]
    fn a_debug_kernel_gets_its_own_packages() {
        let debug = "kernel-debug-7.3.11-300.fc45.x86_64\n\
                     kernel-debug-modules-7.3.11-300.fc45.x86_64\n";
        let backend = backend(vec![(&["-qa"], ok(INSTALLED)), (&["repoquery"], ok(debug))]);
        let image = "kernel-debug-core-7.3.11-300.fc45.x86_64";
        let packages = to_install(&backend.runner, &kernel(image), RUNNING).unwrap();
        assert_eq!(packages[0], image);
        assert_eq!(packages[1..].join("\n") + "\n", debug);
    }

    #[test]
    fn a_custom_running_kernel_still_gives_the_drivers() {
        let backend = backend(vec![
            (&["-qa"], ok(INSTALLED)),
            (&["repoquery"], ok("kernel-7.3.11-300.fc45.x86_64\n")),
        ]);
        assert_eq!(
            to_install(&backend.runner, &kernel(NEW), "7.3.0-custom").unwrap(),
            [NEW, "kernel-7.3.11-300.fc45.x86_64"]
        );
    }

    /// From Fedora 45, for `kernel` and `kernel-core`.
    const INSTALL: &str = "\
Package              Arch   Version           Repository      Size
Installing:
 kernel              x86_64 0:7.3.11-300.fc45 updates      0.0   B
 kernel-core         x86_64 0:7.3.11-300.fc45 updates    102.6 MiB
 kernel-modules      x86_64 0:7.3.11-300.fc45 updates     80.4 MiB
Installing dependencies:
 kernel-modules-core x86_64 0:7.3.11-300.fc45 updates     52.5 MiB

Transaction Summary:
 Installing:         4 packages

";

    fn plan_with(simulation: CommandOutput) -> Result<Option<InstallPlan>, BackendError> {
        let sizes = "254885 0\n22219337 107557419\n86417601 84321856\n56685893 55012600\n";
        let backend = backend(vec![
            (&["-qa"], ok("")),
            (&["install", "--assumeno"], simulation),
            (&["%{downloadsize} %{installsize}\\n"], ok(sizes)),
            (&["repoquery"], ok("")),
        ]);
        let plan = backend.install_plan(&kernel(NEW), RUNNING);
        let calls = backend.runner.calls.borrow();
        let call = calls.iter().find(|c| c.starts_with("install")).unwrap();
        assert!(call.contains("--setopt=installonly_limit=0"), "{call}");
        assert!(call.ends_with(&format!(" -- {NEW}")), "{call}");
        plan
    }

    #[test]
    fn asks_what_an_installation_does() {
        assert_eq!(
            plan_with(simulated(INSTALL)),
            Ok(Some(InstallPlan {
                size: InstallSize {
                    download: 254_885 + 22_219_337 + 86_417_601 + 56_685_893,
                    installed: 107_557_419 + 84_321_856 + 55_012_600,
                },
                upgrades: Vec::new(),
            }))
        );
        assert_eq!(plan_with(ok("Nothing to do.\n")), Ok(None));
    }

    #[test]
    fn an_installation_that_removes_or_fails_is_an_error() {
        // What `dnf5` does when there are more kernels than `installonly_limit`.
        let eviction = INSTALL.replace(
            "Installing:\n",
            "Removing:\n kernel-core x86_64 0:6.19.10-300.fc44 <unknown> 98.5 MiB\nInstalling:\n",
        );
        let error = plan_with(simulated(&eviction)).unwrap_err().to_string();
        assert!(
            error.contains("kernel-core-6.19.10-300.fc44.x86_64"),
            "{error}"
        );

        let failed = output(false, "", "Failed to resolve the transaction:");
        let error = plan_with(failed).unwrap_err().to_string();
        assert!(error.contains("Failed to resolve"), "{error}");
    }

    #[test]
    fn a_removal_takes_the_drivers_built_for_the_kernel() {
        let installed = "kernel-core-7.3.11-300.fc45.x86_64\n\
             kernel-7.3.11-300.fc45.x86_64\n\
             kernel-devel-7.3.11-300.fc45.x86_64\n\
             kernel-tools-7.3.11-300.fc45.x86_64\n\
             kernel-core-7.3.1-300.fc45.x86_64\n\
             kernel-debug-core-7.3.11-300.fc45.x86_64\n\
             kmod-nvidia-7.3.11-300.fc45.x86_64-620.85.02-1.fc45.x86_64\n\
             kmod-nvidia-7.3.1-300.fc45.x86_64-620.85.02-1.fc45.x86_64\n\
             kmod-nvidia-7.3.11-300.fc45.x86_64+debug-620.85.02-1.fc45.x86_64\n\
             kmod-libs-34.2-6.fc45.x86_64\n";
        let backend = backend(vec![(&["-qa"], ok(installed))]);
        assert_eq!(
            packages_of(&backend.runner, NEW).unwrap(),
            [
                "kernel-7.3.11-300.fc45.x86_64",
                NEW,
                "kernel-devel-7.3.11-300.fc45.x86_64",
                "kmod-nvidia-7.3.11-300.fc45.x86_64-620.85.02-1.fc45.x86_64"
            ]
        );
    }

    #[test]
    fn tells_which_packages_need_a_kernel() {
        // From Fedora 45, for its only kernel.
        let simulation = "\
Package                    Arch   Version           Repository      Size
Removing:
 kernel-core                x86_64 0:7.2.11-300.fc45 <unknown>  101.3 MiB
Removing dependent packages:
 kernel                     x86_64 0:7.2.11-300.fc45 <unknown>    0.0   B
 virtualbox-guest-additions x86_64 0:7.2.16-1.fc45   <unknown>    2.6 MiB

Transaction Summary:
 Removing:                  3 packages
";
        let backend = backend(vec![
            (&["-qa"], ok(INSTALLED)),
            (&["remove", "--assumeno"], simulated(simulation)),
        ]);
        let kernel = kernel("kernel-core-7.2.11-300.fc45.x86_64");
        assert_eq!(
            backend.needed_by(&kernel),
            Ok(vec![
                "virtualbox-guest-additions-7.2.16-1.fc45.x86_64".to_string()
            ])
        );
    }

    #[test]
    fn rejects_odd_sizes() {
        assert!(sum_sizes("1 2\nx 3\n").is_err());
        assert!(sum_sizes("1\n").is_err());
    }
}
