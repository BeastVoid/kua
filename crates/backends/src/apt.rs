//! Kernels on Debian, Ubuntu and derived distros.

use std::collections::HashSet;

use kua_core::{Backend, BackendError, InstallPlan, Kernel, KernelVersion};

use crate::apt_plan::{sum_sizes, Plan};
use crate::{CommandOutput, CommandRunner, SystemRunner};

// Absolute paths, so that `PATH` cannot replace the programs.
pub(crate) const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
const APT_CACHE: &str = "/usr/bin/apt-cache";
pub(crate) const APT_GET: &str = "/usr/bin/apt-get";

const PREFIX: &str = "linux-image-";

#[derive(Debug, Clone, Default)]
pub struct AptBackend<R = SystemRunner> {
    runner: R,
}

impl<R: CommandRunner> AptBackend<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }
}

impl<R: CommandRunner> Backend for AptBackend<R> {
    fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
        let format = "-f=${Package}\t${db:Status-Status}\n";
        let output = self
            .runner
            .run(DPKG_QUERY, &["-W", format, "linux-image-*"])?;
        // dpkg-query fails when no package matches the pattern.
        if !output.success && output.stderr.contains("no packages found") {
            return Ok(Vec::new());
        }
        let stdout = checked(DPKG_QUERY, output)?;

        Ok(newest_first(stdout.lines().filter_map(|line| {
            let (package, status) = line.split_once('\t')?;
            (status == "installed").then(|| kernel(package))?
        })))
    }

    fn available(&self) -> Result<Vec<Kernel>, BackendError> {
        let args = ["search", "--names-only", "^linux-image-"];
        let search = checked(APT_CACHE, self.runner.run(APT_CACHE, &args)?)?;
        let names: Vec<&str> = search
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| kernel(name).is_some())
            .collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }

        // The search also lists installed packages that no repository offers.
        let mut args = vec!["policy"];
        args.extend(&names);
        let policy = checked(APT_CACHE, self.runner.run(APT_CACHE, &args)?)?;
        let mut args = vec!["depends"];
        args.extend(&names);
        let depends = checked(APT_CACHE, self.runner.run(APT_CACHE, &args)?)?;

        let incomplete = incomplete(&depends);
        let mut offered = in_repositories(&policy);
        offered.retain(|name| !incomplete.contains(name));
        let signed: HashSet<&str> = offered
            .iter()
            .copied()
            .filter(|name| !is_unsigned(name))
            .filter_map(release_of)
            .collect();
        // Unsigned builds fail with Secure Boot, so prefer the signed one.
        Ok(newest_first(
            offered
                .iter()
                .copied()
                .filter(|name| {
                    !is_unsigned(name) || release_of(name).is_some_and(|r| !signed.contains(r))
                })
                .filter_map(kernel),
        ))
    }

    fn flavour(&self, kernel: &Kernel) -> String {
        // The flavour starts at the first part that begins with a letter,
        // as in `7.3.0-15-azure-fde` or `6.12.9+deb13-cloud-amd64`.
        let release = release_of(&kernel.package).unwrap_or_default();
        release
            .split('-')
            .skip(1)
            .skip_while(|part| {
                !part.starts_with(|c: char| c.is_ascii_alphabetic()) || part.starts_with("rc")
            })
            .collect::<Vec<_>>()
            .join("-")
    }

    fn is_running(&self, kernel: &Kernel, release: &str) -> bool {
        release_of(&kernel.package) == Some(release)
    }

    fn install_plan(
        &self,
        kernel: &Kernel,
        release: &str,
    ) -> Result<Option<InstallPlan>, BackendError> {
        let packages = to_install(&self.runner, kernel, release)?;
        // A simulation: nothing is installed, and root is not needed.
        let mut args = vec!["-s", "install", "--no-remove", "--"];
        args.extend(packages.iter().map(String::as_str));
        let output = checked(APT_GET, self.runner.run(APT_GET, &args)?)?;
        let plan = Plan::parse(&output);
        // Nothing to install if apt thinks it is there already.
        if !plan.install.contains(&kernel.package) {
            return Ok(None);
        }

        // The packages with what they need: modules, and drivers built for the kernel.
        let mut args = vec!["show", "--no-all-versions"];
        args.extend(plan.install.iter().map(String::as_str));
        let sizes = checked(APT_CACHE, self.runner.run(APT_CACHE, &args)?)?;
        Ok(Some(InstallPlan {
            size: sum_sizes(&sizes),
            upgrades: plan.upgrade,
        }))
    }

    fn needed_by(&self, kernel: &Kernel) -> Result<Vec<String>, BackendError> {
        Ok(to_remove(&self.runner, kernel)?.others)
    }
}

