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

/// Where Linux shows the variables of UEFI. Everyone can read the ones used here.
const VARIABLES: &str = "sys/firmware/efi/efivars";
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
        return known(&name);
    }

    // Not every one tells its name. GRUB puts the path of the kernel before its options.
    let options = fs::read_to_string(root.join("proc/cmdline")).ok();
    let by_grub = options.map(|options| options.starts_with("BOOT_IMAGE="));
    // Only root may look into the folder.
    let has_grub = ["boot/grub", "boot/grub2"]
        .iter()
        .any(|folder| root.join(folder).is_dir());
    let has_limine = !limine_files(root).is_empty();
    match (by_grub, boot_entry(root)) {
        // It is not sure, as the options can be copied from GRUB to the other one, or the other
        // one can start GRUB.
        (Some(true), Some(other)) if other != BootLoader::Grub => None,
        (Some(true), _) => (has_grub && !has_limine).then_some(BootLoader::Grub),
        // GRUB was replaced, and its files and its entry can stay.
        (_, Some(other)) if other != BootLoader::Grub => Some(other),
        (Some(false), _) => has_limine.then_some(BootLoader::Limine),
        // Without the options of the kernel, the files count if there is one.
        (None, _) => match (has_grub, has_limine) {
            (true, false) => Some(BootLoader::Grub),
            (false, true) => Some(BootLoader::Limine),
            _ => None,
        },
    }
}

/// The boot loader whose name is in a text in lower case.
fn known(text: &str) -> Option<BootLoader> {
    [
        ("refind", BootLoader::Refind),
        ("systemd-boot", BootLoader::SystemdBoot),
        ("limine", BootLoader::Limine),
        ("grub", BootLoader::Grub),
    ]
    .into_iter()
    .find(|(name, _)| text.contains(name))
    .map(|(_, loader)| loader)
}

/// The boot loader in the entry that UEFI started, which has its name and the path of its file,
/// such as `\EFI\refind\refind_x64.efi`.
fn boot_entry(root: &Path) -> Option<BootLoader> {
    let variable = |name: &str| {
        let file = format!("{VARIABLES}/{name}-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        fs::read(root.join(file)).ok()
    };
    // Some flags, and then its number, with the low byte first.
    let [.., low, high] = variable("BootCurrent")?[..] else {
        return None;
    };
    let entry = variable(&format!("Boot{high:02X}{low:02X}"))?;
    known(&text_of(&entry))
}

/// The name that the boot loader gives to itself, in lower case.
fn loader_info(root: &Path) -> Option<String> {
    let name = text_of(&fs::read(root.join(LOADER_INFO)).ok()?);
    // Linux 7.4 writes its own one if the boot loader did not.
    (!name.contains("linux efi stub")).then_some(name)
}

/// The text of a variable of UEFI, in lower case. It has two bytes for each letter, and other
/// things before and after it.
fn text_of(variable: &[u8]) -> String {
    let bytes: Vec<u8> = variable.iter().copied().filter(|byte| *byte != 0).collect();
    String::from_utf8_lossy(&bytes).to_lowercase()
}

/// The files with the settings of Limine, which are also its menu. Each one once: on FAT, which
/// ignores case, `/boot/efi/limine` is the same folder as `/boot/EFI/limine`.
pub fn limine_files(root: &Path) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    BOOT_PLACES
        .iter()
        .flat_map(|place| LIMINE.map(|file| root.join(place).join(file)))
        .filter(|file| {
            let Ok(data) = fs::metadata(file) else {
                return false;
            };
            #[cfg(unix)]
            let id = {
                use std::os::unix::fs::MetadataExt;
                format!("{}:{}", data.dev(), data.ino())
            };
            #[cfg(not(unix))]
            let id = {
                let _ = data;
                file.to_string_lossy().to_lowercase()
            };
            let new = !seen.contains(&id);
            seen.push(id);
            new
        })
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

    // A link stands for the other name of the same folder on FAT.
    #[cfg(unix)]
    #[test]
    fn counts_each_file_of_limine_once() {
        let root = std::env::temp_dir().join(format!("kua-loader-{}-fat", std::process::id()));
        fs::create_dir_all(root.join("boot/EFI/limine")).unwrap();
        fs::write(root.join("boot/EFI/limine/limine.conf"), "").unwrap();
        std::os::unix::fs::symlink("EFI", root.join("boot/efi")).unwrap();
        let files = limine_files(&root);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(files, [root.join("boot/EFI/limine/limine.conf")]);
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

    /// As UEFI keeps a text.
    fn wide(text: &str) -> String {
        text.chars().flat_map(|c| [c, '\0']).collect()
    }

    /// The boot loader of a system with UEFI that started this entry, from the two new VMs and
    /// others. The entry before it is for GRUB.
    fn with_entry(name: &str, entry: &str, files: &[(&str, &str)]) -> Option<BootLoader> {
        let file = |name: &str| format!("{VARIABLES}/{name}-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        let entry = format!("\u{1}\0\0\0l\0{}\0\0\u{4}", wide(entry));
        let old = wide("Old \\EFI\\old\\grubx64.efi");
        let stub = format!("\u{6}\0\0\0{}", wide("Linux EFI stub 7.4.0-6-cachyos"));
        let (current, used, other) = (file("BootCurrent"), file("Boot000A"), file("Boot0009"));
        let mut all = vec![
            (current.as_str(), "\u{6}\0\0\0\n\0"),
            (&used, &entry),
            (&other, &old),
            (LOADER_INFO, &stub),
        ];
        all.extend(files);
        found(name, &all)
    }

    #[test]
    fn reads_the_entry_that_uefi_started() {
        let refind = "rEFInd Boot Manager \\EFI\\refind\\refind_x64.efi";
        let fedora = "Fedora \\EFI\\fedora\\shimx64.efi";
        let limine = "Limine \\EFI\\limine\\limine_x64.efi";
        let grub = "GRUB \\EFI\\GRUB\\grubx64.efi";
        let by_refind = (
            "proc/cmdline",
            "quiet rw initrd=\\initramfs-linux-cachyos.img\n",
        );
        for (name, entry, files, loader) in [
            ("refind", refind, vec![by_refind], Some(BootLoader::Refind)),
            (
                "refind-old-grub",
                refind,
                vec![by_refind, GRUB],
                Some(BootLoader::Refind),
            ),
            (
                "uefi-limine",
                limine,
                vec![BY_LIMINE, GRUB],
                Some(BootLoader::Limine),
            ),
            (
                "uefi-grub",
                grub,
                vec![BY_GRUB, GRUB],
                Some(BootLoader::Grub),
            ),
            ("shim", fedora, vec![BY_GRUB, GRUB], Some(BootLoader::Grub)),
            // rEFInd started GRUB, or got a copy of its options.
            ("refind-to-grub", refind, vec![BY_GRUB, GRUB], None),
            // The entry of GRUB can start something else.
            ("grub-to-stub", grub, vec![by_refind, GRUB], None),
        ] {
            assert_eq!(with_entry(name, entry, &files), loader, "{name}");
        }
    }

    #[test]
    fn believes_what_the_boot_loader_says() {
        let says = |name: &str, text: &str| {
            let info = format!("\u{6}\0\0\0{}\0\0", wide(text));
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
