//! What `dnf5 --assumeno` says a change would do. It works without root, and changes
//! nothing.

/// The packages a simulation would change, read from its English output, as
/// `<name>-<version>-<release>.<arch>`. An epoch other than 0 comes before the version.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Packages that would be installed or upgraded.
    pub install: Vec<String>,
    /// The names of those of `install` that are installed already, in an older version.
    pub upgrade: Vec<String>,
    /// Packages that would be removed, and those of any other change, such as a downgrade.
    pub remove: Vec<String>,
}

impl Plan {
    /// `None` if the output has no complete list of changes, as when `dnf5` cannot do them.
    pub fn parse(output: &str) -> Option<Self> {
        let mut plan = Self::default();
        let mut section = "";
        let mut current = "";
        for line in output.lines() {
            if line == "Transaction Summary:" {
                return Some(plan);
            }
            // The titles of the sections start the line, and the packages have a space.
            if !line.starts_with(' ') {
                section = line;
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            match words[..] {
                // Below the package that takes its place, which has another name if the old
                // one is obsolete.
                ["replacing", name, arch, version, ..] => {
                    if name != current {
                        plan.remove.push(full_name(name, arch, version));
                    }
                }
                [name, arch, version, ..] => {
                    current = name;
                    let package = full_name(name, arch, version);
                    match section {
                        "Installing:"
                        | "Installing dependencies:"
                        | "Installing weak dependencies:" => plan.install.push(package),
                        "Upgrading:" => {
                            plan.install.push(package);
                            plan.upgrade.push(name.to_string());
                        }
                        // Only what `dnf5` remembers about the package changes.
                        "Changing reason:" => {}
                        _ => plan.remove.push(package),
                    }
                }
                _ => {}
            }
        }
        None
    }
}

fn full_name(name: &str, arch: &str, version: &str) -> String {
    let version = version.strip_prefix("0:").unwrap_or(version);
    format!("{name}-{version}.{arch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From Fedora 45, with `installonly_limit=2` and two kernels installed.
    const EVICTION: &str = "\
Package              Arch   Version            Repository      Size
Removing:
 kernel              x86_64 0:6.19.10-300.fc44 <unknown>    0.0   B
 kernel-core         x86_64 0:6.19.10-300.fc44 <unknown>   98.5 MiB
Installing:
 kernel              x86_64 0:7.3.11-300.fc45  updates      0.0   B
 kernel-core         x86_64 0:7.3.11-300.fc45  updates    102.6 MiB
Installing dependencies:
 kernel-modules-core x86_64 0:7.3.11-300.fc45  updates     52.5 MiB

Transaction Summary:
 Installing:         3 packages
 Removing:           2 packages

";

    #[test]
    fn reads_installations_and_removals() {
        let plan = Plan::parse(EVICTION).unwrap();
        assert_eq!(
            plan.install,
            [
                "kernel-7.3.11-300.fc45.x86_64",
                "kernel-core-7.3.11-300.fc45.x86_64",
                "kernel-modules-core-7.3.11-300.fc45.x86_64"
            ]
        );
        assert_eq!(
            plan.remove,
            [
                "kernel-6.19.10-300.fc44.x86_64",
                "kernel-core-6.19.10-300.fc44.x86_64"
            ]
        );
        assert!(plan.upgrade.is_empty());
    }

    #[test]
    fn tells_upgrades_from_obsolete_packages() {
        // The first package is from Fedora 45. The second one takes the place of another.
        let plan = Plan::parse(
            "Upgrading:\n\
             \x20openssl-libs             x86_64 1:4.0.4-1.fc45 updates                           6.7 MiB\n\
             \x20  replacing openssl-libs x86_64 1:4.0.3-1.fc45 07329c6e7d1647c7a057bf988b29890a  6.7 MiB\n\
             Installing:\n\
             \x20new-name                 noarch 0:2-1.fc45     updates                           1.0 MiB\n\
             \x20  replacing old-name     noarch 0:1-1.fc45     07329c6e7d1647c7a057bf988b29890a  1.0 MiB\n\
             \n\
             Transaction Summary:\n",
        )
        .unwrap();
        assert_eq!(
            plan.install,
            [
                "openssl-libs-1:4.0.4-1.fc45.x86_64",
                "new-name-2-1.fc45.noarch"
            ]
        );
        assert_eq!(plan.upgrade, ["openssl-libs"]);
        assert_eq!(plan.remove, ["old-name-1-1.fc45.noarch"]);
    }

    #[test]
    fn any_other_change_counts_as_a_removal() {
        for title in [
            "Removing dependent packages:",
            "Removing unused dependencies:",
            "Downgrading:",
            "Something new:",
        ] {
            let output = format!("{title}\n a x86_64 0:1-1 fedora 1 B\n\nTransaction Summary:\n");
            let plan = Plan::parse(&output).unwrap();
            assert_eq!(plan.remove, ["a-1-1.x86_64"], "{title}");
        }
    }

    #[test]
    fn an_incomplete_list_is_no_plan() {
        assert_eq!(Plan::parse(""), None);
        assert_eq!(Plan::parse("Nothing to do.\n"), None);
        let cut = EVICTION.split("Transaction").next().unwrap();
        assert_eq!(Plan::parse(cut), None);
    }
}
