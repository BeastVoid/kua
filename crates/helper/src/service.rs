//! Handling of a request: look up the kernel, run the safety checks, make the change.

use std::io::{self, Write};

use kua_core::protocol::{exit, Action, Message};
use kua_core::{
    check, Backend, BackendError, Facts, InstallSize, Kernel, Operation, Problem, Report,
};

use kua_backends::DownloadError;

use crate::request::{Mode, Request};

/// Makes the changes. Called only after the safety checks allowed them.
pub trait Executor {
    /// Downloads what the installation of `kernel` needs. It changes nothing, so it can be
    /// cancelled.
    fn download(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), DownloadError>;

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
    /// Why the boot loader cannot do what is asked, if so.
    pub boot_refusal: &'a dyn Fn(Action, &Kernel) -> Option<Problem>,
    /// What the user must know before the next restart, after this change.
    pub boot_warning: &'a dyn Fn(Action, &Kernel) -> Option<Problem>,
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
    fn download(
        &self,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), DownloadError> {
        (self.record)(&format!("download {}", kernel.package)).map_err(|error| {
            DownloadError::NotStarted(format!("could not write the log: {error}"))
        })?;
        self.inner.download(kernel, progress)
    }

    fn run(
        &self,
        action: Action,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        (self.record)(&format!("start {}", described(action, kernel)))
            .map_err(|error| format!("could not write the log: {error}"))?;
        self.inner.run(action, kernel, progress)
    }
}

/// As the request is written to the log.
fn described(action: Action, kernel: &Kernel) -> String {
    if action.takes_package() {
        format!("{action} {}", kernel.package)
    } else {
        action.to_string()
    }
}

/// What reading the system and checking the request gave.
struct Evaluation {
    kernel: Kernel,
    report: Report,
    /// What an installation takes, when the package manager says.
    size: Option<InstallSize>,
}

/// What to answer when the system could not be read.
fn failure(error: BackendError) -> (Message, i32) {
    let code = match error {
        BackendError::Cancelled => exit::CANCELLED,
        _ => exit::FAILED,
    };
    (Message::Failed(error.to_string()), code)
}

/// Reads the system and checks the request against it. On failure, the message and the
/// exit code to give.
fn evaluate(request: &Request, services: &Services) -> Result<Evaluation, (Message, i32)> {
    let mut facts = (services.facts)().map_err(failure)?;
    let found = match find_kernel(request, services.backend, &facts) {
        Ok(Some(kernel)) => kernel,
        Ok(None) => {
            let reason = match request.action {
                Action::Install => "that kernel is not offered by the repositories",
                _ => "that kernel is not installed",
            };
            return Err((Message::Failed(reason.to_string()), exit::BAD_REQUEST));
        }
        Err(error) => return Err(failure(error)),
    };

    // The package manager is asked too, so that the app can tell before the password what
    // would fail after it.
    let mut refusal = None;
    let mut upgrades = Vec::new();
    let operation = match request.action {
        Action::Install => {
            match services
                .backend
                .install_plan(&found, &facts.running_release)
            {
                // Without a size, the checks use fixed amounts.
                Ok(Some(plan)) => {
                    facts.install_size = Some(plan.size);
                    upgrades = plan.upgrades;
                }
                Ok(None) => {}
                Err(BackendError::Cancelled) => return Err(failure(BackendError::Cancelled)),
                Err(error) => {
                    eprintln!("kua-helper: {error}");
                    refusal = Some(Problem::CannotInstall);
                }
            }
            Some(Operation::Install(&found))
        }
        Action::Remove => {
            let operation = Operation::Remove(&found);
            // Not for a kernel that must stay anyway, as the package manager can fail to
            // simulate that, and its error would hide the reason.
            if check(services.backend, &facts, operation).is_allowed() {
                let needed_by = services.backend.needed_by(&found).map_err(failure)?;
                if !needed_by.is_empty() {
                    refusal = Some(Problem::NeededBy(needed_by.join(",")));
                }
            }
            Some(operation)
        }
        Action::SetDefault | Action::StartOnce | Action::AlwaysNewest | Action::UpdateMenu => {
            refusal = (services.boot_refusal)(request.action, &found);
            None
        }
    };
    let mut report = operation.map_or_else(Report::default, |operation| {
        check(services.backend, &facts, operation)
    });
    report.blocks.extend(refusal);
    if !upgrades.is_empty() {
        report.warnings.push(Problem::Upgrades(upgrades.join(",")));
    }
    Ok(Evaluation {
        kernel: found,
        report,
        size: facts.install_size,
    })
}

