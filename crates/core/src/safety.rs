//! Rules that stop dangerous changes to the installed kernels.
//!
//! The checks only look at facts given to them, so they run without touching the system.

use std::fmt;

use crate::{Backend, Kernel};

const MIB: u64 = 1024 * 1024;

/// Free space needed for the kernel image and its initramfs.
pub const BOOT_SPACE: u64 = 200 * MIB;
/// Free space needed for the kernel modules and headers.
pub const ROOT_SPACE: u64 = 1024 * MIB;

/// Free space of the filesystems used by kernel packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpace {
    pub boot_free: u64,
    /// `false` when `/boot` is part of the root filesystem.
    pub boot_separate: bool,
    pub root_free: u64,
}

/// What is known about the system before a change.
#[derive(Debug, Clone)]
pub struct Facts {
    /// The value of `uname -r`.
    pub running_release: String,
    pub installed: Vec<Kernel>,
    pub disk: Option<DiskSpace>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation<'a> {
    Install(&'a Kernel),
    Remove(&'a Kernel),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mount {
    Boot,
    Root,
    /// `/boot` shares the root filesystem.
    BootAndRoot,
}

/// A reason to stop, or a reason to be careful.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Blocks: the running kernel cannot be removed.
    RunningKernel,
    /// Blocks: the kernel is not installed.
    NotInstalled,
    /// Blocks: no kernel would be left.
    LastKernel,
    /// Blocks: this version is already installed.
    AlreadyInstalled,
    /// Blocks: not enough free space.
    LowSpace {
        mount: Mount,
        free: u64,
        needed: u64,
    },
    /// Warns: only one kernel would be left, so there is no fallback.
    NoFallback,
    /// Warns: the kernel is of another flavour than the running one.
    OtherFlavour,
    /// Warns: the free space could not be read.
    SpaceUnknown,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RunningKernel => f.write_str("the running kernel cannot be removed"),
            Self::NotInstalled => f.write_str("the kernel is not installed"),
            Self::LastKernel => f.write_str("it would remove the last installed kernel"),
            Self::AlreadyInstalled => f.write_str("this version is already installed"),
            Self::LowSpace {
                mount,
                free,
                needed,
            } => {
                let place = match mount {
                    Mount::Boot => "/boot",
                    Mount::Root => "/",
                    Mount::BootAndRoot => "/ and /boot",
                };
                write!(
                    f,
                    "{place} has {} MiB free, {} MiB are needed",
                    free / MIB,
                    needed / MIB
                )
            }
            Self::NoFallback => f.write_str("only one kernel would be left, with no fallback"),
            Self::OtherFlavour => f.write_str("the flavour differs from the running kernel"),
            Self::SpaceUnknown => f.write_str("the free disk space could not be checked"),
        }
    }
}

/// The outcome of the checks.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub blocks: Vec<Problem>,
    pub warnings: Vec<Problem>,
}

impl Report {
    pub fn is_allowed(&self) -> bool {
        self.blocks.is_empty()
    }
}

pub fn check(backend: &dyn Backend, facts: &Facts, operation: Operation) -> Report {
    let mut report = Report::default();
    match operation {
        Operation::Install(kernel) => check_install(backend, facts, kernel, &mut report),
        Operation::Remove(kernel) => check_remove(backend, facts, kernel, &mut report),
    }
    report
}

fn check_remove(backend: &dyn Backend, facts: &Facts, kernel: &Kernel, report: &mut Report) {
    if !facts.installed.iter().any(|k| k.package == kernel.package) {
        report.blocks.push(Problem::NotInstalled);
        return;
    }
    if backend.is_running(kernel, &facts.running_release) {
        report.blocks.push(Problem::RunningKernel);
    }
    match facts.installed.len() - 1 {
        0 => report.blocks.push(Problem::LastKernel),
        1 => report.warnings.push(Problem::NoFallback),
        _ => {}
    }
}

fn check_install(backend: &dyn Backend, facts: &Facts, kernel: &Kernel, report: &mut Report) {
    // By version, as the installed package can be the unsigned build.
    if facts.installed.iter().any(|k| k.version == kernel.version) {
        report.blocks.push(Problem::AlreadyInstalled);
        return;
    }
    check_space(facts.disk, report);

    let running = facts
        .installed
        .iter()
        .find(|k| backend.is_running(k, &facts.running_release));
    if running.is_some_and(|r| backend.flavour(r) != backend.flavour(kernel)) {
        report.warnings.push(Problem::OtherFlavour);
    }
}

fn check_space(disk: Option<DiskSpace>, report: &mut Report) {
    let Some(disk) = disk else {
        report.warnings.push(Problem::SpaceUnknown);
        return;
    };
    let low = |mount, free, needed| {
        (free < needed).then_some(Problem::LowSpace {
            mount,
            free,
            needed,
        })
    };

    let problem = if disk.boot_separate {
        low(Mount::Boot, disk.boot_free, BOOT_SPACE)
            .or_else(|| low(Mount::Root, disk.root_free, ROOT_SPACE))
    } else {
        low(Mount::BootAndRoot, disk.root_free, BOOT_SPACE + ROOT_SPACE)
    };
    report.blocks.extend(problem);
}

#[cfg(test)]
mod tests {
    use crate::{BackendError, Family, KernelVersion};

    use super::*;

    /// Packages are named after their release, and the flavour follows the last `-`.
    struct FakeBackend;

    impl Backend for FakeBackend {
        fn family(&self) -> Family {
            Family::Apt
        }

        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn flavour(&self, kernel: &Kernel) -> String {
            kernel.package.rsplit('-').next().unwrap().to_string()
        }

