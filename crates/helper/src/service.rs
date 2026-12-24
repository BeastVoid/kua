//! Handling of a request: look up the kernel, run the safety checks, make the change.

use std::io::{self, Write};

use kua_core::protocol::{exit, Action, Message};
use kua_core::{
    check, Backend, BackendError, Facts, InstallSize, Kernel, Operation, Problem, Report,
};

use crate::request::{Mode, Request};

/// Makes the changes. Called only after the safety checks allowed them.
pub trait Executor {
    /// `progress` gets what the package manager prints, line by line, as it prints it.
    fn run(
        &self,
        action: Action,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String>;
}

pub struct Services<'a> {
    pub backend: &'a dyn Backend,
    pub executor: &'a dyn Executor,
    /// Reads the state of the system, when it is needed.
    pub facts: &'a dyn Fn() -> Result<Facts, BackendError>,
}

fn say(out: &mut dyn Write, message: &Message) {
    // If the app is gone, there is nobody to tell, and the change goes on.
    let _ = writeln!(out, "{message}");
}

/// Writes a line to the log before a change. Without it, the change does not happen:
/// a change nobody can trace is worse than one that was refused.
pub struct Logged<'a> {
    pub inner: &'a dyn Executor,
    pub record: &'a dyn Fn(&str) -> io::Result<()>,
}

impl Executor for Logged<'_> {
    fn run(
        &self,
        action: Action,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        (self.record)(&format!("start {action} {}", kernel.package))
            .map_err(|error| format!("could not write the log: {error}"))?;
        self.inner.run(action, kernel, progress)
    }
}

/// What reading the system and checking the request gave.
struct Evaluation {
    kernel: Kernel,
    report: Report,
    /// What an installation takes, when the package manager says.
    size: Option<InstallSize>,
}

/// Reads the system and checks the request against it. On failure, the message and the
/// exit code to give.
fn evaluate(request: &Request, services: &Services) -> Result<Evaluation, (Message, i32)> {
    let mut facts =
        (services.facts)().map_err(|error| (Message::Failed(error.to_string()), exit::FAILED))?;
    let found = match find_kernel(request, services.backend, &facts) {
        Ok(Some(kernel)) => kernel,
        Ok(None) => {
            let reason = match request.action {
                Action::Install => "that kernel is not offered by the repositories",
                Action::Remove => "that kernel is not installed",
            };
            return Err((Message::Failed(reason.to_string()), exit::BAD_REQUEST));
        }
        Err(error) => return Err((Message::Failed(error.to_string()), exit::FAILED)),
    };

    // The package manager is asked too, so that the app can tell before the password what
    // would fail after it.
    let mut refusal = None;
    let operation = match request.action {
        Action::Install => {
            match services
                .backend
                .install_size(&found, &facts.running_release)
            {
                // Without a size, the checks use fixed amounts.
                Ok(size) => facts.install_size = size,
                Err(error) => {
                    eprintln!("kua-helper: {error}");
                    refusal = Some(Problem::CannotInstall);
                }
            }
            Operation::Install(&found)
        }
        Action::Remove => {
            let needed_by = services
                .backend
                .needed_by(&found)
                .map_err(|error| (Message::Failed(error.to_string()), exit::FAILED))?;
            if !needed_by.is_empty() {
                refusal = Some(Problem::NeededBy(needed_by.join(",")));
            }
            Operation::Remove(&found)
        }
    };
    let mut report = check(services.backend, &facts, operation);
    report.blocks.extend(refusal);
    Ok(Evaluation {
        kernel: found,
        report,
        size: facts.install_size,
    })
}

/// Handles a request and returns the exit code, see [`exit`].
pub fn handle(request: &Request, services: &Services, out: &mut dyn Write) -> i32 {
    let first = match evaluate(request, services) {
        Ok(result) => result,
        Err((message, code)) => {
            say(out, &message);
            return code;
        }
    };
    let report = first.report;
    if let Some(size) = first.size {
        say(
            out,
            &Message::Size {
                download: size.download,
                installed: size.installed,
            },
        );
    }
    for problem in &report.blocks {
        say(out, &Message::Block(problem.clone()));
    }
    for problem in &report.warnings {
        say(out, &Message::Warn(problem.clone()));
    }
    if !report.is_allowed() {
        say(out, &Message::Refused);
        return exit::REFUSED;
    }
    if request.mode == Mode::Check {
        say(out, &Message::Done);
        return exit::OK;
    }

    // The system can change between the first check and now, for example if another
    // program installs a kernel or fills the disk. It is read again right before the
    // change, and only a change that is still allowed goes on.
    let second = match evaluate(request, services) {
        Ok(result) => result,
        Err((message, code)) => {
            say(out, &message);
            return code;
        }
    };
    if !second.report.is_allowed() {
        for problem in &second.report.blocks {
            say(out, &Message::Block(problem.clone()));
        }
        say(out, &Message::Refused);
        return exit::REFUSED;
    }

    let mut progress = |line: &str| say(out, &Message::Log(line.to_string()));
    match services
        .executor
        .run(request.action, &second.kernel, &mut progress)
    {
        Ok(()) => {
            say(out, &Message::Done);
            exit::OK
        }
        Err(reason) => {
            say(out, &Message::Failed(reason));
            exit::FAILED
        }
    }
}

