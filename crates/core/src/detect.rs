//! Detection of the distro, architecture, kernel and environment.

use std::fmt;
use std::fs;
use std::path::Path;

use crate::OsRelease;

/// Package manager family supported by KUA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Apt,
    Dnf,
    Pacman,
}

impl Family {
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "debian" | "ubuntu" => Some(Self::Apt),
            "fedora" | "rhel" => Some(Self::Dnf),
            "arch" => Some(Self::Pacman),
            _ => None,
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Apt => "usr/bin/apt-get",
            Self::Dnf => "usr/bin/dnf",
            Self::Pacman => "usr/bin/pacman",
        }
    }
}

impl fmt::Display for Family {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Pacman => "pacman",
        })
    }
}

/// Why KUA must not change anything on this system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsupported {
    Wsl,
    Container,
    Immutable,
    Architecture,
    Distro,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Wsl => "WSL uses a kernel managed by Windows",
            Self::Container => "containers use the kernel of the host",
            Self::Immutable => "immutable distros are not supported",
            Self::Architecture => "only x86 and x86_64 are supported",
            Self::Distro => "only apt, dnf and pacman distros are supported",
        })
    }
}

/// Information about the running system.
#[derive(Debug, Clone)]
pub struct System {
    pub os: OsRelease,
    pub kernel: String,
    pub arch: String,
    pub support: Result<Family, Unsupported>,
}

/// Inspects the system whose filesystem starts at `root` (normally `/`).
pub fn detect(root: &Path) -> System {
    let os = read(root, "etc/os-release")
        .or_else(|| read(root, "usr/lib/os-release"))
        .map(|content| OsRelease::parse(&content))
        .unwrap_or_default();
    let kernel = read_trimmed(root, "proc/sys/kernel/osrelease");
    // The `arch` file only exists on Linux 6.1 and later.
    let mut arch = read_trimmed(root, "proc/sys/kernel/arch");
    if arch.is_empty() {
        arch = std::env::consts::ARCH.to_string();
    }
    let support = check_support(root, &os, &kernel, &arch);

    System {
        os,
        kernel,
        arch,
        support,
    }
}

fn check_support(
    root: &Path,
    os: &OsRelease,
    kernel: &str,
    arch: &str,
) -> Result<Family, Unsupported> {
    let kernel = kernel.to_ascii_lowercase();
    if kernel.contains("microsoft") || kernel.contains("wsl") {
        return Err(Unsupported::Wsl);
    }
    if is_container(root) {
        return Err(Unsupported::Container);
    }
    // SteamOS derives from Arch but has a read-only system.
    if root.join("run/ostree-booted").exists() || os.id == "steamos" {
        return Err(Unsupported::Immutable);
    }
    if !matches!(arch, "x86_64" | "x86" | "i386" | "i486" | "i586" | "i686") {
        return Err(Unsupported::Architecture);
    }
    os.ids()
        .filter_map(Family::from_id)
        .find(|family| root.join(family.program()).exists())
        .ok_or(Unsupported::Distro)
}

fn is_container(root: &Path) -> bool {
    [".dockerenv", "run/.containerenv", "run/systemd/container"]
        .iter()
        .any(|marker| root.join(marker).exists())
}

fn read(root: &Path, file: &str) -> Option<String> {
    fs::read_to_string(root.join(file)).ok()
}

fn read_trimmed(root: &Path, file: &str) -> String {
    read(root, file).unwrap_or_default().trim().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A temporary fake root filesystem, removed on drop.
    struct FakeRoot(PathBuf);

    impl FakeRoot {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir = format!("kua-test-{}-{name}", std::process::id());
            let root = std::env::temp_dir().join(dir);
            for (file, content) in files {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, content).unwrap();
            }
            Self(root)
        }
    }

    impl Drop for FakeRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const KERNEL: (&str, &str) = ("proc/sys/kernel/osrelease", "6.12.0-generic\n");
    const ARCH: (&str, &str) = ("proc/sys/kernel/arch", "x86_64\n");

    fn support(name: &str, files: &[(&str, &str)]) -> Result<Family, Unsupported> {
        detect(&FakeRoot::new(name, files).0).support
    }

    #[test]
    fn detects_derived_apt_distro() {
        let root = FakeRoot::new(
            "mint",
            &[
                ("etc/os-release", "ID=linuxmint\nID_LIKE=\"ubuntu debian\""),
                ("usr/bin/apt-get", ""),
                KERNEL,
                ARCH,
            ],
        );
        let system = detect(&root.0);
        assert_eq!(system.support, Ok(Family::Apt));
        assert_eq!(system.kernel, "6.12.0-generic");
        assert_eq!(system.arch, "x86_64");
    }

    #[test]
    fn detects_dnf_and_pacman() {
        let fedora = [("etc/os-release", "ID=fedora"), ("usr/bin/dnf", ""), ARCH];
        assert_eq!(support("fedora", &fedora), Ok(Family::Dnf));
        let arch = [("etc/os-release", "ID=arch"), ("usr/bin/pacman", ""), ARCH];
        assert_eq!(support("arch", &arch), Ok(Family::Pacman));
    }

    #[test]
    fn rejects_unknown_distro() {
        let files = [("etc/os-release", "ID=gentoo"), ARCH];
        assert_eq!(support("gentoo", &files), Err(Unsupported::Distro));
    }

    #[test]
    fn rejects_wsl() {
        let files = [(
            "proc/sys/kernel/osrelease",
            "5.15.0-microsoft-standard-WSL2",
        )];
        assert_eq!(support("wsl", &files), Err(Unsupported::Wsl));
    }

    #[test]
    fn rejects_container() {
        let files = [(".dockerenv", ""), KERNEL, ARCH];
        assert_eq!(support("docker", &files), Err(Unsupported::Container));
    }

    #[test]
    fn rejects_immutable() {
        let files = [("run/ostree-booted", ""), KERNEL, ARCH];
        assert_eq!(support("ostree", &files), Err(Unsupported::Immutable));
    }

    #[test]
    fn rejects_other_architectures() {
        let files = [("proc/sys/kernel/arch", "aarch64")];
        assert_eq!(support("arm", &files), Err(Unsupported::Architecture));
    }
}
