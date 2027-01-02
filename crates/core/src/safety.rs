//! Rules that stop dangerous changes to the installed kernels.
//!
//! The checks only look at facts given to them, so they run without touching the system.

use crate::{Backend, InstallSize, Kernel};

const MIB: u64 = 1024 * 1024;

/// Free space needed in `/boot` when it cannot be estimated from the running kernel.
const BOOT_SPACE: u64 = 200 * MIB;
/// The least free space needed in `/boot`, however small the running kernel is.
const MIN_BOOT_SPACE: u64 = 100 * MIB;
/// Free space needed in `/usr`: the modules and the headers of a kernel.
const USR_SPACE: u64 = 768 * MIB;
/// Free space needed in `/var`: the downloaded packages, and the temporary files of the
/// initramfs and of the DKMS drivers.
const VAR_SPACE: u64 = 768 * MIB;
/// Free space needed in `/var`, besides the download, for the temporary files of the
/// initramfs and of the DKMS drivers. Used when the package manager gives the sizes.
const TEMP_SPACE: u64 = 256 * MIB;

/// The places a kernel change writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Boot,
    Usr,
    Var,
}

/// The free space of the filesystem that holds one of the areas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreaSpace {
    pub area: Area,
    /// Where the filesystem is mounted. Areas with the same one share the space.
    pub mount_point: String,
    pub free: u64,
}

/// Free space of the filesystems used by kernel packages.
///
/// An area that does not exist, such as `/boot` on a system that boots without it,
/// is left out, and is not checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSpace {
    pub areas: Vec<AreaSpace>,
}

impl DiskSpace {
    /// Everything on the root filesystem, with `free` bytes left.
    pub fn single(free: u64) -> Self {
        let areas = [Area::Boot, Area::Usr, Area::Var];
        Self {
            areas: areas
                .into_iter()
                .map(|area| AreaSpace {
                    area,
                    mount_point: "/".to_string(),
                    free,
                })
                .collect(),
        }
    }
}

/// A file in `/boot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootFile {
    pub name: String,
    pub size: u64,
}

/// What is known about the system before a change.
#[derive(Debug, Clone)]
pub struct Facts {
    /// The value of `uname -r`.
    pub running_release: String,
    pub installed: Vec<Kernel>,
    pub disk: Option<DiskSpace>,
    /// Used to estimate the size of a new kernel.
    pub boot_files: Vec<BootFile>,
    /// What the package manager says the kernel to install takes. Without it, fixed
    /// amounts are needed.
    pub install_size: Option<InstallSize>,
    /// The package of the kernel that the user chose to start by default, if any.
    pub default_package: Option<String>,
}

/// What an installation needs on each area.
struct Needs {
    boot: u64,
    usr: u64,
    var: u64,
}

impl Needs {
    /// `running` is how the files of the running kernel in `/boot` end.
    fn of(facts: &Facts, running: &str) -> Self {
        let boot = boot_estimate(&facts.boot_files, running);
        match facts.install_size {
            // A quarter is added to what the package manager says, as the sizes are
            // rounded, and the system can write a little more while it installs.
            Some(size) => Self {
                boot,
                usr: size.installed + size.installed / 4,
                var: size.download + size.download / 4 + TEMP_SPACE,
            },
            None => Self {
                boot,
                usr: USR_SPACE,
                var: VAR_SPACE,
            },
        }
    }
}

