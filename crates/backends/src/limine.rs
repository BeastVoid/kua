//! Which kernel Limine starts.
//!
//! Its settings are also its menu, in one file. `default_entry` takes the path of an entry, such
//! as `CachyOS/linux-cachyos`, which stays right when other kernels come and go. KUA writes that
//! line with a comment that keeps the old one, which "Always the newest" puts back. The tools of
//! CachyOS keep both when they make the menu again.
//!
//! Limine can only start a kernel once with UEFI, where it reads the variable of systemd-boot.

use std::fs::{self, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use kua_core::protocol::Action;
use kua_core::{limine_files, Family, Kernel, Problem};

use crate::boot_menu::{images_in, is_image_of};
use crate::systemd_boot::{choose, chosen, kernel_names, BOOTCTL, ONCE};
use crate::{CommandRunner, SystemRunner};

/// The comment before the line of KUA, with the line that was there before, or nothing.
const MARK: &str = "# Written by KUA, it was: ";
const KEY: &str = "default_entry:";
/// Enrolls the hash of the settings in the file of Limine again, if the system uses that. Limine
/// would not start with a changed file then.
const ENROLL: &str = "/usr/bin/limine-enroll-config";
/// What the tools of Limine lock with `flock` while they change its files. On CachyOS, one of them
/// writes the menu again in the background after each snapshot.
const LOCK: &str = "/run/lock/boot-partition.lock";
/// How long they wait for it too.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct Limine<R = SystemRunner> {
    runner: R,
    /// Where the system starts, `/` except in tests.
    root: PathBuf,
    family: Family,
}

impl<R: CommandRunner> Limine<R> {
    pub(crate) fn new(runner: R, root: &Path, family: Family) -> Self {
        Self {
            runner,
            root: root.to_path_buf(),
            family,
        }
    }

    /// The file with the settings. `None` if there are more, as it is not sure which one counts.
    fn file(&self) -> Option<PathBuf> {
        let mut files = limine_files(&self.root).into_iter();
        let file = files.next()?;
        files.next().is_none().then_some(file)
    }

    pub(crate) fn is_used(&self) -> bool {
        self.file().is_some()
    }

    /// Whether a kernel can start once: only with UEFI, and `bootctl` to write the variable.
    fn can_start_once(&self) -> bool {
        self.root.join("sys/firmware/efi").is_dir() && self.path(BOOTCTL).exists()
    }

    fn read(&self) -> Result<String, std::io::Error> {
        let file = self.file().ok_or(ErrorKind::NotFound)?;
        fs::read_to_string(file)
    }

    /// Whether the user chose the kernel of `package` with KUA. Needs no root if everyone can read
    /// the settings.
    pub(crate) fn is_default(&self, package: &str) -> bool {
        let Ok(text) = self.read() else {
            return false;
        };
        let chosen = default_of(&text);
        has_mark(&text) && chosen.is_some() && chosen == self.entry_path(&text, package).as_deref()
    }

    pub(crate) fn has_choice(&self) -> bool {
        self.read().is_ok_and(|text| has_mark(&text)) || chosen(&self.root, ONCE).is_some()
    }

    /// Why `action` would not work. If only root can read the settings, it is asked again then.
    pub(crate) fn refusal(
        &self,
        action: Action,
        kernel: &Kernel,
        as_root: bool,
    ) -> Option<Problem> {
        match action {
            Action::SetDefault | Action::StartOnce => {}
            _ => return None,
        }
        if !self.is_used() {
            return Some(Problem::NotInBootMenu);
        }
        if action == Action::StartOnce && !self.can_start_once() {
            return Some(Problem::OnceNeedsUefi);
        }
        match self.read() {
            Ok(text) => self
                .entry_path(&text, &kernel.package)
                .is_none()
                .then_some(Problem::NotInBootMenu),
            Err(error) if error.kind() == ErrorKind::PermissionDenied && !as_root => None,
            Err(_) => Some(Problem::NotInBootMenu),
        }
    }

