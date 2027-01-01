//! Kernels on Fedora, with `dnf5`.

use std::path::Path;
use std::time::{Duration, Instant};

use kua_core::{Backend, BackendError, InstallPlan, InstallSize, Kernel, KernelVersion};

use crate::apt::checked;
use crate::dnf_plan::Plan;
use crate::{CommandOutput, CommandRunner, SystemRunner};

// Absolute paths, so that `PATH` cannot replace the programs.
pub(crate) const DNF: &str = "/usr/bin/dnf5";
pub(crate) const RPM: &str = "/usr/bin/rpm";

/// The first list of packages is a big download.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// `dnf5` waits many minutes for a network that does not answer, whatever its settings say. So
/// what uses the network is stopped after a minute, if there is something else to try.
const LIMIT: &str = "/usr/bin/timeout";
const LIMIT_OPTIONS: [&str; 3] = ["--signal=INT", "--kill-after=5", "60"];
const LIMIT_TIME: Duration = Duration::from_secs(60);

/// Runs `dnf5` for a minute at most.
fn run_limited(runner: &dyn CommandRunner, args: &[&str]) -> Result<CommandOutput, BackendError> {
    let mut all = LIMIT_OPTIONS.to_vec();
    all.push(DNF);
    all.extend(args);
    let start = Instant::now();
    let output = runner.run(LIMIT, &all);
    if output.is_err() || start.elapsed() >= LIMIT_TIME {
        forget_unfinished(runner);
    }
    output
}

/// Runs `dnf5`, which the user can cancel.
fn run_dnf(runner: &dyn CommandRunner, args: &[&str]) -> Result<CommandOutput, BackendError> {
    let output = runner.run(DNF, args);
    if output.is_err() {
        forget_unfinished(runner);
    }
    output
}

/// Cleans up after a `dnf5` that was stopped. It can leave half of a file that it makes from the
/// lists of packages, and then every `dnf5` fails until the next refresh. It makes the file again
/// from what was downloaded.
pub(crate) fn forget_unfinished(runner: &dyn CommandRunner) {
    // If this fails too, the next refresh helps.
    let _ = runner.run_anyway(DNF, &["clean", "dbcache"]);
}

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

impl DnfBackend {
    pub fn for_system(runner: SystemRunner) -> Self {
        Self::new(runner.with_timeout(TIMEOUT))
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
        let ask = |cache: &str, limited: bool| {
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
            let run = if limited { run_limited } else { run_dnf };
            checked(DNF, run(&self.runner, &args)?)
        };
        // Each user has an own copy of the package lists, and Fedora only offers the newest
        // update. Without a refresh, root may not know a kernel that the user sees. If that
        // fails, as without a network, the old lists are better than none. Without old ones, the
        // download gets all the time it needs.
        let output = ask("--refresh", true)
            .or_else(|_| ask("--cacheonly", false))
            .or_else(|_| ask("--refresh", false))?;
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
        let sizes = checked(DNF, run_dnf(&self.runner, &args)?)?;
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
    // An older kernel would downgrade it, and that is refused.
    if KernelVersion::parse(running).is_some_and(|running| kernel.version < running) {
        wanted.retain(|name| !is_shared(name));
    }

    let mut packages = vec![kernel.package.clone()];
    if wanted.is_empty() {
        return Ok(packages);
    }
    let format = "%{name}-%{version}-%{release}.%{arch}\\n";
    let mut args = vec!["repoquery", "--cacheonly", "--available", "--qf", format];
    args.push("--");
    args.extend(wanted.iter().map(String::as_str));
    let offered = checked(DNF, run_dnf(runner, &args)?)?;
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
    /// The shared package of another kernel, which takes the place of the one in `own`.
    pub moved: Option<String>,
}

/// Whether it is `kernel-devel-matched` or the one of the debug kernels. It has no files, only
/// what brings the headers of each new kernel. All kernels share one, so another kernel must get
/// it when its own is removed. On Nobara `akmods` even needs it.
fn is_shared(name: &str) -> bool {
    name.contains("-devel-matched-")
}

/// The arguments that remove `own`, and install `moved` in the same step.
pub(crate) fn removal_args<'a>(
    options: &[&'a str],
    own: &'a [String],
    moved: Option<&'a str>,
) -> Vec<&'a str> {
    let own = own.iter().map(String::as_str);
    let mut args = vec![if moved.is_some() { "do" } else { "remove" }];
    args.extend(options);
    args.push(REMOVE_OPTION);
    if let Some(package) = moved {
        args.extend([INSTALL_OPTIONS[0], "--action=remove"]);
        args.extend(own.filter(|name| !is_shared(name)));
        args.extend(["--action=install", package]);
    } else {
        args.push("--");
        args.extend(own);
    }
    args
}

