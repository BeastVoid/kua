//! Which boot loader started the system. Needs no root.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootLoader {
    Grub,
    SystemdBoot,
    Limine,
    Refind,
}

impl fmt::Display for BootLoader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Grub => "GRUB",
            Self::SystemdBoot => "systemd-boot",
            Self::Limine => "Limine",
            Self::Refind => "rEFInd",
        })
    }
}

/// What a boot loader with this interface tells about itself, with UEFI.
pub const LOADER_INFO: &str =
    "sys/firmware/efi/efivars/LoaderInfo-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// Where the partition that UEFI starts from can be mounted. `/boot` is also the place of
/// the kernels without one.
pub const BOOT_PLACES: [&str; 3] = ["boot", "efi", "boot/efi"];
/// Where Limine looks for its settings.
const LIMINE: [&str; 6] = [
    "limine.conf",
    "limine/limine.conf",
    "boot/limine.conf",
    "EFI/limine/limine.conf",
    "EFI/BOOT/limine.conf",
    "EFI/arch-limine/limine.conf",
];

/// The boot loader of the system whose files start at `root`. `None` if it is another one, or if
/// it is not sure: the files of one that was replaced can still be there.
pub fn boot_loader(root: &Path) -> Option<BootLoader> {
    if let Some(name) = loader_info(root) {
        return [
            ("grub", BootLoader::Grub),
            ("systemd-boot", BootLoader::SystemdBoot),
            ("limine", BootLoader::Limine),
            ("refind", BootLoader::Refind),
        ]
        .into_iter()
        .find(|(known, _)| name.contains(known))
        .map(|(_, loader)| loader);
    }

    // The others always tell their name, or need UEFI to start. GRUB puts the path of the kernel
    // before its options, and Limine does not.
    let options = fs::read_to_string(root.join("proc/cmdline")).ok();
    let by_grub = options.map(|options| options.starts_with("BOOT_IMAGE="));
    // Only root may look into the folder.
    let has_grub = ["boot/grub", "boot/grub2"]
        .iter()
        .any(|folder| root.join(folder).is_dir());
    let has_limine = !limine_files(root).is_empty();
    match (has_grub, has_limine) {
        (true, false) if by_grub != Some(false) => Some(BootLoader::Grub),
        (false, true) if by_grub != Some(true) => Some(BootLoader::Limine),
        // GRUB was replaced, and its files stayed. The other way round is not sure, as the
        // options can be copied from one to the other.
        (true, true) if by_grub == Some(false) => Some(BootLoader::Limine),
        _ => None,
    }
}

/// The name that the boot loader gives to itself, in lower case.
fn loader_info(root: &Path) -> Option<String> {
    let bytes = fs::read(root.join(LOADER_INFO)).ok()?;
    // Some flags, and then text of two bytes for each letter.
    let name: Vec<u8> = bytes.into_iter().filter(|byte| *byte != 0).collect();
    Some(String::from_utf8_lossy(&name).to_lowercase())
}

/// The files with the settings of Limine, which are also its menu.
pub fn limine_files(root: &Path) -> Vec<PathBuf> {
    BOOT_PLACES
        .iter()
        .flat_map(|place| LIMINE.map(|file| root.join(place).join(file)))
        .filter(|file| file.exists())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The boot loader of a system with these files, which are removed afterwards.
    fn found(name: &str, files: &[(&str, &str)]) -> Option<BootLoader> {
        let root = std::env::temp_dir().join(format!("kua-loader-{}-{name}", std::process::id()));
        for (file, text) in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let loader = boot_loader(&root);
        let _ = fs::remove_dir_all(&root);
        loader
    }

    const GRUB: (&str, &str) = ("boot/grub/grub.cfg", "");
    const LIMINE_CONF: (&str, &str) = ("boot/limine.conf", "");
    // From Xubuntu, Nobara and CachyOS.
    const BY_GRUB: (&str, &str) = (
        "proc/cmdline",
        "BOOT_IMAGE=/boot/vmlinuz-7.3.0-23-generic root=UUID=1 ro\n",
    );
    const BY_GRUB_2: (&str, &str) = (
        "proc/cmdline",
        "BOOT_IMAGE=(hd0,gpt1)/vmlinuz-7.3.8-201.nobara.fc44.x86_64 root=UUID=1 ro\n",
    );
    const BY_LIMINE: (&str, &str) = ("proc/cmdline", "quiet splash rw root=UUID=1\n");

    #[test]
    fn finds_what_started_the_system() {
        let grub = Some(BootLoader::Grub);
        let limine = Some(BootLoader::Limine);
        assert_eq!(found("grub", &[GRUB, BY_GRUB]), grub);
        let fedora = [("boot/grub2/grubenv", ""), BY_GRUB_2];
        assert_eq!(found("grub2", &fedora), grub);
        assert_eq!(found("limine", &[LIMINE_CONF, BY_LIMINE]), limine);
        // The files of GRUB are only left over.
        assert_eq!(found("old-grub", &[GRUB, LIMINE_CONF, BY_LIMINE]), limine);
        // Without the options of the kernel, the files count if there is one.
        assert_eq!(found("grub-files", &[GRUB]), grub);
        assert_eq!(found("limine-files", &[LIMINE_CONF]), limine);
    }

    #[test]
    fn says_nothing_when_it_is_not_sure() {
        assert_eq!(found("nothing", &[]), None);
        assert_eq!(found("both", &[GRUB, LIMINE_CONF]), None);
        assert_eq!(found("copied", &[GRUB, LIMINE_CONF, BY_GRUB]), None);
        // Something else started it: the kernel itself, or Syslinux.
        assert_eq!(found("stub", &[GRUB, BY_LIMINE]), None);
        assert_eq!(found("syslinux", &[BY_GRUB]), None);
    }

    #[test]
    fn believes_what_the_boot_loader_says() {
        let says = |name: &str, text: &str| {
            let wide: String = text.chars().flat_map(|c| [c, '\0']).collect();
            let info = format!("\u{6}\0\0\0{wide}\0\0");
            found(name, &[GRUB, BY_GRUB, (LOADER_INFO, &info)])
        };
        for (name, text, loader) in [
            ("says-grub", "GRUB 2.12-9+deb13u4", BootLoader::Grub),
            (
                "says-systemd",
                "systemd-boot 257.9-1~deb13u1",
                BootLoader::SystemdBoot,
            ),
            ("says-limine", "Limine 11.3.0", BootLoader::Limine),
            ("says-refind", "rEFInd 0.14.2", BootLoader::Refind),
        ] {
            assert_eq!(says(name, text), Some(loader));
        }
        assert_eq!(says("says-other", "ZFSBootMenu"), None);
    }
}
