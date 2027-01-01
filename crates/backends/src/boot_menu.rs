//! Whether the menu of the boot loader has a kernel, and a new menu for GRUB on Arch, which
//! does not update it by itself.

use std::fs;
use std::path::{Path, PathBuf};

use kua_core::Kernel;

use crate::grub::loader_name;
use crate::language::{in_language, system_language, ENV};
use crate::CommandRunner;

const GRUB_MENU: &str = "boot/grub/grub.cfg";
// An absolute path, so that `PATH` cannot replace the program.
const GRUB_MKCONFIG: &str = "/usr/bin/grub-mkconfig";

/// Where the partition that UEFI starts from can be mounted. `/boot` is also the place of
/// the kernels without one.
const PLACES: [&str; 3] = ["boot", "efi", "boot/efi"];
/// Where Limine looks for its settings.
const LIMINE: [&str; 6] = [
    "limine.conf",
    "limine/limine.conf",
    "boot/limine.conf",
    "EFI/limine/limine.conf",
    "EFI/BOOT/limine.conf",
    "EFI/arch-limine/limine.conf",
];
/// What starts a line with the image of a kernel, for Limine, GRUB and systemd-boot.
const KEYS: [&str; 8] = [
    "path",
    "kernel_path",
    "image_path",
    "linux",
    "linuxefi",
    "efi",
    "uki",
    "chainloader",
];

/// Whether the menu has a kernel with one of the `names`: its package or its release. `None`
/// if it is not sure which boot loader starts the system, or its menu was not found.
pub(crate) fn is_in_menu(root: &Path, names: &[&str]) -> Option<bool> {
    let limine = limine_files(root);
    let grub: Vec<PathBuf> = [root.join(GRUB_MENU)]
        .into_iter()
        .filter(|file| file.exists())
        .collect();
    let mut images = Vec::new();
    let files = match loader_name(root).map(|name| name.to_lowercase()) {
        Some(name) if name.contains("limine") => limine,
        Some(name) if name.contains("grub") => grub,
        Some(name) if name.contains("systemd-boot") => {
            // It also shows the images here that have no file with settings.
            images = files_in(root, "EFI/Linux", "efi")
                .iter()
                .map(|file| file.to_string_lossy().into_owned())
                .collect();
            files_in(root, "loader/entries", "conf")
        }
        Some(_) => return None,
        // Not every one tells its name, and none does without UEFI. The files of one that is
        // not in use any more can be there too.
        None if grub.is_empty() => limine,
        None if limine.is_empty() => grub,
        None => return None,
    };
    if files.is_empty() && images.is_empty() {
        return None;
    }
    for file in files {
        images.extend(images_in(&fs::read_to_string(file).ok()?));
    }
    Some(has_one(&images, names))
}

fn has_one(images: &[String], names: &[&str]) -> bool {
    let is_one = |image: &String| names.iter().any(|name| is_image_of(image, name));
    images.iter().any(is_one)
}

/// Whether [`update_menu`] is for this system: GRUB starts it, as far as can be known. Needs
/// no root.
pub fn can_update_menu(root: &Path) -> bool {
    let is_grub = match loader_name(root) {
        Some(name) => name.to_lowercase().contains("grub"),
        None => limine_files(root).is_empty(),
    };
    let program = root.join(GRUB_MKCONFIG.trim_start_matches('/'));
    is_grub && root.join(GRUB_MENU).exists() && program.exists()
}

/// Makes the menu of GRUB again. The new one is made in another file, and only takes the place
/// of the old one if it has every kernel of `installed`. The old one is kept next to it, as
/// people can change it by hand.
pub(crate) fn update_menu(
    runner: &dyn CommandRunner,
    root: &Path,
    installed: &[Kernel],
    progress: &mut dyn FnMut(&str),
) -> Result<(), String> {
    if !can_update_menu(root) {
        return Err("GRUB does not start this system".to_string());
    }
    // It can be a link.
    let menu = fs::canonicalize(root.join(GRUB_MENU)).map_err(|error| error.to_string())?;
    let new = menu.with_extension("cfg.kua-new");
    let language = system_language(root);
    let result = make_menu(runner, &language, &menu, &new, installed, progress);
    if result.is_err() {
        // `grub-mkconfig` writes to a file of its own first, and leaves it if it fails.
        for file in [&new, &menu.with_extension("cfg.kua-new.new")] {
            let _ = fs::remove_file(file);
        }
    }
    result
}

