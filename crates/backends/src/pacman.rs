//! Kernels on Arch and derived distros, with `pacman`.
//!
//! Each flavour is a package, such as `linux-zen`, with one version at a time: a newer one
//! takes the place of the old one. So an upgrade is left to the updates of the system, and
//! KUA only installs flavours that are not there yet. Arch does not support upgrading only a
//! part of the system, so the package lists are never refreshed here, and an installation
//! that would upgrade anything else is refused.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use kua_core::{Backend, BackendError, InstallPlan, InstallSize, Kernel, KernelVersion};

use crate::apt::checked;
use crate::{CommandRunner, SystemRunner};

// An absolute path, so that `PATH` cannot replace the program.
pub(crate) const PACMAN: &str = "/usr/bin/pacman";
/// Each kernel has a folder here, named after its release, with the name of its package in
/// the file `pkgbase`.
const MODULES: &str = "usr/lib/modules";

#[derive(Debug, Clone)]
pub struct PacmanBackend<R = SystemRunner> {
    pub(crate) runner: R,
    /// Where the system starts, `/` except in tests.
    pub(crate) root: PathBuf,
}

impl Default for PacmanBackend {
    fn default() -> Self {
        Self::new(SystemRunner::default(), Path::new("/"))
    }
}

/// What a removal takes.
pub(crate) struct Removal {
    /// The kernel and the packages that belong only to it.
    pub own: Vec<String>,
    /// Packages that need one of those.
    pub others: Vec<String>,
}

/// What an installation would do.
pub(crate) struct Plan {
    /// The names of the packages to install.
    pub install: Vec<String>,
    /// Those that are installed already, in another version. They belong to the kernel.
    pub upgrade: Vec<String>,
    /// Bytes to download.
    pub download: u64,
}

impl<R: CommandRunner> PacmanBackend<R> {
    pub fn new(runner: R, root: &Path) -> Self {
        Self {
            runner,
            root: root.to_path_buf(),
        }
    }

    /// The packages come after `--`, so that no name can be an option.
    fn ask(&self, options: &[&str], packages: &[String]) -> Result<String, BackendError> {
        let args = arguments(options, packages);
        checked(PACMAN, self.runner.run(PACMAN, &args)?)
    }

