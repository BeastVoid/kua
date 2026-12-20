//! Kernels on Debian, Ubuntu and derived distros.

use std::collections::HashSet;

use kua_core::{Backend, BackendError, Family, Kernel, KernelVersion};

use crate::{CommandOutput, CommandRunner, SystemRunner};

// Absolute paths, so that `PATH` cannot replace the programs.
const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
const APT_CACHE: &str = "/usr/bin/apt-cache";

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
    fn family(&self) -> Family {
        Family::Apt
    }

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
        args.extend(names);
        let policy = checked(APT_CACHE, self.runner.run(APT_CACHE, &args)?)?;

        let offered = in_repositories(&policy);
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
}

fn checked(program: &str, output: CommandOutput) -> Result<String, BackendError> {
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
fn release_of(package: &str) -> Option<&str> {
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

fn newest_first(kernels: impl Iterator<Item = Kernel>) -> Vec<Kernel> {
    let mut kernels: Vec<Kernel> = kernels.collect();
    kernels.sort_by(|a, b| b.version.cmp(&a.version));
    kernels
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ("policy", ok(policy)),
        ]));
        assert_eq!(
            packages(&backend.available().unwrap()),
            ["linux-image-6.12.9+deb13-amd64"]
        );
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
    fn finds_the_running_kernel() {
        let backend = AptBackend::new(FakeRunner(Vec::new()));
        let unsigned = kernel("linux-image-unsigned-6.19.0-061900rc1-generic").unwrap();
        assert!(backend.is_running(&unsigned, "6.19.0-061900rc1-generic"));
        assert!(!backend.is_running(&unsigned, "7.3.0-15-generic"));
    }
}
