//! `kua-helper`: the only part of KUA that runs as root.
//!
//! It is started through `polkit` (`pkexec`), takes a fixed set of operations, checks
//! them again with the safety rules, and logs every change. It never trusts the app:
//! the kernel list and the system state are read here, not passed in.
//!
//! Usage: `kua-helper [check] <install|remove|set-default|start-once> <package>`, or
//! `kua-helper [check] <always-newest|update-menu>`.
//! `check` only reports what the safety checks say, and needs no root.

mod journal;
mod lock;
mod request;
mod service;

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kua_backends::{
    backend_for, can_update_menu, gather_facts, is_root, AptChanger, DnfChanger, DownloadError,
    Grub, PacmanChanger, SystemRunner, DOWNLOADS,
};
use kua_core::protocol::{exit, Action, Message, CANCEL};
use kua_core::{Family, Kernel, Problem, Unsupported};

use crate::journal::Journal;
use crate::request::{arguments, Mode, Request, USAGE};
use crate::service::{handle, Executor, Logged, Services};

const LOG_FILE: &str = "/var/log/kua/helper.log";
const LOCK_FILE: &str = "/run/kua-helper.lock";
const BOOT: &str = "/boot";

/// A slow connection may need long, and the user can cancel. This is for a download that is
/// stuck when nobody looks.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
/// An installation builds an initramfs, and can wait for another `apt` or `dnf`. Stopping it
/// in the middle can leave a package half installed, so this is only a limit for a command
/// that is stuck. The download is not part of it.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Whether the user cancelled the check or the download. Only commands that change nothing look
/// at it.
static CANCELLED: AtomicBool = AtomicBool::new(false);

enum Packages {
    Apt(AptChanger),
    Dnf(DnfChanger),
    Pacman(PacmanChanger),
}

impl Packages {
    fn new(family: Family, runner: SystemRunner, release: &str) -> Self {
        match family {
            Family::Apt => Self::Apt(AptChanger::new(runner, release, Path::new(DOWNLOADS))),
            Family::Dnf => Self::Dnf(DnfChanger::new(runner, release, Path::new(BOOT))),
            Family::Pacman => Self::Pacman(PacmanChanger::new(runner, release, Path::new("/"))),
        }
    }
}

/// The programs that make the changes.
struct Changer {
    /// The same as `packages`, but with another limit, and the user can stop it.
    downloads: Packages,
    packages: Packages,
    grub: Grub,
}

impl Executor for Changer {
    fn download(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), DownloadError> {
        match &self.downloads {
            Packages::Apt(apt) => apt.download(kernel, progress),
            Packages::Dnf(dnf) => dnf.download(kernel, progress),
            Packages::Pacman(pacman) => pacman.download(kernel, progress),
        }
    }

    fn run(
        &self,
        action: Action,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        match action {
            Action::Install => match &self.packages {
                Packages::Apt(apt) => apt.install(kernel, progress),
                Packages::Dnf(dnf) => dnf.install(kernel, progress),
                Packages::Pacman(pacman) => pacman.install(kernel, progress),
            },
            Action::Remove => {
                match &self.packages {
                    Packages::Apt(apt) => apt.remove(kernel, progress),
                    Packages::Dnf(dnf) => dnf.remove(kernel, progress),
                    Packages::Pacman(pacman) => pacman.remove(kernel, progress),
                }?;
                // The kernel is gone, and GRUB starts another one, so this is no failure.
                if let Err(error) = self.grub.forget(kernel) {
                    progress(&error);
                }
                Ok(())
            }
            Action::SetDefault => self.grub.set_default(kernel, progress),
            Action::StartOnce => self.grub.start_once(kernel),
            Action::AlwaysNewest => self.grub.always_newest(progress),
            Action::UpdateMenu => match &self.packages {
                Packages::Pacman(pacman) => pacman.update_menu(progress),
                Packages::Apt(_) | Packages::Dnf(_) => {
                    Err("this system updates the menu by itself".to_string())
                }
            },
        }
    }
}

/// Lets a change go on when the app or its terminal is gone, as stopping it halfway can
/// leave a kernel that does not start.
#[cfg(unix)]
fn detach() {
    // Ctrl+C in the terminal of the app reaches every process of that session. This fails
    // for the first process of a session or group, which already has its own.
    let _ = rustix::process::setsid();
    // `pkexec` asks to be ended when the app ends, and the helper takes its place.
    let _ = rustix::process::set_parent_process_death_signal(None);
}
#[cfg(not(unix))]
fn detach() {}

/// Waits in the background for the app to cancel. With `needs_app`, the end of the input does it
/// too, as the app is gone then: nobody would see what is installed after the download.
fn listen(needs_app: bool) {
    std::thread::spawn(move || {
        // The input comes from the user, so it must not fill the memory.
        let input = BufReader::new(std::io::stdin().take(1024));
        if input
            .lines()
            .map_while(Result::ok)
            .any(|line| line == CANCEL)
            || needs_app
        {
            CANCELLED.store(true, Ordering::Relaxed);
        }
    });
}

