//! The kernel lists as shown to the user.

use kua_core::{Backend, BackendError, Kernel};

/// One line of a kernel list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub version: String,
    pub package: String,
    pub running: bool,
    /// Older than the running kernel. Only known within its flavour.
    pub older: bool,
    pub release_candidate: bool,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub installed: Vec<Row>,
    /// Kernels that can be installed, of the same flavour as the running one.
    pub available: Vec<Row>,
    /// The same for every flavour, grouped by it, the running one first.
    pub all_available: Vec<Row>,
}

impl Catalog {
    pub fn load(backend: &(dyn Backend + Sync), release: &str) -> Result<Self, BackendError> {
        // Both ask the package manager, which is slow, so they run together.
        let (installed, available) = std::thread::scope(|scope| {
            let available = scope.spawn(|| backend.available());
            let installed = backend.installed();
            let available = available
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (installed, available)
        });
        let installed = installed?;
        // Unknown for custom kernels, which then see every flavour.
        let running = installed.iter().find(|k| backend.is_running(k, release));
        let flavour = running.map(|k| backend.flavour(k));
        let row = |kernel: &Kernel| Row {
            running: backend.is_running(kernel, release),
            older: running.is_some_and(|running| {
                kernel.version < running.version
                    && backend.flavour(kernel) == backend.flavour(running)
            }),
            release_candidate: kernel.version.is_release_candidate(),
            package: kernel.package.clone(),
            version: kernel.version.to_string(),
        };
        // Release candidates are opt-in, which is not available yet.
        let offered: Vec<Kernel> = available?
            .into_iter()
            .filter(|k| !k.version.is_release_candidate())
            .filter(|k| !installed.iter().any(|other| backend.is_same(other, k)))
            .collect();
        // The sort is stable, so each group stays newest first.
        let mut grouped: Vec<&Kernel> = offered.iter().collect();
        grouped.sort_by_cached_key(|k| {
            let own = backend.flavour(k);
            (flavour.as_ref() != Some(&own), own)
        });
        let same_flavour = grouped
            .iter()
            .copied()
            .filter(|k| flavour.as_ref().is_none_or(|f| *f == backend.flavour(k)));

        Ok(Self {
            installed: installed.iter().map(row).collect(),
            available: same_flavour.map(row).collect(),
            all_available: grouped.into_iter().map(row).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use kua_core::KernelVersion;

    use super::*;

    /// Packages are named `<release>`, and the flavour follows the last `-`.
    struct FakeBackend {
        installed: &'static [&'static str],
        available: &'static [&'static str],
    }

    fn kernels(releases: &[&str]) -> Vec<Kernel> {
        releases
            .iter()
            .map(|release| Kernel {
                package: release.to_string(),
                version: KernelVersion::parse(release).unwrap(),
            })
            .collect()
    }

    impl Backend for FakeBackend {
        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(kernels(self.installed))
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(kernels(self.available))
        }

        fn flavour(&self, kernel: &Kernel) -> String {
            kernel.package.rsplit('-').next().unwrap().to_string()
        }

        fn is_running(&self, kernel: &Kernel, release: &str) -> bool {
            kernel.package == release
        }
    }

    const BACKEND: FakeBackend = FakeBackend {
        installed: &["7.3.0-15-generic"],
        available: &[
            "7.4.0-rc1-generic",
            "7.3.0-16-generic",
            "7.3.0-15-generic",
            "7.3.0-16-aws",
        ],
    };

    fn versions(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| row.version.as_str()).collect()
    }

    #[test]
    fn filters_by_flavour_and_hides_release_candidates() {
        let catalog = Catalog::load(&BACKEND, "7.3.0-15-generic").unwrap();
        assert_eq!(versions(&catalog.available), ["7.3.0-16-generic"]);
        assert_eq!(catalog.all_available.len(), 2);
    }

    #[test]
    fn groups_by_flavour_with_the_running_one_first() {
        let backend = FakeBackend {
            installed: &["7.3.0-15-generic"],
            available: &[
                "7.3.0-1009-aws",
                "7.3.0-1008-oracle",
                "7.3.0-1008-aws",
                "7.3.0-16-generic",
            ],
        };
        let catalog = Catalog::load(&backend, "7.3.0-15-generic").unwrap();
        assert_eq!(
            versions(&catalog.all_available),
            [
                "7.3.0-16-generic",
                "7.3.0-1009-aws",
                "7.3.0-1008-aws",
                "7.3.0-1008-oracle"
            ]
        );
    }

    #[test]
    fn marks_the_running_kernel_and_does_not_offer_it() {
        let catalog = Catalog::load(&BACKEND, "7.3.0-15-generic").unwrap();
        assert!(catalog.installed[0].running);
        assert!(!versions(&catalog.all_available).contains(&"7.3.0-15-generic"));
    }

    /// Packages with one version, as the flavours of Arch.
    struct ByPackage;

    fn flavours(packages: &[&str]) -> Vec<Kernel> {
        packages
            .iter()
            .map(|package| Kernel {
                package: package.to_string(),
                version: KernelVersion::parse("7.3.9-1").unwrap(),
            })
            .collect()
    }

    impl Backend for ByPackage {
        fn installed(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(flavours(&["linux-cachyos"]))
        }

        fn available(&self) -> Result<Vec<Kernel>, BackendError> {
            Ok(flavours(&["linux-cachyos", "linux-cachyos-bore"]))
        }

        fn flavour(&self, _kernel: &Kernel) -> String {
            String::new()
        }

        fn is_running(&self, kernel: &Kernel, _release: &str) -> bool {
            kernel.package == "linux-cachyos"
        }

        fn is_same(&self, one: &Kernel, other: &Kernel) -> bool {
            one.package == other.package
        }
    }

    #[test]
    fn asks_the_backend_what_is_the_same_kernel() {
        let catalog = Catalog::load(&ByPackage, "7.3.9-1-cachyos").unwrap();
        assert_eq!(catalog.available.len(), 1);
        assert_eq!(catalog.available[0].package, "linux-cachyos-bore");
    }

    #[test]
    fn marks_kernels_older_than_the_running_one() {
        let backend = FakeBackend {
            installed: &["7.3.0-15-generic"],
            available: &["7.3.0-16-generic", "7.3.0-11-generic", "7.2.0-1-aws"],
        };
        let catalog = Catalog::load(&backend, "7.3.0-15-generic").unwrap();
        let older: Vec<bool> = catalog.all_available.iter().map(|r| r.older).collect();
        // The other flavour is not compared.
        assert_eq!(older, [false, true, false]);
    }

    #[test]
    fn shows_every_flavour_for_a_custom_kernel() {
        let catalog = Catalog::load(&BACKEND, "7.3.0-custom").unwrap();
        assert_eq!(catalog.available, catalog.all_available);
    }
}