/// Estimates the space a new kernel needs in `/boot` from the running one.
///
/// The new kernel image, map and config are added to two initramfs files, as the new
/// one is built next to a temporary copy. A quarter is added as margin.
/// Falls back to [`BOOT_SPACE`] if the files of the running kernel are not found. `running`
/// is how their names end: its release, or its package on Arch.
fn boot_estimate(files: &[BootFile], running: &str) -> u64 {
    let (mut kernel, mut initramfs, mut found) = (0, 0, false);
    for file in files {
        // `initramfs-<release>.img` on Fedora, `initrd.img-<release>` on Debian, and
        // `initramfs-<package>.img` on Arch, which can have a bigger `-fallback` one too.
        let name = file.name.strip_suffix(".img").unwrap_or(&file.name);
        let name = name.strip_suffix("-fallback").unwrap_or(name);
        let Some(rest) = name.strip_suffix(running) else {
            continue;
        };
        match rest {
            "vmlinuz-" => {
                kernel += file.size;
                found = true;
            }
            "System.map-" | "config-" => kernel += file.size,
            "initrd.img-" | "initramfs-" => initramfs += file.size,
            _ => {}
        }
    }
    if !found || initramfs == 0 {
        return BOOT_SPACE;
    }
    ((kernel + 2 * initramfs) / 4 * 5).max(MIN_BOOT_SPACE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation<'a> {
    Install(&'a Kernel),
    Remove(&'a Kernel),
}

/// The filesystem that is too full, named by its first area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mount {
    Boot,
    Usr,
    Var,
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
    /// Blocks: these packages need the kernel, and would be removed with it. They are
    /// separated by commas.
    NeededBy(String),
    /// Blocks: the package manager says that the installation would fail.
    CannotInstall,
    /// Warns: only one kernel would be left, so there is no fallback.
    NoFallback,
    /// Warns: the kernel is of another flavour than the running one.
    OtherFlavour,
    /// Warns: these installed packages would be upgraded too. They are separated by commas.
    Upgrades(String),
    /// Warns: the free space could not be read.
    SpaceUnknown,
    /// Blocks: the user chose this kernel to start by default.
    DefaultKernel,
    /// Warns: the user chose another kernel as the default, so a new one does not start.
    OtherDefault,
    /// Blocks: the boot loader is not supported, or the kernel is not in its menu.
    NotInBootMenu,
    /// Warns: the boot menu still has a kernel that was removed, and may try to start it.
    StillInBootMenu,
    /// Blocks: the system chooses the kernel that starts, for now or always.
    BootManaged,
    /// Blocks: GRUB cannot write to its disk, so a kernel for one start would stay.
    OnceWouldStay,
    /// Blocks: the entries of the boot menu change with each installation, as on Pop!_OS, so a
    /// default would be another kernel later.
    OnlyOnce,
    /// Blocks: Limine can only start a kernel once with UEFI, and this system starts with BIOS.
    OnceNeedsUefi,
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
    if facts.default_package.as_ref() == Some(&kernel.package) {
        report.blocks.push(Problem::DefaultKernel);
    }
    match facts.installed.len() - 1 {
        0 => report.blocks.push(Problem::LastKernel),
        1 => report.warnings.push(Problem::NoFallback),
        _ => {}
    }
}

fn check_install(backend: &dyn Backend, facts: &Facts, kernel: &Kernel, report: &mut Report) {
    if facts.installed.iter().any(|k| backend.is_same(k, kernel)) {
        report.blocks.push(Problem::AlreadyInstalled);
        return;
    }
    let running = facts
        .installed
        .iter()
        .find(|k| backend.is_running(k, &facts.running_release));
    // On Arch the files in `/boot` are named after the package.
    let by_package = running.map(|k| k.package.as_str()).filter(|package| {
        let image = format!("vmlinuz-{package}");
        facts.boot_files.iter().any(|file| file.name == image)
    });
    let needs = Needs::of(facts, by_package.unwrap_or(&facts.running_release));
    check_space(facts.disk.as_ref(), &needs, report);

    if running.is_some_and(|r| backend.flavour(r) != backend.flavour(kernel)) {
        report.warnings.push(Problem::OtherFlavour);
    }
    if facts.default_package.is_some() {
        report.warnings.push(Problem::OtherDefault);
    }
}

/// The areas that share one filesystem, and what they need together.
struct Filesystem<'a> {
    mount_point: &'a str,
    free: u64,
    needed: u64,
    areas: Vec<Area>,
}

impl Filesystem<'_> {
    fn mount(&self) -> Mount {
        let has = |area| self.areas.contains(&area);
        if self.mount_point == "/" {
            return if has(Area::Boot) {
                Mount::BootAndRoot
            } else {
                Mount::Root
            };
        }
        if has(Area::Boot) {
            Mount::Boot
        } else if has(Area::Usr) {
            Mount::Usr
        } else {
            Mount::Var
        }
    }
}