        fn is_running(&self, kernel: &Kernel, release: &str) -> bool {
            kernel.package == release
        }
    }

    fn kernel(release: &str) -> Kernel {
        Kernel {
            package: release.to_string(),
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    fn facts(installed: &[&str]) -> Facts {
        Facts {
            running_release: "7.3.0-15-generic".to_string(),
            installed: installed.iter().map(|r| kernel(r)).collect(),
            disk: Some(DiskSpace {
                boot_free: 2048 * MIB,
                boot_separate: true,
                root_free: 20_000 * MIB,
            }),
        }
    }

    fn run(facts: &Facts, operation: Operation) -> Report {
        check(&FakeBackend, facts, operation)
    }

    const RUNNING: &str = "7.3.0-15-generic";
    const OLD: &str = "7.3.0-9-generic";
    const OLDER: &str = "7.3.0-8-generic";
    const NEW: &str = "7.3.0-16-generic";

    #[test]
    fn never_removes_the_running_kernel() {
        let facts = facts(&[RUNNING, OLD, OLDER]);
        let report = run(&facts, Operation::Remove(&kernel(RUNNING)));
        assert_eq!(report.blocks, [Problem::RunningKernel]);
        assert!(!report.is_allowed());
    }

    #[test]
    fn never_removes_the_last_kernel() {
        // A custom kernel is running, so the only installed one is not the running one.
        let mut facts = facts(&[OLD]);
        facts.running_release = "7.3.0-custom".to_string();
        let report = run(&facts, Operation::Remove(&kernel(OLD)));
        assert_eq!(report.blocks, [Problem::LastKernel]);
    }

    #[test]
    fn refuses_kernels_that_are_not_installed() {
        let facts = facts(&[RUNNING, OLD]);
        let report = run(&facts, Operation::Remove(&kernel(OLDER)));
        assert_eq!(report.blocks, [Problem::NotInstalled]);
    }

    #[test]
    fn warns_when_no_fallback_is_left() {
        let report = run(&facts(&[RUNNING, OLD]), Operation::Remove(&kernel(OLD)));
        assert!(report.is_allowed());
        assert_eq!(report.warnings, [Problem::NoFallback]);
    }

    #[test]
    fn allows_removing_an_old_kernel_with_others_left() {
        let facts = facts(&[RUNNING, OLD, OLDER]);
        assert_eq!(
            run(&facts, Operation::Remove(&kernel(OLD))),
            Report::default()
        );
    }

    #[test]
    fn allows_installing_a_new_kernel() {
        let report = run(&facts(&[RUNNING]), Operation::Install(&kernel(NEW)));
        assert_eq!(report, Report::default());
    }

    #[test]
    fn refuses_installed_versions_even_as_another_package() {
        let mut unsigned = kernel(OLD);
        unsigned.package = "linux-image-unsigned-7.3.0-9-generic".to_string();
        let report = run(&facts(&[RUNNING, OLD]), Operation::Install(&unsigned));
        assert_eq!(report.blocks, [Problem::AlreadyInstalled]);
    }

    #[test]
    fn warns_about_other_flavours() {
        let report = run(
            &facts(&[RUNNING]),
            Operation::Install(&kernel("7.3.0-1009-aws")),
        );
        assert!(report.is_allowed());
        assert_eq!(report.warnings, [Problem::OtherFlavour]);
    }

    #[test]
    fn needs_free_space_in_boot_and_root() {
        let mut facts = facts(&[RUNNING]);
        let install = Operation::Install(&NEW_KERNEL);

        facts.disk.as_mut().unwrap().boot_free = BOOT_SPACE - 1;
        let report = run(&facts, install);
        assert!(matches!(
            report.blocks[..],
            [Problem::LowSpace {
                mount: Mount::Boot,
                ..
            }]
        ));

        facts.disk = Some(DiskSpace {
            boot_free: BOOT_SPACE,
            boot_separate: true,
            root_free: ROOT_SPACE - 1,
        });
        let report = run(&facts, install);
        assert!(matches!(
            report.blocks[..],
            [Problem::LowSpace {
                mount: Mount::Root,
                ..
            }]
        ));

        facts.disk.as_mut().unwrap().root_free = ROOT_SPACE;
        assert!(run(&facts, install).is_allowed());
    }

    #[test]
    fn adds_the_spaces_when_boot_is_not_separate() {
        let mut facts = facts(&[RUNNING]);
        facts.disk = Some(DiskSpace {
            boot_free: ROOT_SPACE,
            boot_separate: false,
            root_free: ROOT_SPACE,
        });
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert!(matches!(
            report.blocks[..],
            [Problem::LowSpace {
                mount: Mount::BootAndRoot,
                ..
            }]
        ));
    }

    #[test]
    fn warns_when_the_space_is_unknown() {
        let mut facts = facts(&[RUNNING]);
        facts.disk = None;
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert!(report.is_allowed());
        assert_eq!(report.warnings, [Problem::SpaceUnknown]);
    }

    #[test]
    fn explains_problems_in_words() {
        let low = Problem::LowSpace {
            mount: Mount::Boot,
            free: 100 * MIB,
            needed: BOOT_SPACE,
        };
        assert_eq!(
            low.to_string(),
            "/boot has 100 MiB free, 200 MiB are needed"
        );
    }

    use std::sync::LazyLock;

    static NEW_KERNEL: LazyLock<Kernel> = LazyLock::new(|| kernel(NEW));
}