/// The packages that belong to the kernel `release`, and whether each is installed and not
/// just has old configuration files. They are the ones whose name ends with it, such as
/// `linux-image-<release>` and `linux-modules-<release>`. Packages for a whole series, such
/// as `linux-headers-7.3.0-9`, are shared by flavours, and are not among them.
fn packages_of(
    runner: &dyn CommandRunner,
    release: &str,
) -> Result<Vec<(String, bool)>, BackendError> {
    let format = "-f=${Package}\t${db:Status-Status}\n";
    let output = runner.run(DPKG_QUERY, &["-W", format, "linux-*"])?;
    let ending = format!("-{release}");
    Ok(checked(DPKG_QUERY, output)?
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(name, status)| *status != "not-installed" && name.ends_with(&ending))
        .map(|(name, status)| (name.to_string(), status == "installed"))
        .collect())
}

/// The packages to install for `kernel`: its image, and what the running kernel has besides
/// its own, if the repositories offer it for this one. The image alone can lack drivers
/// (`linux-modules-extra-*`), ZFS, and the headers that DKMS drivers are built with. Only
/// the metapackages, which always belong to the newest kernel, depend on those.
///
/// They are given as `apt-get install` takes them, see [`with_suite`].
pub(crate) fn to_install(
    runner: &dyn CommandRunner,
    kernel: &Kernel,
    running: &str,
) -> Result<Vec<String>, BackendError> {
    let release = release_of(&kernel.package).unwrap_or_default();
    let wanted: Vec<String> = packages_of(runner, running)?
        .iter()
        .filter(|(name, installed)| *installed && !name.starts_with(PREFIX))
        .filter_map(|(name, _)| name.strip_suffix(running))
        .map(|kind| format!("{kind}{release}"))
        .collect();
    let mut args = vec!["policy", kernel.package.as_str()];
    args.extend(wanted.iter().map(String::as_str));
    let policy = checked(APT_CACHE, runner.run(APT_CACHE, &args)?)?;
    let mut packages = vec![with_suite(&kernel.package, &policy)];
    packages.extend(
        in_repositories(&policy)
            .iter()
            .filter(|name| **name != kernel.package)
            .map(|name| with_suite(name, &policy)),
    );
    Ok(packages)
}

/// What a removal takes.
pub(crate) struct Removal {
    /// The kernel and the packages that belong only to it.
    pub own: Vec<String>,
    /// Packages that would go too, as they need one of those. It happens when the kernel is
    /// the newest, and a metapackage such as `linux-image-generic` depends on it.
    pub others: Vec<String>,
}

/// Simulates the removal of `kernel`.
pub(crate) fn to_remove(
    runner: &dyn CommandRunner,
    kernel: &Kernel,
) -> Result<Removal, BackendError> {
    let release = release_of(&kernel.package).unwrap_or_default();
    let mut own: Vec<String> = packages_of(runner, release)?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    own.sort();

    let mut args = vec!["-s", "purge", "--"];
    args.extend(own.iter().map(String::as_str));
    let output = checked(APT_GET, runner.run(APT_GET, &args)?)?;
    let mut others = Plan::parse(&output).remove;
    others.retain(|name| !own.contains(name));
    Ok(Removal { own, others })
}

pub(crate) fn checked(program: &str, output: CommandOutput) -> Result<String, BackendError> {
    if output.success {
        Ok(output.stdout)
    } else {
        Err(BackendError::Command {
            program: program.to_string(),
            message: output.stderr.trim().to_string(),
        })
    }
}

/// The `uname -r` value of a kernel image package.
pub(crate) fn release_of(package: &str) -> Option<&str> {
    let release = package.strip_prefix(PREFIX)?;
    // Ubuntu names mainline and some other builds `linux-image-unsigned-*`.
    let release = release.strip_prefix("unsigned-").unwrap_or(release);
    Some(release.strip_suffix("-unsigned").unwrap_or(release))
}

