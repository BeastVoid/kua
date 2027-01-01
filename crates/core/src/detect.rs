//! Detection of the distro, architecture, kernel, boot loader and environment.

use std::fmt;
use std::fs;
use std::path::Path;

use crate::{boot_loader, BootLoader, OsRelease};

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
    /// `None` if it is not one that KUA knows, or if it is not sure.
    pub boot_loader: Option<BootLoader>,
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
        boot_loader: boot_loader(root),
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
    if root.join("run/ostree-booted").exists() || os.id == "steamos" || usr_is_read_only(root) {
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

/// Whether the filesystem of `/usr` is mounted read-only, as on immutable distros.
/// An unreadable mount table means no.
fn usr_is_read_only(root: &Path) -> bool {
    read(root, "proc/self/mountinfo").is_some_and(|table| mount_is_read_only(&table, "/usr"))
}

/// Looks up the mount that holds `path` in the text of `/proc/self/mountinfo`.
///
/// A line is: `id parent major:minor root mount-point mount-options [tags] - type source
/// super-options`. Only the options of the mount count, not those of the filesystem.
fn mount_is_read_only(table: &str, path: &str) -> bool {
    let mut found: Option<(usize, bool)> = None;
    for line in table.lines() {
        let mut fields = line.split(' ');
        let (Some(point), Some(options)) = (fields.nth(4), fields.next()) else {
            continue;
        };
        let point = unescape(point);
        let holds = path == point
            || point == "/"
            || path
                .strip_prefix(point.as_str())
                .is_some_and(|rest| rest.starts_with('/'));
        // The longest mount point wins, and the last of equals, as it is stacked on top.
        if holds && found.is_none_or(|(length, _)| point.len() >= length) {
            found = Some((point.len(), options.split(',').any(|option| option == "ro")));
        }
    }
    found.is_some_and(|(_, read_only)| read_only)
}

/// Decodes the `\040` style octal escapes of the mount table.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if let Some(byte) = octal_byte(&bytes[index + 1..]) {
                decoded.push(byte);
                index += 4;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The byte written as three octal digits at the start of `digits`.
fn octal_byte(digits: &[u8]) -> Option<u8> {
    let digits = digits.get(..3)?;
    if !digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
        return None;
    }
    let value = digits
        .iter()
        .fold(0u32, |sum, digit| sum * 8 + u32::from(digit - b'0'));
    u8::try_from(value).ok()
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

    const ROOT_RW: &str = "22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw\n";
    const ROOT_RO: &str = "22 1 8:2 / / ro,relatime shared:1 - ext4 /dev/sda2 ro\n";
    const USR_RO: &str = "23 22 8:3 / /usr ro,relatime shared:2 - ext4 /dev/sda3 rw\n";
    const USR_RW: &str = "23 22 8:3 / /usr rw,relatime shared:2 - ext4 /dev/sda3 rw\n";

    fn apt_system(name: &str, mounts: &str) -> Result<Family, Unsupported> {
        let files = [
            ("etc/os-release", "ID=debian"),
            ("usr/bin/apt-get", ""),
            KERNEL,
            ARCH,
            ("proc/self/mountinfo", mounts),
        ];
        support(name, &files)
    }

    #[test]
    fn accepts_a_writable_system() {
        assert_eq!(apt_system("mount-rw", ROOT_RW), Ok(Family::Apt));
        let separate = format!("{ROOT_RW}{USR_RW}");
        assert_eq!(apt_system("mount-usr-rw", &separate), Ok(Family::Apt));
    }

    #[test]
    fn rejects_a_read_only_root() {
        assert_eq!(apt_system("mount-ro", ROOT_RO), Err(Unsupported::Immutable));
    }

    #[test]
    fn rejects_a_read_only_usr_on_a_writable_root() {
        let mounts = format!("{ROOT_RW}{USR_RO}");
        assert_eq!(
            apt_system("mount-usr-ro", &mounts),
            Err(Unsupported::Immutable)
        );
    }

    #[test]
    fn accepts_a_writable_usr_on_a_read_only_root() {
        let mounts = format!("{ROOT_RO}{USR_RW}");
        assert_eq!(apt_system("mount-usr-rw-root-ro", &mounts), Ok(Family::Apt));
    }

    #[test]
    fn does_not_block_without_a_readable_mount_table() {
        let files = [
            ("etc/os-release", "ID=debian"),
            ("usr/bin/apt-get", ""),
            KERNEL,
            ARCH,
        ];
        assert_eq!(support("mount-missing", &files), Ok(Family::Apt));
        assert_eq!(
            apt_system("mount-garbage", "garbage\n\nx y z\n"),
            Ok(Family::Apt)
        );
    }

    #[test]
    fn reads_only_the_options_of_the_mount() {
        // `ro` is a super block option here, the mount itself is writable.
        let table = "22 1 8:2 / / rw,relatime - ext4 /dev/sda2 ro,errors=remount-ro\n";
        assert!(!mount_is_read_only(table, "/usr"));
        // An option that only contains the letters is not `ro`.
        let table = "22 1 8:2 / / rw,nosuid,errors=ro,relatime - ext4 /dev/sda2 rw\n";
        assert!(!mount_is_read_only(table, "/usr"));
    }

    #[test]
    fn uses_the_longest_and_the_last_mount_point() {
        // A read-only mount below /usr does not make /usr read-only.
        let below = format!("{ROOT_RW}23 22 8:3 / /usr/lib ro - ext4 /dev/sda3 rw\n");
        assert!(!mount_is_read_only(&below, "/usr"));
        // A name that only starts like /usr is another place.
        let near = format!("{ROOT_RW}23 22 8:3 / /usr2 ro - ext4 /dev/sda3 rw\n");
        assert!(!mount_is_read_only(&near, "/usr"));
        // Stacked mounts: the last one is the visible one.
        let stacked = format!("{ROOT_RW}{USR_RW}24 22 8:3 / /usr ro - ext4 /dev/sda3 rw\n");
        assert!(mount_is_read_only(&stacked, "/usr"));
        let reverse = format!("{ROOT_RW}{USR_RO}24 22 8:3 / /usr rw - ext4 /dev/sda3 rw\n");
        assert!(!mount_is_read_only(&reverse, "/usr"));
    }

    #[test]
    fn decodes_escaped_mount_points() {
        assert_eq!(unescape("/mnt/a\\040b\\134c\\011d"), "/mnt/a b\\c\td");
        assert_eq!(unescape("/plain"), "/plain");
        // Not three octal digits, or more than a byte: kept as written.
        assert_eq!(unescape("/a\\04"), "/a\\04");
        assert_eq!(unescape("/a\\999"), "/a\\999");
        assert_eq!(unescape("/a\\777"), "/a\\777");
        assert_eq!(unescape("trailing\\"), "trailing\\");

        let table = format!("{ROOT_RW}40 22 8:4 / /srv/my\\040disk ro - ext4 /dev/sda4 rw\n");
        assert!(mount_is_read_only(&table, "/srv/my disk/file"));
        assert!(!mount_is_read_only(&table, "/usr"));
    }

    #[test]
    fn ignores_malformed_lines() {
        let table = "short line\n1 2 3\n\n22 1 8:2 / / rw - ext4 /dev/sda2 rw\n";
        assert!(!mount_is_read_only(table, "/usr"));
        assert!(!mount_is_read_only("", "/usr"));
    }
}