    /// Makes Limine start `kernel` from now on.
    pub(crate) fn set_default(&self, kernel: &Kernel) -> Result<(), String> {
        let _lock = self.lock()?;
        let text = self
            .read()
            .map_err(|e| format!("could not read limine.conf: {e}"))?;
        let path = self
            .entry_path(&text, &kernel.package)
            .ok_or("the kernel is not in the menu of Limine")?;
        self.change(&text, &with_default(&text, Some(&path)))
    }

    /// Makes Limine start `kernel` on the next start only.
    pub(crate) fn start_once(&self, kernel: &Kernel) -> Result<(), String> {
        let text = self
            .read()
            .map_err(|e| format!("could not read limine.conf: {e}"))?;
        let path = self
            .entry_path(&text, &kernel.package)
            .ok_or("the kernel is not in the menu of Limine")?;
        choose(&self.runner, &self.root, ONCE, &path)
    }

    /// Puts back the line that was there before KUA, and forgets the kernel for the next start.
    pub(crate) fn always_newest(&self) -> Result<(), String> {
        let lock = self.lock()?;
        let text = self
            .read()
            .map_err(|e| format!("could not read limine.conf: {e}"))?;
        if has_mark(&text) {
            self.change(&text, &with_default(&text, None))?;
        }
        drop(lock);
        choose(&self.runner, &self.root, ONCE, "")
    }

    /// Forgets the kernel for the next start if its entry is gone, as Limine would show the menu
    /// and wait.
    pub(crate) fn forget(&self) -> Result<(), String> {
        let Some(once) = chosen(&self.root, ONCE) else {
            return Ok(());
        };
        let text = self.read().unwrap_or_default();
        if menu(&text).iter().any(|(path, _)| *path == once) {
            return Ok(());
        }
        choose(&self.runner, &self.root, ONCE, "")
    }

    /// Writes the new settings in one step, and enrolls them. If that fails, the old ones are
    /// put back.
    fn change(&self, old: &str, new: &str) -> Result<(), String> {
        self.write(new)?;
        let result = self.enroll().and_then(|()| match self.read() {
            Ok(text) if text == new => Ok(()),
            _ => Err("limine.conf did not change".to_string()),
        });
        result.map_err(
            |reason| match self.write(old).and_then(|()| self.enroll()) {
                Ok(()) => format!("{reason}, so the old settings are back"),
                Err(error) => format!("{reason}, and going back failed too: {error}"),
            },
        )
    }

    /// Waits for the other tools of Limine, and holds their lock until it is dropped. Without
    /// their folder there are none.
    fn lock(&self) -> Result<Option<fs::File>, String> {
        let path = self.path(LOCK);
        if !path.parent().is_some_and(Path::is_dir) {
            return Ok(None);
        }
        let failed = |error: std::io::Error| format!("could not lock {LOCK}: {error}");
        let file = fs::File::options()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(failed)?;
        let start = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(TryLockError::Error(error)) => return Err(failed(error)),
                Err(TryLockError::WouldBlock) if start.elapsed() > LOCK_WAIT => {
                    return Err("another tool of Limine kept its files locked".to_string())
                }
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(200))
                }
            }
        }
    }

    fn write(&self, text: &str) -> Result<(), String> {
        let file = self.file().ok_or("limine.conf is gone")?;
        // With another ending, so that nothing ever reads it.
        let new = file.with_extension("conf.kua-new");
        let write = || {
            let mut handle = fs::File::create(&new)?;
            handle.write_all(text.as_bytes())?;
            handle.sync_all()?;
            fs::rename(&new, &file)
        };
        write().map_err(|error| {
            let _ = fs::remove_file(&new);
            format!("could not change {}: {error}", file.display())
        })
    }

    fn enroll(&self) -> Result<(), String> {
        if !self.path(ENROLL).exists() {
            return Ok(());
        }
        match self.runner.run(ENROLL, &[]) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(format!(
                "limine-enroll-config failed: {}",
                output.stderr.trim()
            )),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The path of the normal entry of a kernel. It must be the only one with that path.
    fn entry_path(&self, text: &str, package: &str) -> Option<String> {
        let names = kernel_names(&self.root, self.family, package);
        let entries = menu(text);
        let starts = |images: &[String]| {
            images
                .iter()
                .any(|image| names.iter().any(|name| is_image_of(image, name)))
        };
        let path = entries
            .iter()
            .filter(|(_, images)| starts(images))
            .map(|(path, _)| path)
            .min_by_key(|path| {
                (
                    path.contains("fallback"),
                    path.matches('/').count(),
                    path.len(),
                )
            })?;
        let once = entries.iter().filter(|(other, _)| other == path).count() == 1;
        once.then(|| path.clone())
    }

    fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }
}