fn is_unsigned(package: &str) -> bool {
    package.starts_with("linux-image-unsigned-") || package.ends_with("-unsigned")
}

/// `None` for metapackages, debug symbols and other packages.
fn kernel(package: &str) -> Option<Kernel> {
    let release = release_of(package)?;
    if release.ends_with("-dbg") || release.ends_with("-dbgsym") {
        return None;
    }
    Some(Kernel {
        package: package.to_string(),
        // Metapackages such as `linux-image-generic` have no version.
        version: KernelVersion::parse(release)?,
    })
}

/// Names from `apt-cache policy` output that have a source besides dpkg.
fn in_repositories(policy: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut current = None;
    for line in policy.lines() {
        if !line.starts_with(' ') {
            current = line.strip_suffix(':');
            continue;
        }
        // Source lines are `<priority> <location> ...`.
        let mut words = line.split_whitespace();
        let is_source = words.next().is_some_and(|w| w.parse::<i32>().is_ok());
        let location = words.next();
        if is_source && location.is_some_and(|l| l != "/var/lib/dpkg/status") {
            names.extend(current.take());
        }
    }
    names
}

/// Kernels from `apt-cache depends` output that nobody can install, as a package of the same
/// release is gone. Debian leaves such old kernels in its backports. `apt-cache` puts names
/// that no package has in `<>`, but some of those are only an alternative of another one.
fn incomplete(depends: &str) -> HashSet<&str> {
    let mut names = HashSet::new();
    let mut current = "";
    for line in depends.lines() {
        if !line.starts_with([' ', '|']) {
            current = line;
            continue;
        }
        let missing = line
            .strip_prefix("  Depends: <")
            .and_then(|rest| rest.strip_suffix('>'));
        if missing.is_some_and(|name| {
            release_of(current).is_some_and(|release| name.ends_with(&format!("-{release}")))
        }) {
            names.insert(current);
        }
    }
    names
}

/// The priority of a normal source. `apt` only takes packages from lower ones, such as the
/// backports of Debian, if they are asked for.
const NORMAL_PRIORITY: i32 = 500;

/// Adds the suite to a package that comes from a source of low priority, as in
/// `linux-image-7.3.8+deb13-amd64/trixie-backports`. Then `apt-get` takes from there what
/// the package needs too, and nothing else. Without it, the installation fails if the
/// kernel needs a newer `linux-base`. The option `-t` is no replacement, as it also moves
/// the metapackages of the kernel to that suite.
fn with_suite(name: &str, policy: &str) -> String {
    let mut lines = policy
        .lines()
        .skip_while(|line| line.strip_suffix(':') != Some(name))
        .skip(1)
        .take_while(|line| line.starts_with(' '));
    let candidate = lines
        .find_map(|line| line.trim().strip_prefix("Candidate: "))
        .unwrap_or_default();
    // The sources of a version follow it: `<priority> <location> <suite>/<component> ...`.
    let sources = lines
        .skip_while(|line| {
            let version = line.trim().trim_start_matches("*** ");
            version.split(' ').next() != Some(candidate)
        })
        .skip(1)
        .map_while(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?.parse::<i32>().ok()?, words.nth(1)))
        });
    // A repository without suites has `./` or a folder there.
    match sources.max_by_key(|(priority, _)| *priority) {
        Some((priority, Some(place))) if priority < NORMAL_PRIORITY => match place.rsplit_once('/')
        {
            Some((suite, component)) if !suite.is_empty() && !component.is_empty() => {
                format!("{name}/{suite}")
            }
            _ => name.to_string(),
        },
        _ => name.to_string(),
    }
}

/// Newest first, with one entry for each release: the signed package if there are both.
fn newest_first(kernels: impl Iterator<Item = Kernel>) -> Vec<Kernel> {
    let mut kernels: Vec<Kernel> = kernels.collect();
    // The sort is stable, and `false` (signed) comes before `true`.
    kernels.sort_by_key(|k| is_unsigned(&k.package));
    kernels.sort_by(|a, b| b.version.cmp(&a.version));
    let mut seen = HashSet::new();
    kernels.retain(|k| seen.insert(release_of(&k.package).unwrap_or_default().to_string()));
    kernels
}