/// The shared package for the newest other kernel of the same flavour that has its headers, if
/// `own` has one.
fn to_move(
    runner: &dyn CommandRunner,
    kernel: &Kernel,
    own: &[String],
) -> Result<Option<String>, BackendError> {
    if !own.iter().any(|name| is_shared(name)) {
        return Ok(None);
    }
    let args = ["-qa", "--qf", RPM_NAME, "--", "kernel*"];
    let installed = checked(RPM, runner.run(RPM, &args)?)?;
    let flavour = |package: &str| split(package).map(|(flavour, _)| flavour);
    Ok(newest_first(&installed)
        .iter()
        .filter(|other| other.package != kernel.package)
        .filter(|other| flavour(&other.package) == flavour(&kernel.package))
        .find_map(|other| {
            // The last ones of `KINDS`.
            let [.., headers, shared] = &kinds_of(&other.package)[..] else {
                return None;
            };
            let has_headers = installed.lines().any(|name| name == headers);
            has_headers.then(|| shared.clone())
        }))
}

/// Simulates the removal of `kernel`. It waits for another `dnf5` that is running.
pub(crate) fn to_remove(
    runner: &dyn CommandRunner,
    kernel: &Kernel,
) -> Result<Removal, BackendError> {
    let own = packages_of(runner, &kernel.package)?;
    if let Some(package) = to_move(runner, kernel, &own)? {
        let args = removal_args(&SIMULATED_REMOVAL, &own, Some(&package));
        // It needs the lists of packages. If it does not work, the kernel can go without it.
        let plan = match run_limited(runner, &args) {
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            output => output.and_then(plan_of),
        };
        if plan.is_ok_and(|plan| others_of(plan, &own, Some(&package)).is_empty()) {
            return Ok(Removal {
                own,
                others: Vec::new(),
                moved: Some(package),
            });
        }
    }
    to_remove_only(runner, own)
}

/// Simulates the removal of the packages `own` of a kernel, without a change of others.
pub(crate) fn to_remove_only(
    runner: &dyn CommandRunner,
    own: Vec<String>,
) -> Result<Removal, BackendError> {
    let plan = simulate(runner, &removal_args(&SIMULATED_REMOVAL, &own, None))?;
    Ok(Removal {
        others: others_of(plan, &own, None),
        own,
        moved: None,
    })
}

/// Downloads the shared package before a removal, as that must not wait for the network. The lists
/// of packages of the simulation are used.
pub(crate) fn download_moved(runner: &dyn CommandRunner, own: &[String], package: &str) -> bool {
    let options = ["--downloadonly", "-y", "--setopt=cacheonly=metadata"];
    let args = removal_args(&options, own, Some(package));
    run_limited(runner, &args).is_ok_and(|output| output.success)
}

/// Without the protection `dnf5` also tells what needs the running kernel. The safety checks
/// refuse that one, and the real removal keeps the protection.
const SIMULATED_REMOVAL: [&str; 2] = ["--assumeno", "--setopt=protect_running_kernel=0"];

/// What a removal of `own` would change besides them and `moved`.
fn others_of(plan: Plan, own: &[String], moved: Option<&String>) -> Vec<String> {
    let mut others = plan.remove;
    // A removal has nothing else to install.
    others.extend(plan.install);
    others.retain(|name| !own.contains(name) && Some(name) != moved);
    others
}

fn simulate(runner: &dyn CommandRunner, args: &[&str]) -> Result<Plan, BackendError> {
    plan_of(run_dnf(runner, args)?)
}