/// Each entry, with its path and the images of kernels it has. `/` separates the names of the
/// folders, and starts each line of an entry, once for each level.
fn menu(text: &str) -> Vec<(String, Vec<String>)> {
    let mut folders: Vec<String> = Vec::new();
    let mut entries: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix('/') else {
            if let Some((_, images)) = entries.last_mut() {
                images.extend(images_in(line));
            }
            continue;
        };
        let level = 1 + rest.len() - rest.trim_start_matches('/').len();
        let name = rest.trim_start_matches('/');
        let name = name.strip_prefix('+').unwrap_or(name).trim();
        if level > folders.len() + 1 {
            // Not understood.
            return Vec::new();
        }
        folders.truncate(level - 1);
        folders.push(escape(name));
        entries.push((folders.join("/"), Vec::new()));
    }
    entries
}

fn escape(name: &str) -> String {
    name.replace('\\', "\\\\")
        .replace('/', "\\/")
        .replace('#', "\\#")
}

/// The lines before the first entry, which are for the whole menu.
fn global(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .take_while(|line| !line.trim_start().starts_with('/'))
}

fn has_mark(text: &str) -> bool {
    global(text).any(|line| line.starts_with(MARK))
}

/// What `default_entry` is. The last line counts.
fn default_of(text: &str) -> Option<&str> {
    global(text)
        .filter_map(|line| line.trim().strip_prefix(KEY))
        .map(str::trim)
        .last()
}

/// The text with the line of KUA for `path`, or with the old line back without one.
fn with_default(text: &str, path: Option<&str>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let size = global(text).count();
    let is_ours = |line: &str| line.starts_with(MARK) || line.trim().starts_with(KEY);
    let old = match lines[..size]
        .iter()
        .find_map(|line| line.strip_prefix(MARK))
    {
        Some(old) => old.to_string(),
        None => lines[..size]
            .iter()
            .rfind(|line| line.trim().starts_with(KEY))
            .map_or(String::new(), |line| line.to_string()),
    };
    let place = lines[..size].iter().position(|line| is_ours(line));
    let place = place.unwrap_or(0);
    let mut new: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index == place {
            match path {
                Some(path) => new.extend([format!("{MARK}{old}"), format!("{KEY} {path}")]),
                None if !old.is_empty() => new.push(old.clone()),
                None => {}
            }
        }
        if index >= size || !is_ours(line) {
            new.push(line.to_string());
        }
    }
    let mut new = new.join("\n");
    if text.ends_with('\n') {
        new.push('\n');
    }
    new
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::{BackendError, KernelVersion};

    use crate::pacman::tests::FakeRoot;
    use crate::CommandOutput;

    use super::*;

    /// From CachyOS, shorter. The snapshot has the names too, but other images.
    const CONF: &str = "\
timeout: 5
default_entry: 2