    /// Every installed package with its version.
    pub(crate) fn packages(&self) -> Result<HashMap<String, String>, BackendError> {
        Ok(self
            .ask(&["-Q"], &[])?
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, version)| (name.to_string(), version.to_string()))
            .collect())
    }

    /// The release and the package of each kernel in the folder of the modules.
    pub(crate) fn on_disk(&self) -> Vec<(String, String)> {
        let Ok(folders) = fs::read_dir(self.root.join(MODULES)) else {
            return Vec::new();
        };
        folders
            .flatten()
            .filter_map(|folder| {
                let package = fs::read_to_string(folder.path().join("pkgbase")).ok()?;
                let release = folder.file_name().into_string().ok()?;
                Some((release, package.trim().to_string()))
            })
            .filter(|(_, package)| is_name(package))
            .collect()
    }

    /// Whether the kernel of `package` has its image and its modules. `pacman` exits well
    /// even if it could not write the files of a package.
    pub(crate) fn has_image(&self, package: &str) -> bool {
        self.on_disk().iter().any(|(release, name)| {
            let folder = self.root.join(MODULES).join(release);
            let image = fs::metadata(folder.join("vmlinuz"));
            name == package
                && image.is_ok_and(|file| file.len() > 0)
                && folder.join("modules.order").exists()
        })
    }

    /// The packages to install for `kernel`: itself, and what the running kernel has besides
    /// its own, if the repositories offer it for this one: headers, which DKMS drivers are
    /// built with, and modules.
    pub(crate) fn to_install(
        &self,
        kernel: &Kernel,
        running: &str,
    ) -> Result<Vec<String>, BackendError> {
        let present = self.packages()?;
        let kernels = self.installed()?;
        let mut running = kernels.iter().filter(|k| self.is_running(k, running));
        let mut packages = vec![kernel.package.clone()];
        // More than one means that it is not known which one runs.
        let (Some(running), None) = (running.next(), running.next()) else {
            return Ok(packages);
        };
        let wanted: Vec<String> = belonging(present.keys(), &running.package)
            .iter()
            .filter_map(|name| name.strip_prefix(&running.package))
            .map(|kind| format!("{}{kind}", kernel.package))
            .collect();
        if !wanted.is_empty() {
            let offered = self.ask(&["-Slq"], &[])?;
            let offered: HashSet<&str> = offered.lines().collect();
            packages.extend(wanted.into_iter().filter(|n| offered.contains(n.as_str())));
        }
        Ok(packages)
    }

    /// Simulates an installation of `kernel` with `packages`. It is an error if it would
    /// change the version of an installed package that does not belong to the kernel.
    ///
    /// `pacman` does not tell here about packages that are in conflict. The real installation
    /// fails then, without a change.
    pub(crate) fn simulate_install(
        &self,
        kernel: &Kernel,
        packages: &[String],
    ) -> Result<Plan, BackendError> {
        let options = [
            "-S",
            "--print",
            "--print-format",
            "%n %v %s",
            "--needed",
            "--noconfirm",
        ];
        let output = self.ask(&options, packages)?;
        let present = self.packages()?;
        let mut plan = Plan {
            install: Vec::new(),
            upgrade: Vec::new(),
            download: 0,
        };
        for line in output.lines() {
            let words: Vec<&str> = line.split(' ').collect();
            let [name, version, size] = words[..] else {
                return Err(BackendError::Parse(line.to_string()));
            };
            let size = size.parse::<u64>();
            plan.download += size.map_err(|_| BackendError::Parse(line.to_string()))?;
            plan.install.push(name.to_string());
            if present.get(name).is_some_and(|old| old != version) {
                plan.upgrade.push(name.to_string());
            }
        }
        let own = belonging(plan.upgrade.iter(), &kernel.package);
        let mut others = plan.upgrade.clone();
        others.retain(|name| !own.contains(name));
        if others.is_empty() {
            Ok(plan)
        } else {
            Err(BackendError::Command {
                program: PACMAN.to_string(),
                message: format!(
                    "it would also upgrade {}, so update the whole system first with \
                     pacman -Syu",
                    others.join(", ")
                ),
            })
        }
    }

    /// Simulates the removal of `kernel`.
    pub(crate) fn to_remove(&self, kernel: &Kernel) -> Result<Removal, BackendError> {
        let present = self.packages()?;
        let mut own = belonging(present.keys(), &kernel.package);
        if !present.contains_key(&kernel.package) {
            return Ok(Removal {
                own: Vec::new(),
                others: Vec::new(),
            });
        }
        own.insert(0, kernel.package.clone());
        let options = ["-R", "--print", "--print-format", "%n", "--noconfirm"];
        let output = self.runner.run(PACMAN, &arguments(&options, &own))?;
        // `:: removing <a> breaks dependency '<b>' required by <c>`
        let mut others: Vec<String> = output
            .stdout
            .lines()
            .filter_map(|line| {
                line.strip_prefix(":: removing ")?
                    .rsplit_once(" required by ")
            })
            .map(|(_, name)| name.to_string())
            .collect();
        if others.is_empty() {
            let names = checked(PACMAN, output)?;
            others = names.lines().map(String::from).collect();
            others.retain(|name| !own.contains(name));
        }
        others.sort();
        others.dedup();
        Ok(Removal { own, others })
    }
}

