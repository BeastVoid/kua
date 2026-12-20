//! Handling of a request: look up the kernel, run the safety checks, make the change.

use std::io::{self, Write};

use kua_core::protocol::{exit, Action, Message};
use kua_core::{check, Backend, BackendError, Facts, Kernel, Operation, Report};

use crate::request::{Mode, Request};

/// Makes the changes. Called only after the safety checks allowed them.
pub trait Executor {
    fn run(&self, action: Action, kernel: &Kernel) -> Result<(), String>;
}

/// Until the backends can change kernels.
pub struct NotImplemented;

impl Executor for NotImplemented {
    fn run(&self, _action: Action, _kernel: &Kernel) -> Result<(), String> {
        Err("changing kernels is not implemented yet".to_string())
    }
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
    fn run(&self, action: Action, kernel: &Kernel) -> Result<(), String> {
        (self.record)(&format!("start {action} {}", kernel.package))
            .map_err(|error| format!("could not write the log: {error}"))?;
        self.inner.run(action, kernel)
    }
}

/// Reads the system and checks the request against it. On failure, the message and the
/// exit code to give.
fn evaluate(request: &Request, services: &Services) -> Result<(Kernel, Report), (Message, i32)> {
    let facts =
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

    let operation = match request.action {
        Action::Install => Operation::Install(&found),
        Action::Remove => Operation::Remove(&found),
    };
    let report = check(services.backend, &facts, operation);
    Ok((found, report))
}

/// Handles a request and returns the exit code, see [`exit`].
pub fn handle(request: &Request, services: &Services, out: &mut dyn Write) -> i32 {
    let (_, report) = match evaluate(request, services) {
        Ok(result) => result,
        Err((message, code)) => {
            say(out, &message);
            return code;
        }
    };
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
    let (found, report) = match evaluate(request, services) {
        Ok(result) => result,
        Err((message, code)) => {
            say(out, &message);
            return code;
        }
    };
    if !report.is_allowed() {
        for problem in &report.blocks {
            say(out, &Message::Block(problem.clone()));
        }
        say(out, &Message::Refused);
        return exit::REFUSED;
    }

    match services.executor.run(request.action, &found) {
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

    struct FakeBackend;

    impl Backend for FakeBackend {
        fn family(&self) -> Family {
            Family::Apt
        }

        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(vec![kernel("7.3.0-16-generic"), kernel("7.3.0-1009-aws")])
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
        fn run(&self, action: Action, kernel: &Kernel) -> Result<(), String> {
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
            backend: &FakeBackend,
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
            backend: &FakeBackend,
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