/// Nothing from the environment of the caller is passed on.
fn clean_environment() {
    for (name, _) in std::env::vars_os() {
        std::env::remove_var(name);
    }
    std::env::set_var("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
    std::env::set_var("LC_ALL", "C");
    // Nothing may ask a question, or open a pager, as nobody can answer.
    std::env::set_var("DEBIAN_FRONTEND", "noninteractive");
    std::env::set_var("APT_LISTCHANGES_FRONTEND", "none");
    std::env::set_var("NEEDRESTART_SUSPEND", "1");
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn fail(code: i32, reason: &str) -> i32 {
    println!("{}", Message::Failed(reason.to_string()));
    code
}

fn run(request: &Request, invoker: Option<u32>) -> i32 {
    let system = kua_core::detect(Path::new("/"));
    let family = match system.support {
        Ok(family) => family,
        Err(Unsupported::Container) | Err(Unsupported::Wsl) => {
            return fail(
                exit::UNSUPPORTED,
                "the kernel of this system cannot be changed",
            )
        }
        Err(reason) => return fail(exit::UNSUPPORTED, &reason.to_string()),
    };
    let runner = SystemRunner::default();
    let changes = runner.with_timeout(CHANGE_TIMEOUT);
    let downloads = runner
        .with_timeout(DOWNLOAD_TIMEOUT)
        .with_cancel(&CANCELLED);
    let Some(backend) = backend_for(family, runner.with_cancel(&CANCELLED)) else {
        return fail(
            exit::UNSUPPORTED,
            "only apt, dnf5 and pacman are supported by this version",
        );
    };
    let changer = Changer {
        downloads: Packages::new(family, downloads, &system.kernel),
        packages: Packages::new(family, changes, &system.kernel),
        grub: Grub::new(changes, Path::new("/")),
    };

    // Only one change at a time, whoever asks.
    let _lock = if request.mode == Mode::Execute {
        match lock::acquire(Path::new(LOCK_FILE)) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => return fail(exit::BUSY, "another change is running"),
            Err(error) => return fail(exit::FAILED, &format!("could not lock: {error}")),
        }
    } else {
        None
    };

    let facts = || {
        let mut facts = gather_facts(&*backend, &runner, Path::new(BOOT), &system.kernel)?;
        facts.default_release = changer.grub.default_release();
        Ok(facts)
    };
    let as_root = request.mode == Mode::Execute;
    let boot_refusal = |action: Action, kernel: &Kernel| match action {
        Action::UpdateMenu => {
            let can = family == Family::Pacman && can_update_menu(Path::new("/"));
            (!can).then_some(Problem::NotInBootMenu)
        }
        // Arch can have `update-grub` too, but the menu has other names there.
        Action::SetDefault | Action::StartOnce | Action::AlwaysNewest
            if family == Family::Pacman =>
        {
            Some(Problem::NotInBootMenu)
        }
        _ => changer.grub.refusal(action, kernel, as_root),
    };
    let boot_warning = |action: Action, kernel: &Kernel| match &changer.packages {
        Packages::Pacman(pacman) => pacman.boot_warning(action, kernel),
        Packages::Apt(_) | Packages::Dnf(_) => None,
    };
    let journal = Journal::new(Path::new(LOG_FILE), invoker);
    let record = |text: &str| journal.record(now(), text);
    // A change is only made after its first log line is written.
    let executor = Logged {
        inner: &changer,
        record: &record,
    };
    let services = Services {
        backend: &*backend,
        executor: &executor,
        facts: &facts,
        boot_refusal: &boot_refusal,
        boot_warning: &boot_warning,
    };
    let code = handle(request, &services, &mut std::io::stdout());

    if request.mode == Mode::Execute {
        // The change is done or refused by now, so a failure here can only be reported.
        let outcome = format!("end {request} exit={code}");
        if let Err(error) = record(&outcome) {
            eprintln!("kua-helper: could not write the log: {error}");
        }
    }
    let _ = std::io::stdout().flush();
    code
}

fn main() {
    // `pkexec` tells who asked. It is only set when the helper runs as root.
    let invoker = std::env::var("PKEXEC_UID")
        .ok()
        .and_then(|uid| uid.parse().ok());
    clean_environment();

    // `args_os`, as `args` stops the program if an argument is not valid text.
    let request =
        match arguments(std::env::args_os().skip(1)).and_then(|args| Request::parse(&args)) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("kua-helper: {error}\n{USAGE}");
                println!("{}", Message::Failed(error.to_string()));
                std::process::exit(exit::BAD_REQUEST);
            }
        };

    if request.mode == Mode::Execute && !is_root() {
        std::process::exit(fail(exit::NOT_ROOT, "changes need root, use pkexec"));
    }
    if request.mode == Mode::Execute {
        detach();
    }
    // The app always gives an input that is not a terminal. Reading one would stop a check in the
    // background, and fail in a change, which has left it. With `sudo` there can be no input.
    if !std::io::stdin().is_terminal() {
        listen(request.mode == Mode::Execute && invoker.is_some());
    }

    std::process::exit(run(&request, invoker));
}