fn make_menu(
    runner: &dyn CommandRunner,
    language: &str,
    menu: &Path,
    new: &Path,
    installed: &[Kernel],
    progress: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let new_path = new.to_string_lossy();
    let args = in_language(language, GRUB_MKCONFIG, &["-o", &new_path]);
    match runner.run_streaming(ENV, &args, progress) {
        Ok(true) => {}
        Ok(false) => return Err("grub-mkconfig failed, so the menu did not change".to_string()),
        Err(error) => return Err(error.to_string()),
    }
    // It can end well with a menu that has no kernels.
    let text =
        fs::read_to_string(new).map_err(|error| format!("could not read the new menu: {error}"))?;
    let images = images_in(&text);
    let missing = |kernel: &&Kernel| !has_one(&images, &[&kernel.package]);
    if let Some(kernel) = installed.iter().find(missing) {
        return Err(format!(
            "the new menu lacks {}, so the old one stays",
            kernel.package
        ));
    }
    let replace = || {
        fs::set_permissions(new, fs::metadata(menu)?.permissions())?;
        fs::File::options().append(true).open(new)?.sync_all()?;
        // A menu that did not change since KUA made it is not worth a copy, which would take the
        // place of the one that someone changed by hand. The copy is made after the menu.
        let old = menu.with_extension("cfg.kua-old");
        let changed = |file: &Path| fs::metadata(file).and_then(|data| data.modified());
        let unchanged =
            changed(&old).is_ok_and(|copy| changed(menu).is_ok_and(|menu| menu <= copy));
        if !unchanged {
            fs::copy(menu, &old)?;
        }
        let copy = fs::File::options().append(true).open(&old)?;
        copy.set_modified(std::time::SystemTime::now())?;
        fs::rename(new, menu)
    };
    replace().map_err(|error: std::io::Error| format!("could not replace the menu: {error}"))
}

fn limine_files(root: &Path) -> Vec<PathBuf> {
    PLACES
        .iter()
        .flat_map(|place| LIMINE.map(|file| root.join(place).join(file)))
        .filter(|file| file.exists())
        .collect()
}

fn files_in(root: &Path, folder: &str, ending: &str) -> Vec<PathBuf> {
    PLACES
        .iter()
        .filter_map(|place| fs::read_dir(root.join(place).join(folder)).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
        .filter(|file| file.extension().is_some_and(|end| end == ending))
        .collect()
}

/// The images of kernels in the settings of a boot loader.
fn images_in(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let key = words.next()?.trim_end_matches(':').to_lowercase();
            KEYS.contains(&key.as_str()).then(|| words.next())?
        })
        .map(String::from)
        .collect()
}

/// Whether the path of an image has the name as one of its parts, or at the end of one:
/// `/vmlinuz-linux-zen`, `/<id>/linux-zen/vmlinuz#<hash>`, `/EFI/Linux/arch-linux-zen.efi`
/// or `/<id>/<release>/linux`.
fn is_image_of(image: &str, name: &str) -> bool {
    let image = image.split('#').next().unwrap_or_default();
    let parts: Vec<&str> = image.split(['/', '\\']).collect();
    let last = parts.len() - 1;
    parts.iter().enumerate().any(|(index, part)| {
        // Some call the file of every kernel `linux`, which is a package too.
        if index == last && *part == "linux" {
            return false;
        }
        let part = part.strip_suffix(".efi").unwrap_or(part);
        let before = part.strip_suffix(name);
        before.is_some_and(|rest| rest.is_empty() || rest.ends_with(['-', '_']))
    })
}

#[cfg(test)]
mod tests {
    use kua_core::{BackendError, KernelVersion};

    use crate::grub::LOADER;
    use crate::pacman::tests::FakeRoot;
    use crate::CommandOutput;

    use super::*;