wallpaper: boot():/limine-splash.png
/+CachyOS
  //linux-cachyos
  comment: kernel-id=linux-cachyos
  path: boot():/93287cd6/linux-cachyos/vmlinuz#fa247265
  //linux-cachyos-lts
  path: boot():/93287cd6/linux-cachyos-lts/vmlinuz#01f2827b
     //Snapshots
     ///60 | 2027-01-01 19:04:04
     ////linux-cachyos-lts
     path: boot():/93287cd6/limine_history/vmlinuz_sha256_b92c0285#01f2827b
/Windows
  path: boot():/EFI/Microsoft/Boot/bootmgfw.efi
";

    /// A system in a folder, which answers the commands too.
    struct FakeSystem {
        root: FakeRoot,
        calls: RefCell<Vec<String>>,
    }

    impl FakeSystem {
        fn new(name: &str) -> Self {
            let root = FakeRoot::new(
                &format!("limine-{name}"),
                &[
                    ("7.3.9-2-cachyos", "linux-cachyos"),
                    ("6.18.68-1-cachyos-lts", "linux-cachyos-lts"),
                ],
            );
            root.write("boot/limine.conf", CONF);
            root.write("usr/bin/limine-enroll-config", "");
            Self {
                root,
                calls: RefCell::default(),
            }
        }

        fn limine(&self) -> Limine<&Self> {
            Limine::new(self, &self.root.0, Family::Pacman)
        }

        fn conf(&self) -> String {
            fs::read_to_string(self.root.0.join("boot/limine.conf")).unwrap()
        }
    }

    impl CommandRunner for FakeSystem {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            self.calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if let (BOOTCTL, ["set-oneshot", id]) = (program, args) {
                let file = "sys/firmware/efi/efivars/LoaderEntryOneShot-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
                if id.is_empty() {
                    fs::remove_file(self.root.0.join(file)).unwrap();
                } else {
                    let wide: String = id.chars().flat_map(|c| [c, '\0']).collect();
                    self.root.write(file, &format!("\u{7}\0\0\0{wide}\0\0"));
                }
            }
            Ok(CommandOutput {
                success: true,
                ..CommandOutput::default()
            })
        }
    }

    fn kernel(package: &str) -> Kernel {
        Kernel {
            package: package.to_string(),
            version: KernelVersion::parse("7.3.9").unwrap(),
        }
    }

    #[test]
    fn reads_the_paths_of_the_entries() {
        let paths: Vec<String> = menu(CONF).into_iter().map(|(path, _)| path).collect();
        let snapshot = "CachyOS/Snapshots/60 | 2027-01-01 19:04:04/linux-cachyos-lts";
        assert_eq!(
            paths,
            [
                "CachyOS",
                "CachyOS/linux-cachyos",
                "CachyOS/linux-cachyos-lts",
                "CachyOS/Snapshots",
                "CachyOS/Snapshots/60 | 2027-01-01 19:04:04",
                snapshot,
                "Windows",
            ]
        );
        assert_eq!(escape("a/b#c\\d"), "a\\/b\\#c\\\\d");
        assert!(menu("/a\n///b\n").is_empty());
    }

    #[test]
    fn sets_a_default_and_goes_back() {
        let system = FakeSystem::new("default");
        let limine = system.limine();
        let [main, lts] = ["linux-cachyos", "linux-cachyos-lts"].map(kernel);
        assert!(limine.is_used() && !limine.has_choice() && !limine.is_default(&main.package));
        assert_eq!(limine.refusal(Action::SetDefault, &lts, true), None);
        let missing = kernel("linux-cachyos-server");
        let refusal = limine.refusal(Action::SetDefault, &missing, false);
        assert_eq!(refusal, Some(Problem::NotInBootMenu));

        assert_eq!(limine.set_default(&lts), Ok(()));
        let conf = system.conf();
        assert!(conf.starts_with(
            "timeout: 5\n# Written by KUA, it was: default_entry: 2\n\
             default_entry: CachyOS/linux-cachyos-lts\n\nwallpaper:"
        ));
        assert!(limine.is_default(&lts.package) && !limine.is_default(&main.package));
        assert!(limine.has_choice());
        // Again, and the old line stays the one to go back to.
        assert_eq!(limine.set_default(&main), Ok(()));
        assert!(system
            .conf()
            .contains("it was: default_entry: 2\ndefault_entry: CachyOS/linux-cachyos\n"));
        assert!(limine.is_default(&main.package));

        assert_eq!(limine.always_newest(), Ok(()));
        assert_eq!(system.conf(), CONF);
        assert!(!limine.has_choice());
        let enrolled = system
            .calls
            .borrow()
            .iter()
            .filter(|c| c.contains("enroll"))
            .count();
        assert_eq!(enrolled, 3);

        // Without a line of its own, there is none afterwards.
        system.root.write(
            "boot/limine.conf",
            "timeout: 3\n/Arch\n path: boot():/vmlinuz-linux-cachyos\n",
        );
        assert_eq!(limine.set_default(&main), Ok(()));
        assert!(system
            .conf()
            .starts_with("# Written by KUA, it was: \ndefault_entry: Arch\ntimeout: 3\n"));
        assert_eq!(limine.always_newest(), Ok(()));
        assert_eq!(
            system.conf(),
            "timeout: 3\n/Arch\n path: boot():/vmlinuz-linux-cachyos\n"
        );
    }

    // Windows locks files in another way.
    #[cfg(unix)]
    #[test]
    fn waits_for_the_other_tools() {
        let system = FakeSystem::new("lock");
        system.root.write("run/lock/boot-partition.lock", "");
        let other = fs::File::open(system.root.0.join("run/lock/boot-partition.lock")).unwrap();
        other.lock().unwrap();
        let limine = system.limine();
        let lts = kernel("linux-cachyos-lts");
        std::thread::scope(|scope| {
            let change = scope.spawn(|| {
                Limine::new(SystemRunner::default(), &system.root.0, Family::Pacman)
                    .lock()
                    .is_ok_and(|lock| lock.is_some())
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
            assert!(!change.is_finished());
            other.unlock().unwrap();
            assert!(change.join().unwrap());
        });
        assert_eq!(limine.set_default(&lts), Ok(()));
    }

    #[test]
    fn starts_once_only_with_uefi() {
        let system = FakeSystem::new("once");
        let limine = system.limine();
        let lts = kernel("linux-cachyos-lts");
        let refusal = limine.refusal(Action::StartOnce, &lts, true);
        assert_eq!(refusal, Some(Problem::OnceNeedsUefi));

        system.root.write("usr/bin/bootctl", "");
        system.root.write(
            "sys/firmware/efi/efivars/LoaderInfo-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f",
            "",
        );
        assert_eq!(limine.refusal(Action::StartOnce, &lts, true), None);
        assert_eq!(limine.start_once(&lts), Ok(()));
        assert_eq!(
            chosen(&system.root.0, ONCE).as_deref(),
            Some("CachyOS/linux-cachyos-lts")
        );
        assert!(limine.has_choice());
        // Its entry is still there.
        assert_eq!(limine.forget(), Ok(()));
        assert!(limine.has_choice());
        system.root.write("boot/limine.conf", "timeout: 3\n");
        assert_eq!(limine.forget(), Ok(()));
        assert!(!limine.has_choice());
    }

    #[test]
    fn is_not_used_when_it_is_not_sure() {
        let system = FakeSystem::new("two");
        system.root.write("boot/EFI/limine/limine.conf", CONF);
        let limine = system.limine();
        assert!(!limine.is_used());
        let refusal = limine.refusal(Action::SetDefault, &kernel("linux-cachyos"), true);
        assert_eq!(refusal, Some(Problem::NotInBootMenu));
        // Two entries with the same path.
        let twice =
            "/A\n path: boot():/vmlinuz-linux-cachyos\n/A\n path: boot():/vmlinuz-linux-cachyos\n";
        assert_eq!(limine.entry_path(twice, "linux-cachyos"), None);
    }
}
