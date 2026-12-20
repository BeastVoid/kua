use std::path::Path;

use kua_core::System;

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

fn main() -> Result<(), slint::PlatformError> {
    let summary = Summary::new(&kua_core::detect(Path::new("/")));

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
