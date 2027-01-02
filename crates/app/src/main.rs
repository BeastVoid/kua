mod catalog;
mod change;
mod language;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use kua_backends::{
    backend_for, can_update_menu, is_root, Boot, Canceller, HelperClient, Outcome, SystemRunner,
};
use kua_core::protocol::{Action, Message};
use kua_core::{Family, Problem, System, Unsupported};
use slint::{ModelRc, VecModel};

use crate::catalog::{Catalog, Row};
use crate::change::{
    format_bytes, output_path, place, progress_line, save_output, without_amounts, Review,
    LAST_CHANGE, LAST_CHECK,
};

slint::include_modules!();

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The system information to show. Unknown values are empty.
#[derive(Debug, PartialEq, Eq)]
struct Summary {
    distro: String,
    kernel: String,
    architecture: String,
    boot_loader: String,
    /// Empty when the system is not supported.
    package_manager: String,
    unsupported: Option<Unsupported>,
}

impl Summary {
    fn new(system: &System) -> Self {
        Self {
            distro: system.os.pretty_name.clone(),
            kernel: system.kernel.clone(),
            architecture: system.arch.clone(),
            boot_loader: system
                .boot_loader
                .map(|l| l.to_string())
                .unwrap_or_default(),
            package_manager: system.support.map(|f| f.to_string()).unwrap_or_default(),
            unsupported: system.support.err(),
        }
    }

    /// Diagnostic output, which is not translated.
    fn print(&self) {
        let or_unknown = |value: &str| {
            if value.is_empty() {
                "Unknown".to_string()
            } else {
                value.to_string()
            }
        };
        println!("KUA {VERSION}");
        println!("Distro:          {}", or_unknown(&self.distro));
        println!("Kernel:          {}", or_unknown(&self.kernel));
        println!("Architecture:    {}", or_unknown(&self.architecture));
        println!("Boot loader:     {}", or_unknown(&self.boot_loader));
        match self.unsupported {
            Some(reason) => println!("Unsupported:     {reason}"),
            None => println!("Package manager: {}", self.package_manager),
        }
    }
}

fn reason(unsupported: Option<Unsupported>) -> UnsupportedReason {
    match unsupported {
        None => UnsupportedReason::None,
        Some(Unsupported::Wsl) => UnsupportedReason::Wsl,
        Some(Unsupported::Container) => UnsupportedReason::Container,
        Some(Unsupported::Immutable) => UnsupportedReason::Immutable,
        Some(Unsupported::Architecture) => UnsupportedReason::Architecture,
        Some(Unsupported::Distro) => UnsupportedReason::Distro,
    }
}