impl<R: CommandRunner> Backend for PacmanBackend<R> {
    fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
        let packages = self.packages()?;
        let names: HashSet<String> = self.on_disk().into_iter().map(|(_, name)| name).collect();
        // The folder of a kernel can outlive its package.
        Ok(newest_first(names.iter().filter_map(|name| {
            kernel(name, packages.get(name.as_str())?)
        })))
    }

    /// The flavours that are not installed, in the package lists of the last update of the
    /// system.
    fn available(&self) -> Result<Vec<Kernel>, BackendError> {
        let present = self.packages()?;
        let mut names: Vec<String> = self
            .ask(&["-Slq"], &[])?
            .lines()
            .filter(|name| is_name(name) && !present.contains_key(*name))
            .map(String::from)
            .collect();
        names.sort();
        names.dedup();
        // Without a name it would show every package.
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let output = self.ask(&["-Si"], &names)?;
        Ok(newest_first(
            details(&output)
                .into_values()
                .filter(Details::is_kernel)
                .filter_map(|package| kernel(package.name, package.version)),
        ))
    }

    /// None: every kernel is another flavour, so they are all shown.
    fn flavour(&self, _kernel: &Kernel) -> String {
        String::new()
    }

    /// The versions tell nothing, as many flavours have the same one.
    fn is_same(&self, one: &Kernel, other: &Kernel) -> bool {
        one.package == other.package
    }

    /// An upgrade deletes the folder of the running kernel, but its package must still be
    /// protected. If it is not sure which one it is, they all are.
    fn is_running(&self, kernel: &Kernel, release: &str) -> bool {
        let on_disk = self.on_disk();
        if let Some((_, package)) = on_disk.iter().find(|(name, _)| name == release) {
            return *package == kernel.package;
        }
        // Built by hand, so it has no package.
        let folder = self.root.join(MODULES).join(release);
        if folder.join("modules.order").exists() {
            return false;
        }
        match package_of(release) {
            Some(name) if on_disk.iter().any(|(_, package)| *package == name) => {
                name == kernel.package
            }
            _ => true,
        }
    }

    fn install_plan(
        &self,
        kernel: &Kernel,
        release: &str,
    ) -> Result<Option<InstallPlan>, BackendError> {
        let packages = self.to_install(kernel, release)?;
        let plan = self.simulate_install(kernel, &packages)?;
        // Nothing to install if it is there already.
        if !plan.install.contains(&kernel.package) {
            return Ok(None);
        }
        let output = self.ask(&["-Si"], &plan.install)?;
        let details = details(&output);
        let mut installed = 0_u64;
        for name in &plan.install {
            let size = details.get(name.as_str()).and_then(|d| bytes(d.size));
            installed += size.ok_or_else(|| BackendError::Parse(format!("the size of {name}")))?;
        }
        Ok(Some(InstallPlan {
            size: InstallSize {
                download: plan.download,
                installed,
            },
            upgrades: plan.upgrade,
        }))
    }

    fn needed_by(&self, kernel: &Kernel) -> Result<Vec<String>, BackendError> {
        Ok(self.to_remove(kernel)?.others)
    }
}

pub(crate) fn arguments<'a>(options: &[&'a str], packages: &'a [String]) -> Vec<&'a str> {
    let mut args = options.to_vec();
    if !packages.is_empty() {
        args.push("--");
        args.extend(packages.iter().map(String::as_str));
    }
    args
}

/// Whether the name of a package can be the one of a kernel. Only a first filter.
fn is_name(name: &str) -> bool {
    name.starts_with("linux")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._+".contains(c))
}

/// Those of `packages` that belong only to the kernel `package`, such as `linux-zen-headers`
/// for `linux-zen`. Not every name that starts with it does: `linux-firmware` does not belong
/// to `linux`, nor `linux-cachyos-lts` to `linux-cachyos`.
fn belonging<'a>(packages: impl Iterator<Item = &'a String>, package: &str) -> Vec<String> {
    let belongs = |name: &str| {
        let kind = name.strip_prefix(package).and_then(|n| n.strip_prefix('-'));
        kind.is_some_and(|kind| {
            ["headers", "docs", "dbg", "zfs", "r8125"].contains(&kind) || kind.starts_with("nvidia")
        })
    };
    let mut own: Vec<String> = packages.filter(|name| belongs(name)).cloned().collect();
    own.sort();
    own
}