/// Handles a request and returns the exit code, see [`exit`].
pub fn handle(request: &Request, services: &Services, out: &mut dyn Write) -> i32 {
    let installs = request.mode == Mode::Execute && request.action == Action::Install;
    if installs {
        // The lists of packages can be downloaded first, and that can be cancelled too.
        say(out, &Message::Downloading);
    }
    let evaluation = match evaluate(request, services) {
        Ok(result) => result,
        Err((message, code)) => {
            say(out, &message);
            return code;
        }
    };
    let report = evaluation.report;
    if let Some(size) = evaluation.size {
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

    if installs {
        let mut progress = |line: &str| say(out, &Message::Log(line.to_string()));
        match services
            .executor
            .download(&evaluation.kernel, &mut progress)
        {
            Ok(()) => say(out, &Message::Installing),
            Err(DownloadError::Cancelled) => {
                say(out, &Message::Failed("it was cancelled".to_string()));
                return exit::CANCELLED;
            }
            Err(DownloadError::Failed(reason)) => {
                say(out, &Message::Failed(reason));
                return exit::DOWNLOAD_FAILED;
            }
            Err(DownloadError::NotStarted(reason)) => {
                say(out, &Message::Failed(reason));
                return exit::FAILED;
            }
        }
    }

    let mut progress = |line: &str| say(out, &Message::Log(line.to_string()));
    match services
        .executor
        .run(request.action, &evaluation.kernel, &mut progress)
    {
        Ok(()) => {
            if let Some(problem) = (services.boot_warning)(request.action, &evaluation.kernel) {
                say(out, &Message::Warn(problem));
            }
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
        // The newest comes first.
        Action::AlwaysNewest | Action::UpdateMenu => return Ok(facts.installed.first().cloned()),
        _ => facts.installed.clone(),
    };
    Ok(kernels.into_iter().find(|k| k.package == request.package))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kua_core::{DiskSpace, InstallPlan, KernelVersion};

    use super::*;

    const RUNNING: &str = "7.3.0-15-generic";

    fn kernel(release: &str) -> Kernel {
        Kernel {
            package: format!("linux-image-{release}"),
            version: KernelVersion::parse(release).unwrap(),
        }
    }

    /// `plan` is what the package manager says an installation does.
    struct FakeBackend {
        plan: Option<InstallPlan>,
    }

    impl Backend for FakeBackend {
        fn install_plan(
            &self,
            kernel: &Kernel,
            release: &str,
        ) -> Result<Option<InstallPlan>, BackendError> {
            assert_eq!(release, RUNNING);
            if kernel.package.ends_with("-cancelled") {
                return Err(BackendError::Cancelled);
            }
            if kernel.package.ends_with("-broken") {
                return Err(BackendError::Parse("E: unmet dependencies".to_string()));
            }
            Ok(self.plan.clone())
        }

        fn needed_by(&self, kernel: &Kernel) -> Result<Vec<String>, BackendError> {
            // As `dnf5` on Nobara, where protected packages need the only kernel.
            if self.is_running(kernel, RUNNING) {
                return Err(BackendError::Parse("broken dependencies".to_string()));
            }
            let needed = kernel.package.ends_with("-needed");
            let packages = ["linux-image-generic", "linux-generic"];
            Ok(packages
                .iter()
                .filter(|_| needed)
                .map(|name| name.to_string())
                .collect())
        }

        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(Vec::new())
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(vec![
                kernel("7.3.0-16-generic"),
                kernel("7.3.0-1009-aws"),
                kernel("7.3.0-16-broken"),
                kernel("7.3.0-16-cancelled"),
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
        download_error: Option<DownloadError>,
    }

    impl Executor for Recorder {
        fn download(
            &self,
            kernel: &Kernel,
            _progress: &mut dyn FnMut(&str),
        ) -> Result<(), DownloadError> {
            self.done
                .borrow_mut()
                .push(format!("download {}", kernel.package));
            self.download_error.clone().map_or(Ok(()), Err)
        }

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
            default_package: None,
        })
    }

    fn request(mode: Mode, action: Action, release: &str) -> Request {
        Request {
            mode,
            action,
            package: format!("linux-image-{release}"),
        }
    }

    /// GRUB can start everything except kernels that end with `-hidden`.
    fn boot_refusal(_: Action, kernel: &Kernel) -> Option<Problem> {
        let hidden = kernel.package.ends_with("-hidden");
        hidden.then_some(Problem::NotInBootMenu)
    }

    /// The boot menu lacks the kernels for `aws`.
    fn boot_warning(action: Action, kernel: &Kernel) -> Option<Problem> {
        let lacks = kernel.package.ends_with("-aws") && action == Action::Install;
        lacks.then_some(Problem::NotInBootMenu)
    }

    /// Returns the exit code and the lines that were printed.
    fn run(
        request: &Request,
        executor: &dyn Executor,
        facts: Result<Facts, BackendError>,
    ) -> (i32, Vec<String>) {
        let facts = move || facts.clone();
        let services = Services {
            backend: &FakeBackend { plan: None },
            executor,
            facts: &facts,
            boot_refusal: &boot_refusal,
            boot_warning: &boot_warning,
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
        assert_eq!(lines, ["downloading", "installing", "result ok"]);
        assert_eq!(
            *recorder.done.borrow(),
            [
                "download linux-image-7.3.0-16-generic",
                "install linux-image-7.3.0-16-generic"
            ]
        );
    }

    #[test]
    fn changes_the_default_of_installed_kernels_only() {
        let recorder = Recorder::default();
        let installed = || facts(&[RUNNING, "7.3.0-9-generic", "7.3.0-9-hidden"]);
        for action in [Action::SetDefault, Action::StartOnce] {
            // The running one too, and no other check is needed.
            for release in [RUNNING, "7.3.0-9-generic"] {
                let request = request(Mode::Execute, action, release);
                let (code, lines) = run(&request, &recorder, installed());
                assert_eq!((code, lines[0].as_str()), (exit::OK, "result ok"));
                let done = recorder.done.borrow_mut().pop();
                assert_eq!(done, Some(format!("{action} linux-image-{release}")));
            }
            let refused = request(Mode::Execute, action, "7.3.0-9-hidden");
            let (code, lines) = run(&refused, &recorder, installed());
            assert_eq!(code, exit::REFUSED);
            assert_eq!(lines, ["block not-in-boot-menu", "result refused"]);
            // Offered, but not installed.
            let offered = request(Mode::Execute, action, "7.3.0-16-generic");
            let (code, _) = run(&offered, &recorder, installed());
            assert_eq!(code, exit::BAD_REQUEST);
        }
        assert!(recorder.done.borrow().is_empty());

        let newest = Request {
            package: String::new(),
            ..request(Mode::Execute, Action::AlwaysNewest, "")
        };
        assert_eq!(run(&newest, &recorder, installed()).0, exit::OK);
        let done = recorder.done.borrow_mut().pop();
        assert_eq!(done, Some(format!("always-newest linux-image-{RUNNING}")));
    }

    #[test]
    fn refuses_to_remove_the_default_kernel() {
        let recorder = Recorder::default();
        let mut facts = facts(&[RUNNING, "7.3.0-9-generic", "7.3.0-8-generic"]).unwrap();
        facts.default_package = Some(kernel("7.3.0-9-generic").package);
        let request = request(Mode::Execute, Action::Remove, "7.3.0-9-generic");
        let (code, lines) = run(&request, &recorder, Ok(facts));
        assert_eq!(code, exit::REFUSED);
        assert_eq!(lines, ["block default-kernel", "result refused"]);
        assert!(recorder.done.borrow().is_empty());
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
    fn warns_after_an_installation_that_the_boot_menu_lacks_the_kernel() {
        let recorder = Recorder::default();
        let install = |mode, executor: &dyn Executor| {
            let request = request(mode, Action::Install, "7.3.0-1009-aws");
            run(&request, executor, facts(&[RUNNING]))
        };
        // The change was made, so it is no failure.
        let (code, lines) = install(Mode::Execute, &recorder);
        assert_eq!(code, exit::OK);
        assert_eq!(
            lines,
            [
                "downloading",
                "warn other-flavour",
                "installing",
                "warn not-in-boot-menu",
                "result ok"
            ]
        );
        // It is not known before the change, nor after one that failed.
        let failing = Recorder {
            fail: true,
            ..Recorder::default()
        };
        for (_, lines) in [
            install(Mode::Check, &recorder),
            install(Mode::Execute, &failing),
        ] {
            assert!(!lines.contains(&"warn not-in-boot-menu".to_string()));
        }
        let removal = request(Mode::Execute, Action::Remove, "7.3.0-1008-aws");
        let installed = facts(&[RUNNING, "7.3.0-9-generic", "7.3.0-1008-aws"]);
        assert_eq!(run(&removal, &recorder, installed).1, ["result ok"]);
    }

    #[test]
    fn only_offered_or_installed_kernels_can_be_changed() {
        let recorder = Recorder::default();
        let install = request(Mode::Execute, Action::Install, "7.3.0-99-generic");
        let (code, lines) = run(&install, &recorder, facts(&[RUNNING]));
        assert_eq!(code, exit::BAD_REQUEST);
        assert!(lines[1].starts_with("result failed"));

        let remove = request(Mode::Execute, Action::Remove, "7.3.0-8-generic");
        let (code, _) = run(&remove, &recorder, facts(&[RUNNING, "7.3.0-9-generic"]));
        assert_eq!(code, exit::BAD_REQUEST);
        assert!(recorder.done.borrow().is_empty());
    }

    #[test]
    fn nothing_is_installed_without_the_download() {
        let failed = DownloadError::Failed("no network".to_string());
        for (error, code, reason) in [
            (
                DownloadError::Cancelled,
                exit::CANCELLED,
                "it was cancelled",
            ),
            (failed, exit::DOWNLOAD_FAILED, "no network"),
            (
                DownloadError::NotStarted("no space".to_string()),
                exit::FAILED,
                "no space",
            ),
        ] {
            let recorder = Recorder {
                download_error: Some(error),
                ..Recorder::default()
            };
            let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
            let (found, lines) = run(&request, &recorder, facts(&[RUNNING]));
            assert_eq!(found, code);
            assert_eq!(
                lines,
                ["downloading".to_string(), format!("result failed {reason}")]
            );
            assert_eq!(
                *recorder.done.borrow(),
                ["download linux-image-7.3.0-16-generic"]
            );
        }
    }

    #[test]
    fn can_be_cancelled_before_the_download_too() {
        for (mode, before) in [(Mode::Check, vec![]), (Mode::Execute, vec!["downloading"])] {
            let recorder = Recorder::default();
            let request = request(mode, Action::Install, "7.3.0-16-cancelled");
            let (code, lines) = run(&request, &recorder, facts(&[RUNNING]));
            assert_eq!(code, exit::CANCELLED);
            assert_eq!(lines[..before.len()], before);
            assert_eq!(lines[before.len()..], ["result failed it was cancelled"]);
            assert!(recorder.done.borrow().is_empty());
        }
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
        assert_eq!(
            lines,
            ["downloading", "installing", "result failed apt-get failed"]
        );
    }

    /// Runs a request against a backend that says an installation takes `size`, and upgrades
    /// the packages of `upgrades`.
    fn run_with_plan(
        request: &Request,
        executor: &dyn Executor,
        size: InstallSize,
        upgrades: &[&str],
    ) -> (i32, Vec<String>) {
        let read = || facts(&[RUNNING]);
        let plan = InstallPlan {
            size,
            upgrades: upgrades.iter().map(|name| name.to_string()).collect(),
        };
        let backend = FakeBackend { plan: Some(plan) };
        let services = Services {
            backend: &backend,
            executor,
            facts: &read,
            boot_refusal: &boot_refusal,
            boot_warning: &boot_warning,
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
        let (code, lines) = run_with_plan(&install, &recorder, SMALL, &[]);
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
    fn warns_about_packages_that_are_upgraded() {
        let recorder = Recorder::default();
        let install = request(Mode::Check, Action::Install, "7.3.0-16-generic");
        let upgrades = ["linux-base", "linux-perf"];
        let (code, lines) = run_with_plan(&install, &recorder, SMALL, &upgrades);
        assert_eq!(code, exit::OK);
        assert_eq!(
            lines[1..],
            ["warn upgrades linux-base,linux-perf", "result ok"]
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
        let (code, lines) = run_with_plan(&request, &recorder, huge, &[]);
        assert_eq!(code, exit::REFUSED);
        assert_eq!(lines[..2], ["downloading", "size 30000000000 60000000000"]);
        assert!(lines[2].starts_with("block low-space "), "{lines:?}");
        assert_eq!(lines.last().unwrap(), "result refused");
        assert!(recorder.done.borrow().is_empty());
    }

    /// Prints some lines, as a package manager does.
    struct Chatty;

    impl Executor for Chatty {
        fn download(
            &self,
            _kernel: &Kernel,
            progress: &mut dyn FnMut(&str),
        ) -> Result<(), DownloadError> {
            progress("Get:1 linux-image-7.3.0-16-generic");
            Ok(())
        }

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
        let (code, lines) = run(&request, &Chatty, facts(&[RUNNING]));
        assert_eq!(code, exit::OK);
        // Each line is a log line, and one that looks like a result stays a log line.
        assert_eq!(
            lines,
            [
                "downloading",
                "log Get:1 linux-image-7.3.0-16-generic",
                "installing",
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
            fn download(&self, _: &Kernel, _: &mut dyn FnMut(&str)) -> Result<(), DownloadError> {
                // The next step needs a line of its own.
                assert!(self.0.replace(false), "the log line was not written yet");
                Ok(())
            }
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
        let (code, _) = run(&request, &logged, facts(&[RUNNING]));
        assert_eq!(code, exit::OK);
    }

    #[test]
    fn writes_the_log_before_the_change() {
        let recorder = Recorder::default();
        // In one list with what is done, to see the order.
        let record = |text: &str| -> io::Result<()> {
            recorder.done.borrow_mut().push(format!("log: {text}"));
            Ok(())
        };
        let logged = Logged {
            inner: &recorder,
            record: &record,
        };
        let request = request(Mode::Execute, Action::Install, "7.3.0-16-generic");
        let (code, _) = run(&request, &logged, facts(&[RUNNING]));
        assert_eq!(code, exit::OK);
        assert_eq!(
            *recorder.done.borrow(),
            [
                "log: download linux-image-7.3.0-16-generic",
                "download linux-image-7.3.0-16-generic",
                "log: start install linux-image-7.3.0-16-generic",
                "install linux-image-7.3.0-16-generic"
            ]
        );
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
        let (code, lines) = run(&request, &logged, facts(&[RUNNING]));
        assert_eq!(code, exit::FAILED);
        assert_eq!(
            lines,
            [
                "downloading",
                "result failed could not write the log: disk full"
            ]
        );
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