/// What `dnf5` printed with `--assumeno`. It exits with an error both when the answer is no and
/// when the change is not possible, so its list of changes tells which.
fn plan_of(output: CommandOutput) -> Result<Plan, BackendError> {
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
        let offline = backend(answers);
        assert_eq!(packages(&offline.available().unwrap()), [NEW]);
        // A network that does not answer must not hold it for long.
        let calls = offline.runner.calls.borrow();
        assert!(calls[0].starts_with("--signal=INT --kill-after=5 60 /usr/bin/dnf5 repoquery"));
        assert_eq!(calls.len(), 2);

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

    /// From Nobara 44, where `akmods` needs the only `kernel-devel-matched`.
    const SHARED: &str = "\
kernel-core-7.3.8-201.nobara.fc44.x86_64
kernel-devel-7.3.8-201.nobara.fc44.x86_64
kernel-core-7.3.10-200.nobara.fc44.x86_64
kernel-devel-7.3.10-200.nobara.fc44.x86_64
kernel-devel-matched-7.3.10-200.nobara.fc44.x86_64
kernel-core-7.3.9-200.nobara.fc44.x86_64
";
    const BLOCKED: &str = "\
Removing:
 kernel-core          x86_64 0:7.3.10-200.nobara.fc44 nobara 29.7 MiB
 kernel-devel         x86_64 0:7.3.10-200.nobara.fc44 nobara 88.8 MiB
 kernel-devel-matched x86_64 0:7.3.10-200.nobara.fc44 nobara  0.0   B
Removing dependent packages:
 kernel-core          x86_64 0:7.3.8-201.nobara.fc44  nobara 29.7 MiB

Transaction Summary:
";
    const MOVED: &str = "\
Removing:
 kernel-core          x86_64 0:7.3.10-200.nobara.fc44 nobara 29.7 MiB
 kernel-devel         x86_64 0:7.3.10-200.nobara.fc44 nobara 88.8 MiB
Downgrading:
 kernel-devel-matched x86_64 0:7.3.8-201.nobara.fc44  nobara  0.0   B
   replacing kernel-devel-matched x86_64 0:7.3.10-200.nobara.fc44 nobara 0.0 B

Transaction Summary:
";

    #[test]
    fn gives_the_shared_package_to_another_kernel() {
        let remove = |moving: CommandOutput| {
            let backend = backend(vec![
                (&["-qa"], ok(SHARED)),
                (&["remove", "--assumeno"], simulated(BLOCKED)),
                (&["do", "--assumeno"], moving),
            ]);
            let kernel = kernel("kernel-core-7.3.10-200.nobara.fc44.x86_64");
            let removal = to_remove(&backend.runner, &kernel).unwrap();
            let calls = backend.runner.calls.borrow();
            // 7.3.9 is newer, but has no headers.
            assert!(
                calls[2].ends_with(
                    "--action=remove kernel-core-7.3.10-200.nobara.fc44.x86_64 \
                     kernel-devel-7.3.10-200.nobara.fc44.x86_64 \
                     --action=install kernel-devel-matched-7.3.8-201.nobara.fc44.x86_64"
                ),
                "{calls:?}"
            );
            removal
        };
        let removal = remove(simulated(MOVED));
        assert!(removal.others.is_empty());
        let moved = "kernel-devel-matched-7.3.8-201.nobara.fc44.x86_64";
        assert_eq!(removal.moved.as_deref(), Some(moved));

        // It is not offered any more, or something else would change too.
        let more = MOVED.replace(
            "Downgrading:",
            " bash x86_64 0:5.3-1 nobara 1.0 B\nDowngrading:",
        );
        for answer in [output(false, "", "No match for argument"), simulated(&more)] {
            let removal = remove(answer);
            assert_eq!(removal.others, ["kernel-core-7.3.8-201.nobara.fc44.x86_64"]);
            assert_eq!(removal.moved, None);
        }
    }

    #[test]
    fn debug_kernels_share_a_package_too() {
        let debug = |version: &str| format!("kernel-debug-devel-matched-{version}.fc45.x86_64");
        let installed = SHARED.to_string()
            + &["7.3.11-300", "7.2.11-300"]
                .map(|v| {
                    format!(
                        "kernel-debug-core-{v}.fc45.x86_64\nkernel-debug-devel-{v}.fc45.x86_64\n"
                    )
                })
                .concat()
            + &debug("7.3.11-300");
        let offered = debug("7.2.11-300");
        let backend = backend(vec![
            (&["-qa"], ok(&installed)),
            (&["repoquery"], ok(&offered)),
        ]);
        let new = kernel("kernel-debug-core-7.3.11-300.fc45.x86_64");
        let own = packages_of(&backend.runner, &new.package).unwrap();
        // Not the package of the normal kernels.
        assert_eq!(to_move(&backend.runner, &new, &own).unwrap(), Some(offered));

        let old = kernel("kernel-debug-core-7.2.11-300.fc45.x86_64");
        let running = "7.3.11-300.fc45.x86_64+debug";
        let packages = to_install(&backend.runner, &old, running).unwrap();
        assert_eq!(packages, [old.package]);
    }

    /// `dnf5` is stopped in the middle, as by the user.
    struct Stopped(RefCell<Vec<String>>);

    impl CommandRunner for Stopped {
        fn run(&self, _program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            self.0.borrow_mut().push(args.join(" "));
            Err(BackendError::Cancelled)
        }
    }

    #[test]
    fn cleans_up_after_a_stopped_command() {
        let backend = DnfBackend::new(Stopped(RefCell::default()));
        assert_eq!(backend.available(), Err(BackendError::Cancelled));
        let calls = backend.runner.0.borrow();
        assert!(calls[0].contains("repoquery --refresh"));
        assert_eq!(calls[1], "clean dbcache");
        assert_eq!(calls.last().unwrap(), "clean dbcache");
    }

    #[test]
    fn rejects_odd_sizes() {
        assert!(sum_sizes("1 2\nx 3\n").is_err());
        assert!(sum_sizes("1\n").is_err());
    }
}