/// Checks every filesystem once, with the sum of what the areas on it need.
fn check_space(disk: Option<&DiskSpace>, needs: &Needs, report: &mut Report) {
    let Some(disk) = disk else {
        report.warnings.push(Problem::SpaceUnknown);
        return;
    };

    let mut filesystems: Vec<Filesystem> = Vec::new();
    for space in &disk.areas {
        let needed = match space.area {
            Area::Boot => needs.boot,
            Area::Usr => needs.usr,
            Area::Var => needs.var,
        };
        match filesystems
            .iter_mut()
            .find(|f| f.mount_point == space.mount_point)
        {
            Some(filesystem) => {
                filesystem.needed += needed;
                filesystem.areas.push(space.area);
            }
            None => filesystems.push(Filesystem {
                mount_point: &space.mount_point,
                free: space.free,
                needed,
                areas: vec![space.area],
            }),
        }
    }

    for filesystem in filesystems.iter().filter(|f| f.free < f.needed) {
        report.blocks.push(Problem::LowSpace {
            mount: filesystem.mount(),
            free: filesystem.free,
            needed: filesystem.needed,
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::{BackendError, KernelVersion};

    use super::*;

    /// What `/usr` and `/var` need together, as when they are on the root filesystem.
    const ROOT_SPACE: u64 = USR_SPACE + VAR_SPACE;

    /// Packages are named after their release, and the flavour follows the last `-`.
    struct FakeBackend;

    impl Backend for FakeBackend {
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
            disk: Some(layout(2048 * MIB, 20_000 * MIB)),
            boot_files: Vec::new(),
            install_size: None,
            default_package: None,
        }
    }

    #[test]
    fn never_removes_the_kernel_that_starts_by_default() {
        let mut facts = facts(&[RUNNING, "7.3.0-9-generic", "7.3.0-19-generic"]);
        let remove = |facts: &Facts, release: &str| {
            check(&FakeBackend, facts, Operation::Remove(&kernel(release))).blocks
        };
        assert!(remove(&facts, "7.3.0-9-generic").is_empty());
        facts.default_package = Some(kernel("7.3.0-9-generic").package);
        assert_eq!(remove(&facts, "7.3.0-9-generic"), [Problem::DefaultKernel]);
        assert!(remove(&facts, "7.3.0-19-generic").is_empty());
    }

    #[test]
    fn warns_that_a_new_kernel_does_not_start_when_there_is_a_default() {
        let mut facts = facts(&[RUNNING]);
        let new = kernel("7.3.0-16-generic");
        let warnings =
            |facts: &Facts| check(&FakeBackend, facts, Operation::Install(&new)).warnings;
        assert!(warnings(&facts).is_empty());
        facts.default_package = Some(kernel(RUNNING).package);
        assert_eq!(warnings(&facts), [Problem::OtherDefault]);
    }

    /// The free space of the given areas, each with its mount point.
    fn disk(areas: &[(Area, &str, u64)]) -> DiskSpace {
        DiskSpace {
            areas: areas
                .iter()
                .map(|(area, mount_point, free)| AreaSpace {
                    area: *area,
                    mount_point: mount_point.to_string(),
                    free: *free,
                })
                .collect(),
        }
    }

    /// A separate `/boot`, and everything else on `/`.
    fn layout(boot_free: u64, root_free: u64) -> DiskSpace {
        disk(&[
            (Area::Boot, "/boot", boot_free),
            (Area::Usr, "/", root_free),
            (Area::Var, "/", root_free),
        ])
    }

    fn low_space(report: &Report) -> Vec<(Mount, u64)> {
        let low = |problem: &Problem| match problem {
            Problem::LowSpace { mount, needed, .. } => Some((*mount, *needed)),
            _ => None,
        };
        report.blocks.iter().filter_map(low).collect()
    }

    fn boot_file(name: &str, size: u64) -> BootFile {
        BootFile {
            name: name.to_string(),
            size,
        }
    }

    /// The sizes measured on Ubuntu and Fedora virtual machines.
    #[test]
    fn estimates_the_boot_space_from_the_running_kernel() {
        let ubuntu = [
            boot_file("vmlinuz-7.3.0-15-generic", 17_820_040),
            boot_file("initrd.img-7.3.0-15-generic", 41_620_374),
            boot_file("System.map-7.3.0-15-generic", 12_092_475),
            boot_file("config-7.3.0-15-generic", 310_827),
            boot_file("initrd.img-7.3.0-9-generic", 90_000_000),
        ];
        let needed = boot_estimate(&ubuntu, "7.3.0-15-generic");
        assert_eq!(needed / MIB, 135);

        let fedora = [
            boot_file("vmlinuz-7.2.11-300.fc45.x86_64", 19_024_232),
            boot_file("initramfs-7.2.11-300.fc45.x86_64.img", 55_924_695),
            boot_file("System.map-7.2.11-300.fc45.x86_64", 12_510_937),
            // The rescue image is not rebuilt for a new kernel.
            boot_file("initramfs-0-rescue-4d518b.img", 274_724_947),
        ];
        assert_eq!(boot_estimate(&fedora, "7.2.11-300.fc45.x86_64") / MIB, 170);
    }

    #[test]
    fn estimates_at_least_the_minimum_and_falls_back_when_unknown() {
        let tiny = [
            boot_file("vmlinuz-1.0", 1000),
            boot_file("initramfs-1.0.img", 1000),
        ];
        assert_eq!(boot_estimate(&tiny, "1.0"), MIN_BOOT_SPACE);
        // The size of the initramfs is not known.
        let arch = [boot_file("vmlinuz-linux-cachyos", 18_031_104)];
        assert_eq!(boot_estimate(&arch, "linux-cachyos"), BOOT_SPACE);
        assert_eq!(boot_estimate(&[], "7.3.9-2-cachyos"), BOOT_SPACE);
    }

    /// One package for each flavour, whatever its release, as on Arch.
    struct FakeArch;

    impl Backend for FakeArch {
        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn flavour(&self, _kernel: &Kernel) -> String {
            String::new()
        }

        fn is_running(&self, kernel: &Kernel, _release: &str) -> bool {
            kernel.package == "linux-zen"
        }

        fn is_same(&self, one: &Kernel, other: &Kernel) -> bool {
            one.package == other.package
        }
    }

    #[test]
    fn checks_kernels_that_are_named_after_their_package() {
        let flavour = |package: &str| Kernel {
            package: package.to_string(),
            version: KernelVersion::parse("7.3.11-1").unwrap(),
        };
        let mut facts = facts(&[]);
        facts.installed = vec![flavour("linux-zen")];
        facts.boot_files = vec![
            boot_file("vmlinuz-linux-zen", 20 * MIB),
            boot_file("initramfs-linux-zen.img", 20 * MIB),
            boot_file("initramfs-linux-zen-fallback.img", 140 * MIB),
            boot_file("initramfs-linux.img", 900 * MIB),
        ];
        facts.disk = Some(layout(1, 20_000 * MIB));
        let report = check(&FakeArch, &facts, Operation::Install(&flavour("linux")));
        // Another one with the same version is not installed yet, and needs
        // (20 + 2 * 160) MiB plus a quarter.
        assert_eq!(low_space(&report), [(Mount::Boot, 425 * MIB)]);
        let report = check(&FakeArch, &facts, Operation::Install(&flavour("linux-zen")));
        assert_eq!(report.blocks, [Problem::AlreadyInstalled]);
    }

    #[test]
    fn blocks_with_the_estimated_space() {
        let mut facts = facts(&[RUNNING]);
        facts.boot_files = vec![
            boot_file("vmlinuz-7.3.0-15-generic", 100 * MIB),
            boot_file("initrd.img-7.3.0-15-generic", 100 * MIB),
        ];
        // (100 + 2 * 100) MiB plus a quarter.
        let needed = 375 * MIB;
        facts.disk = Some(layout(needed - 1, 20_000 * MIB));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert_eq!(low_space(&report), [(Mount::Boot, needed)]);
        facts.disk = Some(layout(needed, 20_000 * MIB));
        assert!(run(&facts, Operation::Install(&NEW_KERNEL)).is_allowed());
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

        facts.disk = Some(layout(BOOT_SPACE - 1, 20_000 * MIB));
        let report = run(&facts, install);
        assert_eq!(low_space(&report), [(Mount::Boot, BOOT_SPACE)]);

        facts.disk = Some(layout(BOOT_SPACE, ROOT_SPACE - 1));
        let report = run(&facts, install);
        // `/usr` and `/var` share `/`, so it needs both.
        assert_eq!(low_space(&report), [(Mount::Root, ROOT_SPACE)]);

        facts.disk = Some(layout(BOOT_SPACE, ROOT_SPACE));
        assert!(run(&facts, install).is_allowed());
    }

    #[test]
    fn adds_the_spaces_when_boot_is_not_separate() {
        let mut facts = facts(&[RUNNING]);
        facts.disk = Some(DiskSpace::single(ROOT_SPACE));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert_eq!(
            low_space(&report),
            [(Mount::BootAndRoot, BOOT_SPACE + ROOT_SPACE)]
        );

        facts.disk = Some(DiskSpace::single(BOOT_SPACE + ROOT_SPACE));
        assert!(run(&facts, Operation::Install(&NEW_KERNEL)).is_allowed());
    }

    /// The sizes `apt-get -s` gave for an Ubuntu kernel on the test machine.
    const UBUNTU_SIZE: InstallSize = InstallSize {
        download: 190 * 1_000_000,
        installed: 308 * 1_000_000,
    };

    #[test]
    fn uses_the_sizes_of_the_package_manager() {
        let mut facts = facts(&[RUNNING]);
        facts.install_size = Some(UBUNTU_SIZE);
        let install = Operation::Install(&NEW_KERNEL);

        // `/usr` needs the installed size and a quarter. `/var` needs the download and a
        // quarter, and the room for temporary files.
        let usr = UBUNTU_SIZE.installed + UBUNTU_SIZE.installed / 4;
        let var = UBUNTU_SIZE.download + UBUNTU_SIZE.download / 4 + TEMP_SPACE;
        assert!(
            usr < USR_SPACE && var < VAR_SPACE,
            "smaller than the fixed amounts"
        );

        // On one filesystem with `/boot`, everything is added.
        let boot = BOOT_SPACE;
        facts.disk = Some(DiskSpace::single(boot + usr + var - 1));
        let report = run(&facts, install);
        assert_eq!(low_space(&report), [(Mount::BootAndRoot, boot + usr + var)]);

        facts.disk = Some(DiskSpace::single(boot + usr + var));
        assert!(run(&facts, install).is_allowed());
    }

    #[test]
    fn a_big_kernel_needs_more_than_the_fixed_amounts() {
        let mut facts = facts(&[RUNNING]);
        facts.install_size = Some(InstallSize {
            download: 2_000_000_000,
            installed: 3_000_000_000,
        });
        // Plenty for the fixed amounts, not for these sizes.
        facts.disk = Some(DiskSpace::single(BOOT_SPACE + ROOT_SPACE + 100 * MIB));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert!(!report.is_allowed());
    }

    #[test]
    fn checks_a_separate_usr() {
        let mut facts = facts(&[RUNNING]);
        let usr = |free| {
            disk(&[
                (Area::Boot, "/boot", 5000 * MIB),
                (Area::Usr, "/usr", free),
                (Area::Var, "/", 5000 * MIB),
            ])
        };
        facts.disk = Some(usr(USR_SPACE - 1));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert_eq!(low_space(&report), [(Mount::Usr, USR_SPACE)]);

        facts.disk = Some(usr(USR_SPACE));
        assert!(run(&facts, Operation::Install(&NEW_KERNEL)).is_allowed());
    }

    #[test]
    fn checks_a_separate_var() {
        let mut facts = facts(&[RUNNING]);
        facts.disk = Some(disk(&[
            (Area::Boot, "/", 5000 * MIB),
            (Area::Usr, "/", 5000 * MIB),
            (Area::Var, "/var", VAR_SPACE - 1),
        ]));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert_eq!(low_space(&report), [(Mount::Var, VAR_SPACE)]);
    }

    #[test]
    fn adds_the_needs_of_areas_on_the_same_separate_filesystem() {
        let mut facts = facts(&[RUNNING]);
        let data = |free| {
            disk(&[
                (Area::Boot, "/boot", 5000 * MIB),
                (Area::Usr, "/data", free),
                (Area::Var, "/data", free),
            ])
        };
        facts.disk = Some(data(ROOT_SPACE - 1));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        // Named by its first area.
        assert_eq!(low_space(&report), [(Mount::Usr, ROOT_SPACE)]);

        facts.disk = Some(data(ROOT_SPACE));
        assert!(run(&facts, Operation::Install(&NEW_KERNEL)).is_allowed());
    }

    #[test]
    fn reports_every_filesystem_that_is_too_full() {
        let mut facts = facts(&[RUNNING]);
        facts.disk = Some(disk(&[
            (Area::Boot, "/boot", 1),
            (Area::Usr, "/usr", 2),
            (Area::Var, "/var", 3),
        ]));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        let mounts: Vec<Mount> = low_space(&report).into_iter().map(|(m, _)| m).collect();
        assert_eq!(mounts, [Mount::Boot, Mount::Usr, Mount::Var]);
    }

    #[test]
    fn skips_the_areas_that_do_not_exist() {
        // A system that boots without `/boot`: only `/usr` and `/var` are checked.
        let mut facts = facts(&[RUNNING]);
        let without_boot = |free| disk(&[(Area::Usr, "/", free), (Area::Var, "/", free)]);
        facts.disk = Some(without_boot(ROOT_SPACE - 1));
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert_eq!(low_space(&report), [(Mount::Root, ROOT_SPACE)]);

        facts.disk = Some(without_boot(ROOT_SPACE));
        assert!(run(&facts, Operation::Install(&NEW_KERNEL)).is_allowed());
    }

    #[test]
    fn warns_when_the_space_is_unknown() {
        let mut facts = facts(&[RUNNING]);
        facts.disk = None;
        let report = run(&facts, Operation::Install(&NEW_KERNEL));
        assert!(report.is_allowed());
        assert_eq!(report.warnings, [Problem::SpaceUnknown]);
    }

    use std::sync::LazyLock;

    static NEW_KERNEL: LazyLock<Kernel> = LazyLock::new(|| kernel(NEW));
}