#[cfg(test)]
mod tests {
    use kua_core::InstallSize;

    use super::*;

    const RUNNING: &str = "7.3.0-15-generic";

    /// Answers each command according to its first argument.
    struct FakeRunner(Vec<(&'static str, CommandOutput)>);

    impl CommandRunner for FakeRunner {
        fn run(&self, _program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let answer = self.0.iter().find(|(first, _)| *first == args[0]);
            Ok(answer.expect("unexpected command").1.clone())
        }
    }

    fn ok(stdout: &str) -> CommandOutput {
        CommandOutput {
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn failed(stderr: &str) -> CommandOutput {
        CommandOutput {
            success: false,
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    /// Output of `apt-cache policy` for a package with one version.
    fn offer(name: &str, version: &str, source: &str) -> String {
        let priority = source.split(' ').next().unwrap();
        format!(
            "{name}:\n  Installed: (none)\n  Candidate: {version}\n  Version table:\n\
             \x20    {version} {priority}\n        {source} amd64 Packages\n"
        )
    }

    fn packages(kernels: &[Kernel]) -> Vec<&str> {
        kernels.iter().map(|k| k.package.as_str()).collect()
    }

    #[test]
    fn lists_installed_kernels_newest_first() {
        let dpkg = "linux-image-7.3.0-9-generic\tinstalled\n\
                    linux-image-7.3.0-15-generic\tinstalled\n\
                    linux-image-7.2.0-1-generic\tconfig-files\n\
                    linux-image-generic\tinstalled\n";
        let backend = AptBackend::new(FakeRunner(vec![("-W", ok(dpkg))]));
        assert_eq!(
            packages(&backend.installed().unwrap()),
            [
                "linux-image-7.3.0-15-generic",
                "linux-image-7.3.0-9-generic"
            ]
        );
    }

    #[test]
    fn lists_a_kernel_once_when_both_builds_are_installed() {
        let dpkg = "linux-image-unsigned-7.3.0-15-generic\tinstalled\n\
                    linux-image-7.3.0-15-generic\tinstalled\n\
                    linux-image-7.3.0-15-aws\tinstalled\n\
                    linux-image-6.12.9-amd64-unsigned\tinstalled\n";
        let backend = AptBackend::new(FakeRunner(vec![("-W", ok(dpkg))]));
        let found = backend.installed().unwrap();
        let mut found = packages(&found);
        found.sort();
        // Another flavour of the same version is another kernel.
        assert_eq!(
            found,
            [
                "linux-image-6.12.9-amd64-unsigned",
                "linux-image-7.3.0-15-aws",
                "linux-image-7.3.0-15-generic"
            ]
        );
    }

    #[test]
    fn accepts_a_system_without_kernel_packages() {
        let output = failed("dpkg-query: no packages found matching linux-image-*");
        let backend = AptBackend::new(FakeRunner(vec![("-W", output)]));
        assert_eq!(backend.installed(), Ok(Vec::new()));
    }

    #[test]
    fn reports_failed_commands() {
        let backend = AptBackend::new(FakeRunner(vec![("search", failed("broken"))]));
        assert!(matches!(
            backend.available(),
            Err(BackendError::Command { .. })
        ));
    }

    #[test]
    fn lists_only_kernels_offered_by_a_repository() {
        let search = "linux-image-6.12.9+deb13-amd64 - Linux 6.12\n\
                      linux-image-6.12.9+deb13-amd64-dbg - symbols\n\
                      linux-image-6.1.0-9-amd64 - Linux 6.1\n\
                      linux-image-amd64 - metapackage\n";
        let policy = "linux-image-6.12.9+deb13-amd64:\n\
                      \x20 Installed: (none)\n\
                      \x20 Candidate: 6.12.9-1\n\
                      \x20 Version table:\n\
                      \x20    6.12.9-1 500\n\
                      \x20       500 http://deb.debian.org/debian trixie/main\n\
                      linux-image-6.1.0-9-amd64:\n\
                      \x20 Installed: 6.1.27-1\n\
                      \x20 Candidate: 6.1.27-1\n\
                      \x20 Version table:\n\
                      \x20*** 6.1.27-1 100\n\
                      \x20       100 /var/lib/dpkg/status\n";
        let backend = AptBackend::new(FakeRunner(vec![
            ("search", ok(search)),
            ("depends", ok("")),
            ("policy", ok(policy)),
        ]));
        assert_eq!(
            packages(&backend.available().unwrap()),
            ["linux-image-6.12.9+deb13-amd64"]
        );
    }

    #[test]
    fn hides_kernels_that_lack_a_package() {
        // From LMDE 7.
        let depends = "linux-image-7.1.13+deb13-amd64
  PreDepends: linux-base
 |Depends: initramfs-tools
  Depends: <linux-initramfs-tool>
    dracut
  Depends: <linux-base-7.1.13+deb13-amd64>
  Depends: linux-binary-7.1.13+deb13-amd64
  Breaks: <fwupdate>
linux-image-7.2.6+deb13-amd64
  PreDepends: linux-base
 |Depends: initramfs-tools
  Depends: <linux-initramfs-tool>
    dracut
  Depends: linux-base-7.2.6+deb13-amd64
  Suggests: <linux-doc-7.2>
";
        let names = [
            "linux-image-7.1.13+deb13-amd64",
            "linux-image-7.2.6+deb13-amd64",
        ];
        let policy = names.map(|name| offer(name, "1", BACKPORTS)).concat();
        let backend = AptBackend::new(FakeRunner(vec![
            ("search", ok(&names.join(" - Linux\n"))),
            ("policy", ok(&policy)),
            ("depends", ok(depends)),
        ]));
        assert_eq!(packages(&backend.available().unwrap()), [names[1]]);
    }

    #[test]
    fn hides_unsigned_builds_that_have_a_signed_one() {
        let names = "linux-image-7.3.0-15-generic - signed\n\
                     linux-image-unsigned-7.3.0-15-generic - unsigned\n\
                     linux-image-unsigned-7.4.0-1-generic - unsigned only\n";
        let policy: String = names
            .lines()
            .map(|line| line.split(' ').next().unwrap())
            .map(|name| format!("{name}:\n        500 http://archive main\n"))
            .collect();
        let backend = AptBackend::new(FakeRunner(vec![
            ("search", ok(names)),
            ("depends", ok("")),
            ("policy", ok(&policy)),
        ]));
        assert_eq!(
            packages(&backend.available().unwrap()),
            [
                "linux-image-unsigned-7.4.0-1-generic",
                "linux-image-7.3.0-15-generic"
            ]
        );
    }

    #[test]
    fn reads_the_flavour() {
        let backend = AptBackend::new(FakeRunner(Vec::new()));
        for (package, flavour) in [
            ("linux-image-7.3.0-15-generic", "generic"),
            ("linux-image-unsigned-7.3.0-1005-azure-fde", "azure-fde"),
            ("linux-image-6.12.9+deb13-cloud-amd64", "cloud-amd64"),
            ("linux-image-7.4.0-rc1-amd64", "amd64"),
        ] {
            assert_eq!(backend.flavour(&kernel(package).unwrap()), flavour);
        }
    }

    #[test]
    fn asks_what_an_installation_does() {
        let policy = offer("linux-image-7.3.0-11-generic", "7.3.0-11.12", ARCHIVE);
        let simulation = "Inst linux-tools-common [7.3.0-9.9] (7.3.0-11.12 Ubuntu [amd64])\n\
                          Inst linux-modules-7.3.0-11-generic (7.3.0-11.12 Ubuntu [amd64])\n\
                          Inst linux-image-7.3.0-11-generic (7.3.0-11.12 Ubuntu [amd64])\n";
        let show = "Package: linux-modules-7.3.0-11-generic\nInstalled-Size: 100\nSize: 2000\n\n\
                    Package: linux-image-7.3.0-11-generic\nInstalled-Size: 50\nSize: 1000\n";
        let backend = AptBackend::new(FakeRunner(vec![
            ("-W", ok("")),
            ("policy", ok(&policy)),
            ("-s", ok(simulation)),
            ("show", ok(show)),
        ]));
        let kernel = kernel("linux-image-7.3.0-11-generic").unwrap();
        assert_eq!(
            backend.install_plan(&kernel, RUNNING),
            Ok(Some(InstallPlan {
                size: InstallSize {
                    download: 3000,
                    installed: 150 * 1024
                },
                upgrades: vec!["linux-tools-common".to_string()],
            }))
        );
    }

    #[test]
    fn an_installed_kernel_has_nothing_to_install() {
        // The simulation has nothing to install, so there is no size.
        let backend = AptBackend::new(FakeRunner(vec![
            ("-W", ok("")),
            ("policy", ok("")),
            ("-s", ok("0 upgraded, 0 newly installed\n")),
        ]));
        let kernel = kernel("linux-image-7.3.0-11-generic").unwrap();
        assert_eq!(backend.install_plan(&kernel, RUNNING), Ok(None));
    }

    #[test]
    fn a_failed_simulation_is_an_error() {
        let backend = AptBackend::new(FakeRunner(vec![
            ("-W", ok("")),
            ("policy", ok("")),
            ("-s", failed("E: Unable to correct")),
        ]));
        let kernel = kernel("linux-image-7.3.0-11-generic").unwrap();
        assert!(matches!(
            backend.install_plan(&kernel, RUNNING),
            Err(BackendError::Command { .. })
        ));
    }

    const ARCHIVE: &str = "500 http://archive.ubuntu.com/ubuntu stonking-updates/main";
    const BACKPORTS: &str = "100 https://deb.debian.org/debian trixie-backports/main";

    #[test]
    fn names_the_suite_of_a_source_with_low_priority() {
        let policy = [
            offer("linux-image-6.12.9+deb13-amd64", "6.12.9-1", ARCHIVE),
            offer(
                "linux-image-7.3.8+deb13-amd64",
                "7.3.8-1~bpo13+1",
                BACKPORTS,
            ),
            // A repository without suites cannot be named.
            offer(
                "linux-image-7.4.0-local",
                "7.4.0-1",
                "100 file:/srv/kernels ./",
            ),
        ]
        .concat();
        for (name, expected) in [
            (
                "linux-image-6.12.9+deb13-amd64",
                "linux-image-6.12.9+deb13-amd64",
            ),
            (
                "linux-image-7.3.8+deb13-amd64",
                "linux-image-7.3.8+deb13-amd64/trixie-backports",
            ),
            ("linux-image-7.4.0-local", "linux-image-7.4.0-local"),
            ("linux-image-unknown", "linux-image-unknown"),
        ] {
            assert_eq!(with_suite(name, &policy), expected);
        }
    }

    #[test]
    fn only_the_sources_of_the_candidate_count() {
        // From LMDE 7, where the stable version is the candidate.
        let policy = "linux-base:
  Installed: 4.12.1
  Candidate: 4.12.1
  Version table:
     4.17~bpo13+1 100
        100 https://deb.debian.org/debian trixie-backports/main amd64 Packages
 *** 4.12.1 500
        500 https://deb.debian.org/debian trixie/main amd64 Packages
        100 /var/lib/dpkg/status
";
        assert_eq!(with_suite("linux-base", policy), "linux-base");
        let policy = policy.replace("Candidate: 4.12.1", "Candidate: 4.17~bpo13+1");
        assert_eq!(
            with_suite("linux-base", &policy),
            "linux-base/trixie-backports"
        );
    }

    #[test]
    fn tells_which_packages_need_a_kernel() {
        let simulation = "Purg linux-image-7.3.0-15-generic [7.3.0-15.15]\n\
                          Purg linux-image-generic [7.3.0-15.15]\n";
        let backend = AptBackend::new(FakeRunner(vec![
            ("-W", ok("linux-image-7.3.0-15-generic\tinstalled\n")),
            ("-s", ok(simulation)),
        ]));
        let kernel = kernel("linux-image-7.3.0-15-generic").unwrap();
        assert_eq!(
            backend.needed_by(&kernel),
            Ok(vec!["linux-image-generic".to_string()])
        );
    }

    #[test]
    fn finds_the_running_kernel() {
        let backend = AptBackend::new(FakeRunner(Vec::new()));
        let unsigned = kernel("linux-image-unsigned-6.19.0-061900rc1-generic").unwrap();
        assert!(backend.is_running(&unsigned, "6.19.0-061900rc1-generic"));
        assert!(!backend.is_running(&unsigned, "7.3.0-15-generic"));
    }
}
