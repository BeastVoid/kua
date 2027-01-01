//! The language of the system. Every command runs in English, as KUA reads what it prints. The
//! ones that write the boot menu must not: its titles are in the language they run in.

use std::fs;
use std::path::Path;

/// Runs a program with other variables. An absolute path, so that `PATH` cannot replace it.
pub(crate) const ENV: &str = "/usr/bin/env";

/// The setting of the system, as `LANG=es_ES.UTF-8`.
pub(crate) fn system_language(root: &Path) -> String {
    let is_plain = |name: &&str| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-@".contains(c))
    };
    // The second one is of Debian.
    let text = ["etc/locale.conf", "etc/default/locale"]
        .iter()
        .find_map(|file| fs::read_to_string(root.join(file)).ok())
        .unwrap_or_default();
    let name = text
        .lines()
        .find_map(|line| line.strip_prefix("LANG="))
        .map(|name| name.trim().trim_matches('"'))
        .filter(is_plain)
        .unwrap_or("C");
    format!("LANG={name}")
}

/// The arguments for [`ENV`] to run a program in that language.
pub(crate) fn in_language<'a>(
    language: &'a str,
    program: &'a str,
    args: &[&'a str],
) -> Vec<&'a str> {
    let mut all = vec!["--unset=LC_ALL", language, program];
    all.extend(args);
    all
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::pacman::tests::FakeRoot;

    use super::*;

    /// The command that runs, for the fake systems of the tests.
    pub(crate) fn real_command<'a>(
        program: &'a str,
        args: &'a [&'a str],
    ) -> (&'a str, &'a [&'a str]) {
        match args {
            ["--unset=LC_ALL", language, real, rest @ ..] if program == ENV => {
                assert!(language.starts_with("LANG="));
                (real, rest)
            }
            _ => (program, args),
        }
    }

    #[test]
    fn reads_the_language_of_the_system() {
        let root = FakeRoot::new("language", &[]);
        assert_eq!(system_language(&root.0), "LANG=C");
        root.write("etc/default/locale", "LANG=\"es_AR.UTF-8\"\n");
        assert_eq!(system_language(&root.0), "LANG=es_AR.UTF-8");
        for text in ["LANG=", "LANG=a b", "LANG=$(reboot)", "LANG=es/../x"] {
            root.write("etc/locale.conf", text);
            assert_eq!(system_language(&root.0), "LANG=C", "{text}");
        }
    }
}
