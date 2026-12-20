mod catalog;

use std::path::Path;

use kua_backends::AptBackend;
use kua_core::{Family, System};
use slint::{ModelRc, VecModel};

use crate::catalog::{Catalog, Row};

slint::include_modules!();

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The system information as shown to the user.
#[derive(Debug, PartialEq, Eq)]
struct Summary {
    distro: String,
    kernel: String,
    architecture: String,
    package_manager: String,
    /// Empty when the system is supported.
    unsupported_reason: String,
}

impl Summary {
    fn new(system: &System) -> Self {
        let or_unknown = |value: &str| {
            if value.is_empty() {
                "Unknown".to_string()
            } else {
                value.to_string()
            }
        };
        let (package_manager, unsupported_reason) = match system.support {
            Ok(family) => (family.to_string(), String::new()),
            Err(reason) => ("Not supported".to_string(), reason.to_string()),
        };

        Self {
            distro: or_unknown(&system.os.pretty_name),
            kernel: or_unknown(&system.kernel),
            architecture: or_unknown(&system.arch),
            package_manager,
            unsupported_reason,
        }
    }

    fn print(&self) {
        println!("KUA {VERSION}");
        println!("Distro:          {}", self.distro);
        println!("Kernel:          {}", self.kernel);
        println!("Architecture:    {}", self.architecture);
        println!("Package manager: {}", self.package_manager);
        if !self.unsupported_reason.is_empty() {
            println!("Unsupported:     {}", self.unsupported_reason);
        }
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
        Ok(family) => {
            let message = format!("Listing kernels with {family} is not available yet.");
            window.set_list_message(message.into());
            return;
        }
        Err(_) => return,
    }
    window.set_list_message("Loading kernels...".into());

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
                window.set_list_message("".into());
            }
            Err(error) => {
                let message = format!("Could not list the kernels. {error}");
                window.set_list_message(message.into());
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
    window.set_app_version(VERSION.into());
    window.set_distro(summary.distro.into());
    window.set_kernel(summary.kernel.into());
    window.set_architecture(summary.architecture.into());
    window.set_package_manager(summary.package_manager.into());
    window.set_unsupported_reason(summary.unsupported_reason.into());
    load_kernels(&window, &system);
    window.run()
}

#[cfg(test)]
mod tests {
    use kua_core::{Family, OsRelease, Unsupported};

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
        assert_eq!(summary.distro, "Unknown");
        assert!(summary.unsupported_reason.is_empty());
    }

    #[test]
    fn summarizes_unsupported_system() {
        let summary = Summary::new(&system(Err(Unsupported::Container)));
        assert_eq!(summary.package_manager, "Not supported");
        assert!(!summary.unsupported_reason.is_empty());
    }
}
