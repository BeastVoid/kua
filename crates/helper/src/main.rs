//! `kua-helper`: the only part of KUA that runs as root.
//!
//! It is started through `polkit` (`pkexec`), takes a fixed set of operations, checks
//! them again with the safety rules, and logs every change. It never trusts the app:
//! the kernel list and the system state are read here, not passed in.
//!
//! Usage: `kua-helper [check] <install|remove> <package>`.
//! `check` only reports what the safety checks say, and needs no root.

mod journal;
mod lock;
mod request;
mod service;

use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kua_backends::{gather_facts, AptBackend, AptChanger, SystemRunner};
use kua_core::protocol::{exit, Action, Message};
use kua_core::{Family, Kernel, Unsupported};

use crate::journal::Journal;
use crate::request::{arguments, Mode, Request, USAGE};
use crate::service::{handle, Executor, Logged, Services};

const LOG_FILE: &str = "/var/log/kua/helper.log";
const LOCK_FILE: &str = "/run/kua-helper.lock";

/// An installation downloads and builds an initramfs, and can wait for another `apt`.
/// Stopping `apt-get` in the middle can leave a package half installed, so this is only
/// a limit for a command that is stuck.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

impl Executor for AptChanger {
    fn run(
        &self,
        action: Action,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        match action {
            Action::Install => self.install(kernel, progress),
            Action::Remove => self.remove(kernel, progress),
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

/// The effective user id from the contents of `/proc/self/status`.
fn effective_uid(status: &str) -> Option<u32> {
    let line = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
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
    match system.support {
        Ok(Family::Apt) => {}
        Ok(_) => return fail(exit::UNSUPPORTED, "only apt is supported by this version"),
        Err(Unsupported::Container) | Err(Unsupported::Wsl) => {
            return fail(
                exit::UNSUPPORTED,
                "the kernel of this system cannot be changed",
            )
        }
        Err(reason) => return fail(exit::UNSUPPORTED, &reason.to_string()),
    }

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

    let backend: AptBackend = AptBackend::default();
    let runner = SystemRunner::default();
    let facts = || gather_facts(&backend, &runner, Path::new("/boot"), &system.kernel);
    let journal = Journal::new(Path::new(LOG_FILE), invoker);
    let record = |text: &str| journal.record(now(), text);
    // A change is only made after its first log line is written.
    let apt = AptChanger::new(runner.with_timeout(CHANGE_TIMEOUT), &system.kernel);
    let executor = Logged {
        inner: &apt,
        record: &record,
    };
    let services = Services {
        backend: &backend,
        executor: &executor,
        facts: &facts,
    };
    let code = handle(request, &services, &mut std::io::stdout());

    if request.mode == Mode::Execute {
        // The change is done or refused by now, so a failure here can only be reported.
        let outcome = format!("end {} {} exit={code}", request.action, request.package);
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

    let is_root = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| effective_uid(&status))
        == Some(0);
    if request.mode == Mode::Execute && !is_root {
        std::process::exit(fail(exit::NOT_ROOT, "changes need root, use pkexec"));
    }
    if request.mode == Mode::Execute {
        detach();
    }

    std::process::exit(run(&request, invoker));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_effective_user() {
        let status = "Name:\tkua-helper\nUid:\t1000\t0\t0\t0\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(effective_uid(status), Some(0));
        assert_eq!(effective_uid("Uid:\t1000\t1000\t1000\t1000"), Some(1000));
        assert_eq!(effective_uid("Name:\tkua"), None);
        assert_eq!(effective_uid("Uid:\tx"), None);
    }
}