/// `default` is the package of the kernel that starts by default, if the user chose one.
fn model(rows: Vec<Row>, default: Option<&str>) -> ModelRc<KernelRow> {
    let rows: Vec<KernelRow> = rows
        .into_iter()
        .map(|row| KernelRow {
            is_default: default == Some(row.package.as_str()),
            version: row.version.into(),
            package: row.package.into(),
            running: row.running,
            older: row.older,
            release_candidate: row.release_candidate,
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// Fills the lists in the background, as the package manager can be slow.
fn load_kernels(window: &MainWindow, system: &System) {
    let Ok(family) = system.support else {
        return;
    };
    let Some(backend) = backend_for(family, SystemRunner::default()) else {
        window.set_list_state(ListState::Unavailable);
        return;
    };
    window.set_list_state(ListState::Loading);

    let window = window.as_weak();
    let release = system.kernel.clone();
    std::thread::spawn(move || {
        let result = Catalog::load(&*backend, &release);
        let boot = Boot::new(SystemRunner::default(), Path::new("/"), family);
        let has_boot_menu = boot.is_used();
        let has_choice = has_boot_menu && boot.has_choice();
        // Fails only if the window is already closed.
        let _ = window.upgrade_in_event_loop(move |window| match result {
            Ok(catalog) => {
                let packages = catalog.installed.iter().map(|row| row.package.clone());
                let default = packages.into_iter().find(|name| boot.is_default(name));
                window.set_has_boot_menu(has_boot_menu);
                window.set_has_choice(has_choice);
                window.set_has_default(default.is_some());
                window.set_installed(model(catalog.installed, default.as_deref()));
                window.set_available(model(catalog.available, None));
                window.set_all_available(model(catalog.all_available, None));
                window.set_list_state(ListState::Ready);
            }
            Err(error) => {
                // The window only says that it failed, the cause is for terminals.
                eprintln!("Could not list the kernels: {error}");
                window.set_list_state(ListState::Failed);
            }
        });
    });
}

/// What the user asked to change, until it is confirmed or dropped.
#[derive(Debug, Clone)]
struct Pending {
    action: Action,
    package: String,
}

fn notice(problem: &Problem) -> Notice {
    let kind = match problem {
        Problem::RunningKernel => ProblemKind::RunningKernel,
        Problem::NotInstalled => ProblemKind::NotInstalled,
        Problem::LastKernel => ProblemKind::LastKernel,
        Problem::AlreadyInstalled => ProblemKind::AlreadyInstalled,
        Problem::LowSpace { .. } => ProblemKind::LowSpace,
        Problem::NeededBy(_) => ProblemKind::NeededBy,
        Problem::CannotInstall => ProblemKind::CannotInstall,
        Problem::NoFallback => ProblemKind::NoFallback,
        Problem::OtherFlavour => ProblemKind::OtherFlavour,
        Problem::Upgrades(_) => ProblemKind::Upgrades,
        Problem::SpaceUnknown => ProblemKind::SpaceUnknown,
        Problem::DefaultKernel => ProblemKind::DefaultKernel,
        Problem::OtherDefault => ProblemKind::OtherDefault,
        Problem::NotInBootMenu => ProblemKind::NotInBootMenu,
        Problem::StillInBootMenu => ProblemKind::StillInBootMenu,
        Problem::BootManaged => ProblemKind::BootManaged,
        Problem::OnceWouldStay => ProblemKind::OnceWouldStay,
        Problem::OnlyOnce => ProblemKind::OnlyOnce,
        Problem::OnceNeedsUefi => ProblemKind::OnceNeedsUefi,
    };
    let (place, free, needed) = match problem {
        Problem::LowSpace {
            mount,
            free,
            needed,
        } => (
            place(*mount).to_string(),
            format_bytes(*free),
            format_bytes(*needed),
        ),
        _ => Default::default(),
    };
    let packages = match problem {
        Problem::NeededBy(packages) | Problem::Upgrades(packages) => packages.replace(',', ", "),
        _ => String::new(),
    };
    Notice {
        kind,
        packages: packages.into(),
        place: place.into(),
        free: free.into(),
        needed: needed.into(),
    }
}

/// Shows what the checks found. The reasons to stop come first.
fn show_review(window: &MainWindow, review: &Review) {
    let notices: Vec<Notice> = review
        .blocks
        .iter()
        .chain(&review.warnings)
        .map(notice)
        .collect();
    window.set_notices(ModelRc::new(VecModel::from(notices)));
    let (download, disk) = match review.size {
        Some((download, installed)) => (format_bytes(download), format_bytes(installed)),
        None => Default::default(),
    };
    window.set_download_size(download.into());
    window.set_disk_size(disk.into());
}

/// Shows how a change ended, or why the check before it failed, without `output`. The window
/// only has short translated texts, so what the package manager printed goes to a file.
fn finish(window: &MainWindow, outcome: Outcome, output: Option<Vec<String>>) {
    // A failed check must not replace the output of the last change.
    let (what, file) = match output {
        Some(_) => ("change", LAST_CHANGE),
        None => ("check", LAST_CHECK),
    };
    let checked_only = output.is_none();
    let mut output = output.unwrap_or_default();
    let failure = match &outcome {
        Outcome::Failed(reason) => Some(format!("The {what} failed: {reason}")),
        Outcome::DownloadFailed(reason) => Some(format!("The download failed: {reason}")),
        _ => None,
    };
    if let Some(text) = &failure {
        eprintln!("{text}");
        output.push(text.clone());
    }
    if outcome == Outcome::Done || failure.is_some() {
        let path = output_path(file, |name| std::env::var(name).ok());
        let saved = path.filter(|path| match save_output(path, &output) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("Could not write {}: {error}", path.display());
                false
            }
        });
        let text = saved.map(|path| path.display().to_string());
        window.set_output_path(text.unwrap_or_default().into());
    }

    let ending = match outcome {
        Outcome::Done => Ending::Done,
        Outcome::Cancelled => Ending::Cancelled,
        Outcome::NotAuthorized => Ending::NotAuthorized,
        Outcome::Busy => Ending::Busy,
        Outcome::Missing => Ending::Missing,
        Outcome::DownloadCancelled => Ending::DownloadCancelled,
        Outcome::DownloadFailed(_) => Ending::DownloadFailed,
        Outcome::Failed(_) if checked_only => Ending::CheckFailed,
        Outcome::Failed(_) => Ending::Failed,
        // The reasons were shown already, so only the end is left.
        Outcome::Refused => Ending::Failed,
    };
    window.set_ending(ending);
    window.set_step(Step::Finished);
}

/// Lets the button of the dialog cancel what runs now.
fn allow_cancel(window: &MainWindow) -> Canceller {
    let canceller = Canceller::default();
    window.set_cancelling(false);
    window.on_cancel_running({
        let canceller = canceller.clone();
        let window = window.as_weak();
        move || {
            canceller.cancel();
            if let Some(window) = window.upgrade() {
                window.set_cancelling(true);
            }
        }
    });
    canceller
}

/// Asks the helper what the checks say, which needs no password.
fn start_check(window: &MainWindow, pending: Pending, version: String) {
    window.set_target_version(version.into());
    window.set_target_package(pending.package.clone().into());
    show_review(window, &Review::default());
    window.set_progress_line("".into());
    let canceller = allow_cancel(window);
    window.set_step(Step::Checking);

    let window = window.as_weak();
    std::thread::spawn(move || {
        let mut review = Review::default();
        let outcome = HelperClient::default().check(
            pending.action,
            &pending.package,
            &canceller,
            &mut |message| review.add(message),
        );
        let _ = window.upgrade_in_event_loop(move |window| {
            // Also if the check ended right before.
            if window.get_cancelling() {
                window.set_step(Step::Idle);
                return;
            }
            show_review(&window, &review);
            match outcome {
                Outcome::Done => window.set_step(Step::Confirm),
                Outcome::Refused => window.set_step(Step::Blocked),
                other => finish(&window, other, None),
            }
        });
    });
}

/// Makes the change, as the helper asks for a password and can take minutes.
fn start_change(window: &MainWindow, pending: Pending) {
    window.set_progress_line("".into());
    window.set_downloading(false);
    let canceller = allow_cancel(window);
    window.set_step(Step::Running);

    let window = window.as_weak();
    std::thread::spawn(move || {
        let mut review = Review::default();
        let mut output = Vec::new();
        let progress = window.clone();
        let outcome = HelperClient::default().execute(
            pending.action,
            &pending.package,
            &canceller,
            &mut |message| {
                review.add(message);
                let downloading = *message == Message::Downloading;
                if downloading || *message == Message::Installing {
                    let _ = progress.upgrade_in_event_loop(move |window| {
                        window.set_downloading(downloading);
                    });
                }
                let Message::Log(text) = message else {
                    return;
                };
                if let Some(line) = progress_line(text) {
                    let line = line.to_string();
                    output.push(line.clone());
                    let _ = progress.upgrade_in_event_loop(move |window| {
                        let shown = if window.get_downloading() {
                            &line
                        } else {
                            without_amounts(&line)
                        };
                        window.set_progress_line(shown.into());
                    });
                }
            },
        );
        let _ = window.upgrade_in_event_loop(move |window| match outcome {
            // The checks ran again as root and stopped it.
            Outcome::Refused => {
                show_review(&window, &review);
                window.set_step(Step::Blocked);
            }
            other => {
                let warns = |problem| review.warnings.contains(&problem);
                window.set_not_in_menu(warns(Problem::NotInBootMenu));
                window.set_still_in_menu(warns(Problem::StillInBootMenu));
                finish(&window, other, Some(output));
            }
        });
    });
}

fn main() -> Result<(), slint::PlatformError> {
    if std::env::args().any(|arg| arg == "--version" || arg == "-V") {
        println!("KUA {VERSION}");
        return Ok(());
    }
    let system = kua_core::detect(Path::new("/"));
    let summary = Summary::new(&system);

    // Text output for terminals without a graphical session.
    if std::env::args().any(|arg| arg == "--info") {
        summary.print();
        return Ok(());
    }

    let window = MainWindow::new()?;
    // The name of the menu entry, so that the desktop shows its icon for the window.
    slint::set_xdg_app_id("kua")?;
    // Only possible once a window exists. English needs no translation.
    let language = language::select(|name| std::env::var(name).ok());
    if let Err(error) = slint::select_bundled_translation(language) {
        eprintln!("Could not select the translation: {error}");
    }
    window.set_app_version(VERSION.into());
    window.set_distro(summary.distro.into());
    window.set_kernel(summary.kernel.into());
    window.set_architecture(summary.architecture.into());
    window.set_boot_loader(summary.boot_loader.into());
    window.set_package_manager(summary.package_manager.into());
    window.set_unsupported_reason(reason(summary.unsupported));
    // KUA should not run as root: it asks for the password only when a change needs it.
    window.set_as_root(is_root());
    load_kernels(&window, &system);

    let pending: Rc<RefCell<Option<Pending>>> = Rc::default();
    window.on_request_change({
        let pending = pending.clone();
        let window = window.as_weak();
        move |change, package, version| {
            let Some(window) = window.upgrade() else {
                return;
            };
            // One change at a time, however the request got here.
            if window.get_step() != Step::Idle {
                return;
            }
            let request = Pending {
                action: match change {
                    Change::Install => Action::Install,
                    Change::Remove => Action::Remove,
                    Change::SetDefault => Action::SetDefault,
                    Change::StartOnce => Action::StartOnce,
                    Change::AlwaysNewest => Action::AlwaysNewest,
                    Change::UpdateMenu => Action::UpdateMenu,
                },
                package: package.to_string(),
            };
            window.set_change(change);
            *pending.borrow_mut() = Some(request.clone());
            start_check(&window, request, version.to_string());
        }
    });
    window.on_confirm_change({
        let pending = pending.clone();
        let window = window.as_weak();
        move || {
            let (Some(window), Some(request)) = (window.upgrade(), pending.borrow_mut().take())
            else {
                return;
            };
            start_change(&window, request);
        }
    });
    // The other distros update it by themselves.
    let updates_menu = system.support == Ok(Family::Pacman) && can_update_menu(Path::new("/"));
    window.set_can_update_menu(updates_menu);
    window.on_update_menu({
        let window = window.as_weak();
        move || {
            // The dialog with the button said what it does.
            if let Some(window) = window.upgrade() {
                window.set_change(Change::UpdateMenu);
                let request = Pending {
                    action: Action::UpdateMenu,
                    package: String::new(),
                };
                start_change(&window, request);
            }
        }
    });
    window.on_close_dialog({
        let window = window.as_weak();
        move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            *pending.borrow_mut() = None;
            // The lists are old after a change, or after one that failed halfway.
            let reload = window.get_step() == Step::Finished;
            window.set_step(Step::Idle);
            if reload {
                load_kernels(&window, &system);
            }
        }
    });
    window.run()
}

#[cfg(test)]
mod tests {
    use kua_core::{BootLoader, OsRelease};

    use super::*;

    fn system(support: Result<Family, Unsupported>) -> System {
        System {
            os: OsRelease::default(),
            kernel: "6.12.0".to_string(),
            arch: "x86_64".to_string(),
            boot_loader: Some(BootLoader::SystemdBoot),
            support,
        }
    }

    #[test]
    fn summarizes_supported_system() {
        let summary = Summary::new(&system(Ok(Family::Apt)));
        assert_eq!(summary.package_manager, "apt");
        assert_eq!(summary.distro, "");
        assert_eq!(summary.boot_loader, "systemd-boot");
        assert_eq!(summary.unsupported, None);
    }

    #[test]
    fn summarizes_unsupported_system() {
        let summary = Summary::new(&system(Err(Unsupported::Container)));
        assert_eq!(summary.package_manager, "");
        assert_eq!(summary.unsupported, Some(Unsupported::Container));
    }
}