/// The package of a release, from its name: `linux-cachyos-lts` for `6.18.68-1-cachyos-lts`,
/// and `linux` for `7.3.11-arch1-2`.
fn package_of(release: &str) -> Option<String> {
    let has_digit = |part: &&str| part.contains(|c: char| c.is_ascii_digit());
    let flavour: Vec<&str> = release.split('-').skip_while(has_digit).collect();
    let flavour = flavour.join("-");
    if !flavour.is_empty() {
        return Some(format!("linux-{flavour}"));
    }
    let is_arch = release.split('-').any(|part| part.starts_with("arch"));
    is_arch.then(|| "linux".to_string())
}

fn kernel(package: &str, version: &str) -> Option<Kernel> {
    Some(Kernel {
        package: package.to_string(),
        version: KernelVersion::parse(version)?,
    })
}

fn newest_first(kernels: impl Iterator<Item = Kernel>) -> Vec<Kernel> {
    let mut kernels: Vec<Kernel> = kernels.collect();
    kernels.sort_by(|a, b| {
        let by_name = || a.package.cmp(&b.package);
        b.version.cmp(&a.version).then_with(by_name)
    });
    kernels
}

/// A package, as `pacman -Si` describes it.
#[derive(Debug, Default, Clone, Copy)]
struct Details<'a> {
    name: &'a str,
    version: &'a str,
    depends: &'a str,
    size: &'a str,
}

impl Details<'_> {
    /// Only the packages with the image of a kernel need an initramfs. Their headers, drivers
    /// and documentation, and the firmware, do not.
    fn is_kernel(&self) -> bool {
        let needs = |wanted: &str| {
            let mut names = self.depends.split_whitespace();
            names.any(|name| name.split(['<', '>', '=']).next() == Some(wanted))
        };
        needs("initramfs") && needs("kmod")
    }
}

/// The packages by their name. `pacman` installs the one of the first repository that has it,
/// which is also the first one it shows.
fn details(output: &str) -> HashMap<&str, Details<'_>> {
    let mut packages = HashMap::new();
    for block in output.split("\n\n") {
        let mut package = Details::default();
        for line in block.lines() {
            // The lines that go on with a list start with a space.
            let Some((field, value)) = line.split_once(" : ") else {
                continue;
            };
            match field.trim_end() {
                "Name" => package.name = value,
                "Version" => package.version = value,
                "Depends On" => package.depends = value,
                "Installed Size" => package.size = value,
                _ => {}
            }
        }
        packages.entry(package.name).or_insert(package);
    }
    packages
}