/// Only kernels the system has or the repositories offer can be changed.
fn find_kernel(
    request: &Request,
    backend: &dyn Backend,
    facts: &Facts,
) -> Result<Option<Kernel>, BackendError> {
    let kernels = match request.action {
        Action::Install => backend.available()?,
        Action::Remove => facts.installed.clone(),
    };
    Ok(kernels.into_iter().find(|k| k.package == request.package))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::{DiskSpace, Family, KernelVersion};

    use super::*;

    const RUNNING: &str = "7.3.0-15-generic";

    fn kernel(release: &str) -> Kernel {
        Kernel {
            package: format!("linux-image-{release}"),
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    /// `size` is what the package manager says an installation takes.
    struct FakeBackend {
        size: Option<InstallSize>,
    }

    impl Backend for FakeBackend {
        fn install_size(
            &self,
            kernel: &Kernel,
            release: &str,
        ) -> Result<Option<InstallSize>, BackendError> {
            assert_eq!(release, RUNNING);
            if kernel.package.ends_with("-broken") {
                return Err(BackendError::Parse("E: unmet dependencies".to_string()));
            }
            Ok(self.size)
        }

        fn needed_by(&self, kernel: &Kernel) -> Result<Vec<String>, BackendError> {
            let needed = kernel.package.ends_with("-needed");
            let packages = ["linux-image-generic", "linux-generic"];
            Ok(packages
                .iter()
                .filter(|_| needed)
                .map(|name| name.to_string())
                .collect())
        }

        fn family(&self) -> Family {
            Family::Apt
        }

        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(vec![
                kernel("7.3.0-16-generic"),
                kernel("7.3.0-1009-aws"),
                kernel("7.3.0-16-broken"),
            ])
        }

        fn flavour(&self, kernel: &Kernel) -> String {
            kernel.package.rsplit('-').next().unwrap().to_string()
        }

        fn is_running(&self, kernel: &Kernel, release: &str) -> bool {
            kernel.package == format!("linux-image-{release}")
        }
    }

    /// Records the changes it is asked for.
    #[derive(Default)]
    struct Recorder {
        done: RefCell<Vec<String>>,
        fail: bool,
    }

    impl Executor for Recorder {
        fn run(
            &self,
            action: Action,
            kernel: &Kernel,
            _progress: &mut dyn FnMut(&str),
        ) -> Result<(), String> {
            self.done
                .borrow_mut()
                .push(format!("{action} {}", kernel.package));
            if self.fail {
                Err("apt-get failed".to_string())
            } else {
                Ok(())
            }
        }
    }

    fn facts(installed: &[&str]) -> Result<Facts, BackendError> {
        Ok(Facts {
            running_release: RUNNING.to_string(),
            installed: installed.iter().map(|r| kernel(r)).collect(),
            disk: Some(DiskSpace::single(50 << 30)),
            boot_files: Vec::new(),
            install_size: None,
        })
    }

    fn request(mode: Mode, action: Action, release: &str) -> Request {
        Request {
            mode,
            action,
            package: format!("linux-image-{release}"),
        }
    }

    /// Returns the exit code and the lines that were printed.
    fn run(
        request: &Request,
        executor: &Recorder,
        facts: Result<Facts, BackendError>,
    ) -> (i32, Vec<String>) {
        let facts = move || facts.clone();
        let services = Services {
            backend: &FakeBackend { size: None },
            executor,
            facts: &facts,
        };
        let mut out = Vec::new();
        let code = handle(request, &services, &mut out);
        let text = String::from_utf8(out).unwrap();
        (code, text.lines().map(String::from).collect())
    }

    #[test]
    fn makes_an_allowed_change() {
        let recorder = Recorder::default();
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, lines) = run(&request, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::OK);
        assert_eq!(lines, ["result ok"]);
        assert_eq!(
            *recorder.done.borrow(),
            ["install linux-image-7.3.0-16-generic"]
        );
    }

    #[test]
    fn a_check_never_changes_anything() {
        let recorder = Recorder::default();
        let request = request(Mode::Check, Action::Install, "7.3.0-16-generic");
        let (code, lines) = run(&request, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::OK);
        assert_eq!(lines, ["result ok"]);
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn refuses_blocked_changes_without_running_them() {
        let recorder = Recorder::default();
        let request = request(Mode::Execute, Action::Remove, RUNNING);
        let (code, lines) = run(&request, &recorder, facts(&[RUNNING, "7.3.0-9-generic"]));
        assert_eq!(code, exit::REFUSED);
        assert_eq!(
            lines,
            ["block running-kernel", "warn no-fallback", "result refused"]
        );
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn a_check_tells_what_the_package_manager_would_refuse() {
        let recorder = Recorder::default();
        let install = request(Mode::Check, Action::Install, "7.3.0-16-broken");
        let (code, lines) = run(&install, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::REFUSED);
        assert_eq!(lines[0], "block cannot-install");

        let removal = request(Mode::Check, Action::Remove, "7.3.0-16-needed");
        let installed = facts(&[RUNNING, "7.3.0-9-generic", "7.3.0-16-needed"]);
        let (code, lines) = run(&removal, &recorder, installed);
        assert_eq!(code, exit::REFUSED);
        assert_eq!(
            lines,
            [
                "block needed-by linux-image-generic,linux-generic",
                "result refused"
            ]
        );
    }

    #[test]
    fn reports_warnings_and_still_allows_the_change() {
        let recorder = Recorder::default();
        let request = request(Mode::Check, Action::Install, "7.3.0-1009-aws");
        let (code, lines) = run(&request, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::OK);
        assert_eq!(lines, ["warn other-flavour", "result ok"]);
    }

    #[test]
    fn only_offered_or_installed_kernels_can_be_changed() {
        let recorder = Recorder::default();
        let install = request(Mode::Execute, Action::Install, "7.3.0-99-generic");
        let (code, lines) = run(&install, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::BAD_REQUEST);
        assert!(lines[0].starts_with("result failed"));

        let remove = request(Mode::Execute, Action::Remove, "7.3.0-8-generic");
        let (code, _) = run(&remove, &recorder, facts(&[RUNNING, "7.3.0-9-generic"]));
        assert_eq!(code, exit::BAD_REQUEST);
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn reports_a_failed_change() {
        let recorder = Recorder {
            fail: true,
            ..Recorder::default()
        };
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, lines) = run(&request, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::FAILED);
        assert_eq!(lines, ["result failed apt-get failed"]);
    }

    /// Answers each reading of the system with the next of `readings`.
    fn run_with_changing_system(
        request: &Request,
        executor: &dyn Executor,
        readings: Vec<Result<Facts, BackendError>>,
    ) -> (i32, Vec<String>) {
        let next = std::cell::Cell::new(0);
        let facts = || {
            let index = next.get().min(readings.len() - 1);
            next.set(next.get() + 1);
            readings[index].clone()
        };
        let services = Services {
            backend: &FakeBackend { size: None },
            executor,
            facts: &facts,
        };
        let mut out = Vec::new();
        let code = handle(request, &services, &mut out);
        let text = String::from_utf8(out).unwrap();
        (code, text.lines().map(String::from).collect())
    }

    #[test]
    fn reads_the_system_again_before_the_change() {
        let recorder = Recorder::default();
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        // Another program installed this kernel after the first reading.
        let (code, lines) = run_with_changing_system(
            &request,
            &recorder,
            vec![facts(&[RUNNING]), facts(&[RUNNING, "7.3.0-16-generic"])],
        );
        assert_eq!(code, exit::REFUSED);
        assert_eq!(lines, ["block already-installed", "result refused"]);
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn stops_if_the_system_cannot_be_read_the_second_time() {
        let recorder = Recorder::default();
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let error = BackendError::Parse("odd".to_string());
        let (code, lines) =
            run_with_changing_system(&request, &recorder, vec![facts(&[RUNNING]), Err(error)]);
        assert_eq!(code, exit::FAILED);
        assert_eq!(lines, ["result failed unexpected output: odd"]);
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn a_check_reads_the_system_once() {
        let recorder = Recorder::default();
        let request = request(Mode::Check, Action::Install, "7.3.0-16-generic");
        // A second reading would see the kernel installed, and block.
        let (code, _) = run_with_changing_system(
            &request,
            &recorder,
            vec![facts(&[RUNNING]), facts(&[RUNNING, "7.3.0-16-generic"])],
        );
        assert_eq!(code, exit::OK);
    }

    /// Runs a request against a backend that says an installation takes `size`.
    fn run_with_size(
        request: &Request,
        executor: &dyn Executor,
        size: InstallSize,
    ) -> (i32, Vec<String>) {
        let read = || facts(&[RUNNING]);
        let backend = FakeBackend { size: Some(size) };
        let services = Services {
            backend: &backend,
            executor,
            facts: &read,
        };
        let mut out = Vec::new();
        let code = handle(request, &services, &mut out);
        let text = String::from_utf8(out).unwrap();
        (code, text.lines().map(String::from).collect())
    }

    const SMALL: InstallSize = InstallSize {
        download: 190_000_000,
        installed: 308_000_000,
    };

    #[test]
    fn tells_what_an_installation_takes() {
        let recorder = Recorder::default();
        let install = request(Mode::Check, Action::Install, "7.3.0-16-generic");
        let (code, lines) = run_with_size(&install, &recorder, SMALL);
        assert_eq!(code, exit::OK);
        assert_eq!(lines, ["size 190000000 308000000", "result ok"]);

        // A removal takes nothing to download.
        let removal = request(Mode::Check, Action::Remove, "7.3.0-9-generic");
        let (_, lines) = run(&removal, &recorder, facts(&[RUNNING, "7.3.0-9-generic"]));
        assert!(
            lines.iter().all(|line| !line.starts_with("size")),
            "{lines:?}"
        );
    }

    #[test]
    fn the_size_decides_if_there_is_room() {
        let recorder = Recorder::default();
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        // 50 GiB are free, but this needs more.
        let huge = InstallSize {
            download: 30_000_000_000,
            installed: 60_000_000_000,
        };
        let (code, lines) = run_with_size(&request, &recorder, huge);
        assert_eq!(code, exit::REFUSED);
        assert_eq!(lines[0], "size 30000000000 60000000000");
        assert!(lines[1].starts_with("block low-space "), "{lines:?}");
        assert_eq!(lines.last().unwrap(), "result refused");
        assert!(recorder.done.borrow().is_empty());
    }

    /// Prints some lines, as a package manager does.
    struct Chatty;

    impl Executor for Chatty {
        fn run(
            &self,
            _action: Action,
            _kernel: &Kernel,
            progress: &mut dyn FnMut(&str),
        ) -> Result<(), String> {
            progress("Setting up linux-image-7.3.0-16-generic ...");
            progress("done\nresult ok");
            Ok(())
        }
    }

    #[test]
    fn passes_on_what_the_package_manager_prints() {
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, lines) = run_with_changing_system(&request, &Chatty, vec![facts(&[RUNNING])]);
        assert_eq!(code, exit::OK);
        // Each line is a log line, and one that looks like a result stays a log line.
        assert_eq!(
            lines,
            [
                "log Setting up linux-image-7.3.0-16-generic ...",
                "log done result ok",
                "result ok"
            ]
        );
    }

    #[test]
    fn the_log_is_written_before_the_package_manager_runs() {
        let started = RefCell::new(false);
        let record = |_: &str| -> io::Result<()> {
            *started.borrow_mut() = true;
            Ok(())
        };
        struct Checks<'a>(&'a RefCell<bool>);
        impl Executor for Checks<'_> {
            fn run(&self, _: Action, _: &Kernel, _: &mut dyn FnMut(&str)) -> Result<(), String> {
                assert!(*self.0.borrow(), "the log line was not written yet");
                Ok(())
            }
        }
        let checks = Checks(&started);
        let logged = Logged {
            inner: &checks,
            record: &record,
        };
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, _) = run_with_changing_system(&request, &logged, vec![facts(&[RUNNING])]);
        assert_eq!(code, exit::OK);
    }

    #[test]
    fn writes_the_log_before_the_change() {
        let recorder = Recorder::default();
        let lines = RefCell::new(Vec::new());
        let record = |text: &str| -> io::Result<()> {
            // The change has not happened when the line is written.
            assert!(recorder.done.borrow().is_empty());
            lines.borrow_mut().push(text.to_string());
            Ok(())
        };
        let logged = Logged {
            inner: &recorder,
            record: &record,
        };
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, _) = run_with_changing_system(&request, &logged, vec![facts(&[RUNNING])]);
        assert_eq!(code, exit::OK);
        assert_eq!(
            *lines.borrow(),
            ["start install linux-image-7.3.0-16-generic"]
        );
        assert_eq!(recorder.done.borrow().len(), 1);
    }

    #[test]
    fn does_not_change_anything_if_the_log_cannot_be_written() {
        let recorder = Recorder::default();
        let record = |_: &str| -> io::Result<()> { Err(io::Error::other("disk full")) };
        let logged = Logged {
            inner: &recorder,
            record: &record,
        };
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, lines) = run_with_changing_system(&request, &logged, vec![facts(&[RUNNING])]);
        assert_eq!(code, exit::FAILED);
        assert_eq!(lines, ["result failed could not write the log: disk full"]);
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn reports_when_the_system_cannot_be_read() {
        let recorder = Recorder::default();
        let request = request(Mode::Check, Action::Remove, RUNNING);
        let error = BackendError::Parse("odd".to_string());
        let (code, lines) = run(&request, &recorder, Err(error));
        assert_eq!(code, exit::FAILED);
        assert_eq!(lines, ["result failed unexpected output: odd"]);
    }
}