    fn root(name: &str, files: &[(&str, &str)]) -> FakeRoot {
        let root = FakeRoot::new(&format!("menu-{name}"), &[]);
        for (file, text) in files {
            root.write(file, text);
        }
        root
    }

    /// As UEFI keeps it: flags, and two bytes for each letter.
    fn set_loader(root: &FakeRoot, name: &str) {
        let wide: String = name.chars().flat_map(|c| [c, '\0']).collect();
        root.write(
            LOADER.trim_start_matches('/'),
            &format!("\u{6}\0\0\0{wide}\0\0"),
        );
    }

    /// From CachyOS, shorter. The last entry is a snapshot, which can have a removed kernel.
    const LIMINE_CONF: &str = "\
timeout: 5
/+CachyOS
  //linux-cachyos
  comment: kernel-id=linux-cachyos
  protocol: linux
  module_path: boot():/93287cd6/linux-cachyos/initramfs#cc058948
  path: boot():/93287cd6/linux-cachyos/vmlinuz#fa247265
  cmdline: quiet rw
     ///8 | 2026-12-20 00:20:10
     ////linux-cachyos-lts
     comment: kernel-id=linux-cachyos-lts
     protocol: linux
     path: boot():/93287cd6/limine_history/vmlinuz_sha256_b92c0285#01f2827b
";

    #[test]
    fn finds_a_kernel_in_limine() {
        let root = root("limine", &[("boot/limine.conf", LIMINE_CONF)]);
        assert_eq!(is_in_menu(&root.0, &["linux-cachyos"]), Some(true));
        // Only a snapshot has it, and the other one only shares the start of its name.
        assert_eq!(is_in_menu(&root.0, &["linux-cachyos-lts"]), Some(false));
        assert_eq!(is_in_menu(&root.0, &["linux"]), Some(false));
        // The files of another boot loader make it unsure, until UEFI tells which one it is.
        root.write("boot/grub/grub.cfg", "");
        assert_eq!(is_in_menu(&root.0, &["linux-cachyos"]), None);
        set_loader(&root, "Limine 11.3.0");
        assert_eq!(is_in_menu(&root.0, &["linux-cachyos"]), Some(true));
        set_loader(&root, "GRUB 2.14");
        assert_eq!(is_in_menu(&root.0, &["linux-cachyos"]), Some(false));
    }

    #[test]
    fn finds_a_kernel_in_grub() {
        let config = "menuentry 'Arch Linux, with Linux linux-zen' {\n\
                      \techo 'Loading Linux linux-lts ...'\n\
                      \tlinux\t/@/boot/vmlinuz-linux-zen root=UUID=1 rw\n\
                      \tinitrd\t/@/boot/initramfs-linux-zen.img\n}\n";
        let root = root("grub", &[("boot/grub/grub.cfg", config)]);
        assert_eq!(is_in_menu(&root.0, &["linux-zen"]), Some(true));
        assert_eq!(is_in_menu(&root.0, &["linux-lts"]), Some(false));
        assert_eq!(is_in_menu(&root.0, &["linux"]), Some(false));
    }

    #[test]
    fn finds_a_kernel_in_systemd_boot() {
        let root = root(
            "systemd-boot",
            &[
                (
                    "boot/loader/entries/arch.conf",
                    "title Arch\n#linux /vmlinuz-linux-rt\nlinux /vmlinuz-linux-zen\n",
                ),
                (
                    "efi/loader/entries/id-6.18.71-2-lts.conf",
                    "linux /id/6.18.71-2-lts/linux\n",
                ),
                ("efi/EFI/Linux/arch-linux-hardened.efi", ""),
            ],
        );
        // Its files can stay after it is replaced.
        assert_eq!(is_in_menu(&root.0, &["linux-zen"]), None);
        set_loader(&root, "systemd-boot 262.2-1-arch");
        for name in ["linux-zen", "6.18.71-2-lts", "linux-hardened"] {
            assert_eq!(is_in_menu(&root.0, &[name]), Some(true), "{name}");
        }
        for name in ["linux-rt", "linux", "7.3.11-arch1-2"] {
            assert_eq!(is_in_menu(&root.0, &[name]), Some(false), "{name}");
        }
    }

