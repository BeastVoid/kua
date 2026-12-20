mod catalog;
mod language;

use std::path::Path;

use kua_backends::AptBackend;
use kua_core::{Family, System, Unsupported};
use slint::{ModelRc, VecModel};

use crate::catalog::{Catalog, Row};

slint::include_modules!();

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The system information to show. Unknown values are empty.
#[derive(Debug, PartialEq, Eq)]
struct Summary {
    distro: String,
    kernel: String,
    architecture: String,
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

fn model(rows: Vec<Row>) -> ModelRc<KernelRow> {
    let rows: Vec<KernelRow> = rows
        .into_iter()
        .map(|row| KernelRow {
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
    match system.support {
        Ok(Family::Apt) => {}
        Ok(_) => {
            window.set_list_state(ListState::Unavailable);
            return;
        }
        Err(_) => return,
    }
    window.set_list_state(ListState::Loading);

    let window = window.as_weak();
    let release = system.kernel.clone();
    std::thread::spawn(move || {
        let backend: AptBackend = AptBackend::default();
        let result = Catalog::load(&backend, &release);
        // Fails only if the window is already closed.
        let _ = window.upgrade_in_event_loop(move |window| match result {
            Ok(catalog) => {
                window.set_installed(model(catalog.installed));
                window.set_available(model(catalog.available));
                window.set_all_available(model(catalog.all_available));
                window.set_list_state(ListState::Ready);
            }
            Err(error) => {
                window.set_list_error(error.to_string().into());
                window.set_list_state(ListState::Failed);
            }
        });
    });
}

fn main() -> Result<(), slint::PlatformError> {
    let system = kua_core::detect(Path::new("/"));
    let summary = Summary::new(&system);

    // Text output for terminals without a graphical session.
    if std::env::args().any(|arg| arg == "--info") {
        summary.print();
        return Ok(());
    }

    let window = MainWindow::new()?;
    // Only possible once a window exists. English needs no translation.
    let language = language::select(|name| std::env::var(name).ok());
    if let Err(error) = slint::select_bundled_translation(language) {
        eprintln!("Could not select the translation: {error}");
    }
    window.set_app_version(VERSION.into());
    window.set_distro(summary.distro.into());
    window.set_kernel(summary.kernel.into());
    window.set_architecture(summary.architecture.into());
    window.set_package_manager(summary.package_manager.into());
    window.set_unsupported_reason(reason(summary.unsupported));
    load_kernels(&window, &system);
    window.run()
}

#[cfg(test)]
mod tests {
    use kua_core::OsRelease;

    use super::*;

    fn system(support: Result<Family, Unsupported>) -> System {
        System {
            os: OsRelease::default(),
            kernel: "6.12.0".to_string(),
            arch: "x86_64".to_string(),
            support,
        }
    }

    #[test]
    fn summarizes_supported_system() {
        let summary = Summary::new(&system(Ok(Family::Apt)));
        assert_eq!(summary.package_manager, "apt");
        assert_eq!(summary.distro, "");
        assert_eq!(summary.unsupported, None);
    }

    #[test]
    fn summarizes_unsupported_system() {
        let summary = Summary::new(&system(Err(Unsupported::Container)));
        assert_eq!(summary.package_manager, "");
        assert_eq!(summary.unsupported, Some(Unsupported::Container));
    }
}