/// The bytes of a size such as `157.67 MiB`.
fn bytes(size: &str) -> Option<u64> {
    let (number, unit) = size.split_once(' ')?;
    let power = ["B", "KiB", "MiB", "GiB"].iter().position(|u| *u == unit)?;
    let number: f64 = number.parse().ok().filter(|n| *n >= 0.0)?;
    Some((number * 1024_f64.powi(i32::try_from(power).ok()?)).ceil() as u64)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use crate::CommandOutput;

    use super::*;

    /// A temporary fake system, removed on drop.
    pub(crate) struct FakeRoot(pub PathBuf);

    impl FakeRoot {
        /// With these kernels, by release and package.
        pub(crate) fn new(name: &str, kernels: &[(&str, &str)]) -> Self {
            let folder = format!("kua-pacman-{}-{name}", std::process::id());
            let root = Self(std::env::temp_dir().join(folder));
            for (release, package) in kernels {
                root.write(
                    &format!("{MODULES}/{release}/pkgbase"),
                    &format!("{package}\n"),
                );
                root.write(&format!("{MODULES}/{release}/vmlinuz"), "image");
                root.write(&format!("{MODULES}/{release}/modules.order"), "kernel/a.ko");
            }
            root
        }

        pub(crate) fn write(&self, file: &str, text: &str) {
            let path = self.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    impl Drop for FakeRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn output(success: bool, stdout: &str, stderr: &str) -> CommandOutput {
        CommandOutput {
            success,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    /// Answers a command that starts with one of the entries, and remembers it.
    struct FakeRunner {
        answers: Vec<(&'static str, CommandOutput)>,
        calls: RefCell<Vec<String>>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            assert_eq!(program, PACMAN);
            let call = args.join(" ");
            let answer = self.answers.iter().find(|(start, _)| {
                let rest = call.strip_prefix(start);
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
            });
            self.calls.borrow_mut().push(call.clone());
            Ok(answer
                .unwrap_or_else(|| panic!("unexpected {call}"))
                .1
                .clone())
        }
    }

    const RUNNING: &str = "7.3.9-2-cachyos";
    const KERNELS: [(&str, &str); 2] = [
        (RUNNING, "linux-cachyos"),
        ("6.18.68-1-cachyos-lts", "linux-cachyos-lts"),
    ];

    /// From CachyOS, some lines of `pacman -Q`.
    const INSTALLED: &str = "\
glibc 2.44+r8+g1c9a8c270d8b-1
linux-api-headers 7.3-1
linux-cachyos 7.3.9-2
linux-cachyos-headers 7.3.9-2
linux-cachyos-lts 6.18.68-1
linux-cachyos-lts-headers 6.18.68-1
linux-firmware 20261110-1
nvidia-utils 620.85.02-1
";

    /// From CachyOS, some lines of `pacman -Slq`. Two repositories offer the same kernel.
    const OFFERED: &str = "\
linux-cachyos
linux-cachyos-headers
linux-cachyos-rc
linux-cachyos-server
linux-cachyos-server-headers
nvidia-open-dkms
linux-cachyos-server
linux
linux-api-headers
linux-docs
linux-headers
linux-zen
linuxptp
";

    /// From CachyOS, `pacman -Si` without the fields that are not used.
    const DETAILS: &str = "\
Repository      : cachyos-znver4
Name            : linux-cachyos-server
Version         : 7.3.9-1
Provides        : VIRTUALBOX-GUEST-MODULES  WIREGUARD-MODULE  KSMBD-MODULE
Depends On      : coreutils  kmod  initramfs
Optional Deps   : wireless-regdb: to set the correct wireless channels of your country
                  scx-scheds: to use sched-ext schedulers
Installed Size  : 157.67 MiB

Repository      : cachyos-znver4
Name            : linux-cachyos-server-headers
Version         : 7.3.9-1
Depends On      : binutils  glibc  libelf  libgcc  openssl  pahole  linux-cachyos-server
Installed Size  : 330.69 MiB

Repository      : cachyos
Name            : linux-cachyos-server
Version         : 7.3.8-1
Depends On      : coreutils  kmod  initramfs
Installed Size  : 158.09 MiB

Repository      : core
Name            : linux
Version         : 7.3.9.arch1-1
Depends On      : coreutils  initramfs  kmod
Installed Size  : 150.00 MiB

Repository      : core
Name            : linux-docs
Version         : 7.3.9.arch1-1
Depends On      : None
Installed Size  : 200.00 MiB

Repository      : extra
Name            : linuxptp
Version         : 4.4-2
Depends On      : glibc  nettle
Installed Size  : 1.00 MiB

";

    fn backend(
        root: &FakeRoot,
        answers: Vec<(&'static str, CommandOutput)>,
    ) -> PacmanBackend<FakeRunner> {
        let runner = FakeRunner {
            answers,
            calls: RefCell::default(),
        };
        PacmanBackend::new(runner, &root.0)
    }

    fn ok(stdout: &str) -> CommandOutput {
        output(true, stdout, "")
    }

    pub(crate) fn kernel_of(package: &str) -> Kernel {
        kernel(package, "7.3.9-1").unwrap()
    }

    fn names(kernels: &[Kernel]) -> Vec<String> {
        let name = |k: &Kernel| format!("{} {}", k.package, k.version);
        kernels.iter().map(name).collect()
    }

    #[test]
    fn lists_installed_kernels() {
        let root = FakeRoot::new("installed", &KERNELS);
        // Left by a kernel that was removed, and by a hand made one.
        root.write(&format!("{MODULES}/7.1.0-zen1-1-zen/pkgbase"), "linux-zen");
        root.write(&format!("{MODULES}/7.0.0-mine/modules.order"), "");
        let backend = backend(&root, vec![("-Q", ok(INSTALLED))]);
        assert_eq!(
            names(&backend.installed().unwrap()),
            ["linux-cachyos 7.3.9-2", "linux-cachyos-lts 6.18.68-1"]
        );
    }

    #[test]
    fn offers_only_kernels_that_are_not_installed() {
        let root = FakeRoot::new("available", &KERNELS);
        let answers = vec![
            ("-Q", ok(INSTALLED)),
            ("-Slq", ok(OFFERED)),
            ("-Si", ok(DETAILS)),
        ];
        let backend = backend(&root, answers);
        // The first repository counts.
        assert_eq!(
            names(&backend.available().unwrap()),
            ["linux 7.3.9.arch1-1", "linux-cachyos-server 7.3.9-1"]
        );
        let calls = backend.runner.calls.borrow();
        assert_eq!(
            calls.last().unwrap(),
            "-Si -- linux linux-cachyos-rc linux-cachyos-server linux-cachyos-server-headers \
             linux-docs linux-headers linux-zen linuxptp"
        );
        // Never the refresh that leads to a partial upgrade.
        assert!(calls.iter().all(|call| !call.contains("-Sy")));
    }

    #[test]
    fn nothing_is_offered_without_package_lists() {
        let root = FakeRoot::new("no-lists", &KERNELS);
        let backend = backend(&root, vec![("-Q", ok(INSTALLED)), ("-Slq", ok(""))]);
        assert_eq!(backend.available(), Ok(Vec::new()));
    }

    #[test]
    fn a_kernel_with_a_version_for_its_initramfs_counts_too() {
        let details = |depends| Details {
            depends,
            ..Details::default()
        };
        assert!(details("coreutils  linux-firmware  kmod  initramfs>=0.27").is_kernel());
        assert!(!details("coreutils  kmod").is_kernel());
        assert!(!details("initramfs-tools  kmod").is_kernel());
    }

    #[test]
    fn flavours_with_the_same_version_are_different_kernels() {
        let root = FakeRoot::new("same", &[]);
        let backend = backend(&root, Vec::new());
        let (server, bore) = (
            kernel_of("linux-cachyos-server"),
            kernel_of("linux-cachyos-bore"),
        );
        assert_eq!(server.version, bore.version);
        assert!(!backend.is_same(&server, &bore));
        // A newer version of an installed one is no other kernel.
        let newer = kernel("linux-cachyos-server", "7.4.0-1").unwrap();
        assert!(backend.is_same(&server, &newer));
    }

    fn running(root: &FakeRoot, release: &str) -> Vec<&'static str> {
        let backend = backend(root, Vec::new());
        let mut names = vec!["linux", "linux-cachyos", "linux-cachyos-lts", "linux-lts"];
        names.retain(|name| backend.is_running(&kernel_of(name), release));
        names
    }

    #[test]
    fn protects_the_running_kernel_after_its_upgrade() {
        let kernels = [
            ("7.4.0-4-cachyos", "linux-cachyos"),
            ("6.18.71-1-cachyos-lts", "linux-cachyos-lts"),
            ("6.18.71-2-lts", "linux-lts"),
            ("7.3.11-arch1-2", "linux"),
        ];
        let root = FakeRoot::new("running", &kernels);
        assert_eq!(running(&root, "7.4.0-4-cachyos"), ["linux-cachyos"]);
        // The folders of these releases are gone.
        assert_eq!(running(&root, "7.3.9-2-cachyos"), ["linux-cachyos"]);
        assert_eq!(
            running(&root, "6.18.68-1-cachyos-lts"),
            ["linux-cachyos-lts"]
        );
        assert_eq!(running(&root, "6.18.68-1-lts"), ["linux-lts"]);
        assert_eq!(running(&root, "7.3.9-arch1-1"), ["linux"]);
    }

    #[test]
    fn protects_every_kernel_if_the_running_one_is_unknown() {
        let root = FakeRoot::new("unknown", &KERNELS);
        assert_eq!(running(&root, "6.12.1-x64v3-xanmod1-1").len(), 4);
        assert_eq!(running(&root, "6.12.4-1-MANJARO").len(), 4);
        // DKMS can leave a folder without the kernel.
        root.write(&format!("{MODULES}/7.3.0-odd/updates/dkms/a.ko"), "");
        assert_eq!(running(&root, "7.3.0-odd").len(), 4);
        // A complete one without a package was built by hand.
        root.write(&format!("{MODULES}/7.3.0-mine/modules.order"), "");
        assert!(running(&root, "7.3.0-mine").is_empty());
    }

    /// The names of the packages, and the folder of their modules, in the repositories of
    /// Arch and CachyOS.
    #[test]
    fn finds_the_package_of_a_release() {
        for (release, package) in [
            ("7.3.11-arch1-2", "linux"),
            ("6.18.71-2-lts", "linux-lts"),
            ("7.3.11-zen1-2-zen", "linux-zen"),
            ("7.3.10-hardened1-2-hardened", "linux-hardened"),
            ("7.3.11-rt2-arch1-2-rt", "linux-rt"),
            ("6.18.71-rt10-arch1-2-rt-lts", "linux-rt-lts"),
            ("7.4.0-4-cachyos", "linux-cachyos"),
            ("7.4.0-rc7-1-cachyos-rc", "linux-cachyos-rc"),
            ("7.4.0-1-cachyos-rt-bore", "linux-cachyos-rt-bore"),
        ] {
            assert_eq!(package_of(release).as_deref(), Some(package), "{release}");
        }
        assert_eq!(package_of("6.12.1-x64v3-xanmod1-1"), None);
        assert_eq!(package_of(""), None);
    }

    #[test]
    fn knows_what_belongs_to_a_kernel() {
        let all = [
            "linux",
            "linux-api-headers",
            "linux-atm",
            "linux-docs",
            "linux-firmware",
            "linux-firmware-nvidia",
            "linux-headers",
            "linux-lts-headers",
            "linux-cachyos",
            "linux-cachyos-headers",
            "linux-cachyos-lts",
            "linux-cachyos-lts-headers",
            "linux-cachyos-nvidia-open",
            "linux-cachyos-zfs",
        ]
        .map(String::from);
        assert_eq!(
            belonging(all.iter(), "linux"),
            ["linux-docs", "linux-headers"]
        );
        assert_eq!(
            belonging(all.iter(), "linux-cachyos"),
            [
                "linux-cachyos-headers",
                "linux-cachyos-nvidia-open",
                "linux-cachyos-zfs"
            ]
        );
    }

    /// What `pacman -S --print` says about `linux-cachyos-server` and its headers.
    const SIMULATION: &str = "\
linux-cachyos-server 7.3.9-1 164873760
linux-cachyos-server-headers 7.3.9-1 74280000
";

    fn plan_with(name: &str, simulation: CommandOutput) -> Result<Option<InstallPlan>, String> {
        let root = FakeRoot::new(name, &KERNELS);
        let answers = vec![
            ("-Q", ok(INSTALLED)),
            ("-Slq", ok(OFFERED)),
            ("-Si", ok(DETAILS)),
            ("-S", simulation),
        ];
        let backend = backend(&root, answers);
        let plan = backend.install_plan(&kernel_of("linux-cachyos-server"), RUNNING);
        let calls = backend.runner.calls.borrow();
        // With the headers, as the running kernel has them.
        assert!(calls.contains(
            &"-S --print --print-format %n %v %s --needed --noconfirm -- \
              linux-cachyos-server linux-cachyos-server-headers"
                .to_string()
        ));
        plan.map_err(|error| error.to_string())
    }

    #[test]
    fn asks_what_an_installation_does() {
        let plan = plan_with("plan", ok(SIMULATION)).unwrap().unwrap();
        assert_eq!(plan.size.download, 164_873_760 + 74_280_000);
        assert_eq!(plan.size.installed / 1_000_000, 512);
        assert!(plan.upgrades.is_empty());
        assert_eq!(plan_with("plan-none", ok("")), Ok(None));
    }

    #[test]
    fn refuses_an_installation_that_upgrades_a_part_of_the_system() {
        let more = format!("nvidia-utils 630.10-1 300000000\n{SIMULATION}");
        let error = plan_with("plan-partial", ok(&more)).unwrap_err();
        assert!(error.contains("also upgrade nvidia-utils"), "{error}");
        assert!(error.contains("pacman -Syu"), "{error}");
    }

    #[test]
    fn an_installation_that_would_fail_is_an_error() {
        let failed = output(
            false,
            ":: unable to satisfy dependency 'missing' required by linux-m\n",
            "error: failed to prepare transaction (could not satisfy dependencies)",
        );
        let error = plan_with("plan-failed", failed).unwrap_err();
        assert!(error.contains("could not satisfy"), "{error}");
        assert!(plan_with("plan-odd", ok("something else\n")).is_err());
    }

    #[test]
    fn old_headers_of_the_kernel_itself_can_be_upgraded() {
        let root = FakeRoot::new("own-upgrade", &KERNELS);
        // On Arch, headers can be installed without their kernel.
        let answers = vec![
            ("-Q", ok("linux-zen-headers 7.3.9.zen1-1\n")),
            (
                "-S",
                ok("linux-zen 7.3.11.zen1-2 1\nlinux-zen-headers 7.3.11.zen1-2 1\n"),
            ),
        ];
        let backend = backend(&root, answers);
        let packages = ["linux-zen".to_string()];
        let plan = backend.simulate_install(&kernel_of("linux-zen"), &packages);
        assert_eq!(plan.unwrap().upgrade, ["linux-zen-headers"]);
    }

    #[test]
    fn a_kernel_of_an_unknown_running_one_comes_alone() {
        let root = FakeRoot::new("alone", &KERNELS);
        let answers = vec![("-Q", ok(INSTALLED)), ("-Slq", ok(OFFERED))];
        let backend = backend(&root, answers);
        let packages = backend.to_install(&kernel_of("linux-cachyos-server"), "7.1-odd");
        assert_eq!(packages.unwrap(), ["linux-cachyos-server"]);
        // The headers of the new kernel are not offered.
        let packages = backend.to_install(&kernel_of("linux-zen"), RUNNING);
        assert_eq!(packages.unwrap(), ["linux-zen"]);
    }

    #[test]
    fn tells_which_packages_need_a_kernel() {
        let root = FakeRoot::new("needed", &KERNELS);
        let kernel = kernel_of("linux-cachyos-lts");
        let needed_by = |answer: CommandOutput| {
            backend(&root, vec![("-Q", ok(INSTALLED)), ("-R", answer)]).needed_by(&kernel)
        };
        let own = "linux-cachyos-lts-headers\nlinux-cachyos-lts\n";
        assert_eq!(needed_by(ok(own)), Ok(Vec::new()));
        let refused = output(
            false,
            ":: removing linux-cachyos-lts breaks dependency 'linux-cachyos-lts' required by a\n\
             :: removing linux-cachyos-lts breaks dependency 'linux-cachyos-lts=6.18' required by b\n",
            "error: failed to prepare transaction (could not satisfy dependencies)",
        );
        assert_eq!(
            needed_by(refused),
            Ok(vec!["a".to_string(), "b".to_string()])
        );
        // Not seen in practice, but anything else that goes is a reason to stop.
        assert_eq!(
            needed_by(ok(&format!("{own}glibc\n"))),
            Ok(vec!["glibc".to_string()])
        );
        assert!(needed_by(output(false, "", "error: odd")).is_err());
    }

    #[test]
    fn reads_sizes() {
        assert_eq!(bytes("0.00 B"), Some(0));
        assert_eq!(bytes("1.50 KiB"), Some(1536));
        assert_eq!(bytes("2.00 GiB"), Some(2 << 30));
        for odd in ["", "1.5", "x MiB", "-1.00 MiB", "1.00 PB"] {
            assert_eq!(bytes(odd), None, "{odd}");
        }
    }
}