    /// A `grub-mkconfig` that writes this text, or fails.
    struct Mkconfig(Option<&'static str>);

    impl CommandRunner for Mkconfig {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            assert_eq!(program, ENV);
            let expected = ["--unset=LC_ALL", "LANG=es_ES.UTF-8", GRUB_MKCONFIG, "-o"];
            assert_eq!(args[..4], expected);
            // The real one can leave a file when it fails.
            fs::write(args[4], self.0.unwrap_or("half")).unwrap();
            if self.0.is_none() {
                fs::write(format!("{}.new", args[4]), "half").unwrap();
            }
            Ok(CommandOutput {
                success: self.0.is_some(),
                ..CommandOutput::default()
            })
        }
    }

    #[test]
    fn only_a_good_menu_takes_the_place_of_the_old_one() {
        let old = "linux /boot/vmlinuz-linux\nlinux /boot/vmlinuz-linux-zen\n";
        let root = root(
            "update",
            &[
                ("boot/grub/grub.cfg", old),
                ("usr/bin/grub-mkconfig", ""),
                ("etc/locale.conf", "LC_TIME=C\nLANG=\"es_ES.UTF-8\"\n"),
            ],
        );
        let folder = root.0.join("boot/grub");
        let read = |name: &str| fs::read_to_string(folder.join(name)).ok();
        let installed = ["linux", "linux-lts"].map(|package| Kernel {
            package: package.to_string(),
            version: KernelVersion::parse("7.3.11-1").unwrap(),
        });
        let update = |text| update_menu(&Mkconfig(text), &root.0, &installed, &mut |_| {});

        // It failed, or lacks a kernel.
        for (text, reason) in [
            (None, "grub-mkconfig failed"),
            (Some("linux /boot/vmlinuz-linux\n"), "lacks linux-lts"),
        ] {
            let error = update(text).unwrap_err();
            assert!(error.contains(reason), "{error}");
            assert_eq!(read("grub.cfg").as_deref(), Some(old));
            assert_eq!(read("grub.cfg.kua-new"), None);
            assert_eq!(read("grub.cfg.kua-new.new"), None);
            assert_eq!(read("grub.cfg.kua-old"), None);
        }

        let good = "linux /boot/vmlinuz-linux\nlinux /boot/vmlinuz-linux-lts\n";
        assert_eq!(update(Some(good)), Ok(()));
        assert_eq!(read("grub.cfg").as_deref(), Some(good));
        assert_eq!(read("grub.cfg.kua-old").as_deref(), Some(old));
        assert_eq!(read("grub.cfg.kua-new"), None);

        // The copy stays until someone changes the menu again.
        for _ in 0..3 {
            assert_eq!(update(Some(good)), Ok(()));
            assert_eq!(read("grub.cfg.kua-old").as_deref(), Some(old));
        }
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let menu = fs::File::options()
            .append(true)
            .open(folder.join("grub.cfg"));
        menu.unwrap().set_modified(later).unwrap();
        assert_eq!(update(Some(good)), Ok(()));
        assert_eq!(read("grub.cfg.kua-old").as_deref(), Some(good));

        // Another boot loader, or maybe.
        root.write("boot/limine.conf", "");
        assert!(!can_update_menu(&root.0));
        assert!(update(Some(good)).is_err());
        set_loader(&root, "GRUB 2.16");
        assert!(can_update_menu(&root.0));
        set_loader(&root, "Limine 12");
        assert!(!can_update_menu(&root.0));
    }

    #[test]
    fn says_nothing_about_what_it_does_not_know() {
        let root = root("unknown", &[("boot/vmlinuz-linux", "")]);
        assert_eq!(is_in_menu(&root.0, &["linux"]), None);
        set_loader(&root, "rEFInd 0.14.2");
        root.write("boot/grub/grub.cfg", "linux /boot/vmlinuz-linux\n");
        assert_eq!(is_in_menu(&root.0, &["linux"]), None);
        // Its partition is not mounted.
        set_loader(&root, "systemd-boot 262");
        assert_eq!(is_in_menu(&root.0, &["linux"]), None);
    }
}
