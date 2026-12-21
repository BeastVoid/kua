//! What `apt-get -s` says a change would do, and how big the packages are. The
//! simulation changes nothing, and works without root.

use kua_core::InstallSize;

/// The packages a simulation would change, read from its English output.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Packages that would be installed or upgraded.
    pub install: Vec<String>,
    /// Packages that would be removed or purged.
    pub remove: Vec<String>,
}

impl Plan {
    pub fn parse(output: &str) -> Self {
        let mut plan = Self::default();
        for line in output.lines() {
            let mut words = line.split_whitespace();
            match (words.next(), words.next()) {
                (Some("Inst"), Some(name)) => plan.install.push(name.to_string()),
                (Some("Remv" | "Purg"), Some(name)) => plan.remove.push(name.to_string()),
                _ => {}
            }
        }
        plan
    }
}

/// Adds up the sizes in the output of `apt-cache show --no-all-versions <packages>`.
///
/// `Size` is the download in bytes and `Installed-Size` the space on disk in KiB.
/// Packages that are in the cache already are counted too, so this is an upper bound.
/// The summary lines of `apt-get` are not used, as newer versions do not print them.
pub fn sum_sizes(output: &str) -> InstallSize {
    let mut total = InstallSize {
        download: 0,
        installed: 0,
    };
    for line in output.lines() {
        if let Some(bytes) = line.strip_prefix("Size: ") {
            total.download += bytes.trim().parse().unwrap_or(0);
        } else if let Some(kib) = line.strip_prefix("Installed-Size: ") {
            total.installed += kib.trim().parse().unwrap_or(0_u64).saturating_mul(1024);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Output of `apt-get -s install linux-image-7.3.0-11-generic` on Ubuntu.
    const INSTALL: &str = "\
NOTE: This is only a simulation!
Reading package lists...
The following NEW packages will be installed:
  linux-image-7.3.0-11-generic linux-modules-7.3.0-11-generic
0 upgraded, 2 newly installed, 0 to remove and 46 not upgraded.
Inst linux-modules-7.3.0-11-generic (7.3.0-11.12 Ubuntu:26.10/stonking-updates [amd64])
Inst linux-image-7.3.0-11-generic (7.3.0-11.12 Ubuntu:26.10/stonking-updates [amd64])
Conf linux-modules-7.3.0-11-generic (7.3.0-11.12 Ubuntu:26.10/stonking-updates [amd64])
Conf linux-image-7.3.0-11-generic (7.3.0-11.12 Ubuntu:26.10/stonking-updates [amd64])
";

    #[test]
    fn reads_an_installation() {
        let plan = Plan::parse(INSTALL);
        assert_eq!(
            plan.install,
            [
                "linux-modules-7.3.0-11-generic",
                "linux-image-7.3.0-11-generic"
            ]
        );
        assert!(plan.remove.is_empty());
    }

    #[test]
    fn reads_removals() {
        let plan = Plan::parse(
            "Remv linux-image-7.3.0-9-generic [7.3.0-9.9]\n\
             Purg linux-modules-7.3.0-9-generic [7.3.0-9.9]\n\
             Purg linux-image-generic [7.3.0.15.15] [linux-main-modules-zfs-7.3.0-15-generic:amd64 ]\n\
             Inst linux-image-unsigned-7.3.0-15-generic (7.3.0-15.15 Ubuntu:26.10 [amd64])\n",
        );
        assert_eq!(
            plan.remove,
            [
                "linux-image-7.3.0-9-generic",
                "linux-modules-7.3.0-9-generic",
                "linux-image-generic"
            ]
        );
        assert_eq!(plan.install, ["linux-image-unsigned-7.3.0-15-generic"]);
    }

    #[test]
    fn ignores_everything_else() {
        assert_eq!(Plan::parse(""), Plan::default());
        assert_eq!(
            Plan::parse("Install the following:\nRemove all\n"),
            Plan::default()
        );
    }

    /// Real output of `apt-cache show --no-all-versions` for two packages.
    const SHOW: &str = "\
Package: linux-image-7.3.0-11-generic
Architecture: amd64
Installed-Size: 17412
Version: 7.3.0-11.12
Size: 17515316
Description: Signed kernel image generic

Package: linux-modules-7.3.0-11-generic
Installed-Size: 167171
Version: 7.3.0-11.12
Size: 173097152
";

    #[test]
    fn adds_up_the_sizes() {
        assert_eq!(
            sum_sizes(SHOW),
            InstallSize {
                download: 17_515_316 + 173_097_152,
                installed: (17_412 + 167_171) * 1024,
            }
        );
    }

    #[test]
    fn missing_or_odd_sizes_count_as_nothing() {
        let zero = InstallSize {
            download: 0,
            installed: 0,
        };
        assert_eq!(sum_sizes(""), zero);
        assert_eq!(sum_sizes("Size: x\nInstalled-Size: -5\nSize: \n"), zero);
        // Only the exact field names count, not others that end the same.
        assert_eq!(sum_sizes("Original-Size: 9\nDownload-Size: 9\n"), zero);
    }
}
