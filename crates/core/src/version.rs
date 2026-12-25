//! Parsing and ordering of kernel version strings.

use std::cmp::Ordering;
use std::fmt;

/// Development stage. Release candidates sort before the final release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Rc(u64),
    Final,
}

/// A kernel version, such as `7.3.0-15-generic` or `7.4~rc3`.
///
/// The order is only meaningful between kernels of the same flavour and distro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelVersion {
    raw: String,
    major: u64,
    minor: u64,
    patch: u64,
    stage: Stage,
    /// Numbers of the distro revision, such as `[15]` in `7.3.0-15-generic`.
    revision: Vec<u64>,
}

impl KernelVersion {
    /// Returns `None` if `text` does not start with `major.minor`.
    pub fn parse(text: &str) -> Option<Self> {
        let raw = text.trim();
        let (major, rest) = leading_number(raw)?;
        let (minor, mut rest) = leading_number(rest.strip_prefix('.')?)?;
        let mut patch = 0;
        if let Some((number, after)) = rest.strip_prefix('.').and_then(leading_number) {
            patch = number;
            rest = after;
        }
        // The architecture suffix is not part of the revision.
        for suffix in [".x86_64", ".i686", "-amd64", "-686-pae", "-686"] {
            rest = rest.strip_suffix(suffix).unwrap_or(rest);
        }
        let (stage, rest) = split_stage(rest);

        Some(Self {
            raw: raw.to_string(),
            major,
            minor,
            patch,
            stage,
            revision: numbers(&rest),
        })
    }

    pub fn is_release_candidate(&self) -> bool {
        self.stage != Stage::Final
    }
}

impl Ord for KernelVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch, self.stage)
            .cmp(&(other.major, other.minor, other.patch, other.stage))
            .then_with(|| self.revision.cmp(&other.revision))
            // Keeps the order consistent with equality.
            .then_with(|| self.raw.cmp(&other.raw))
    }
}

impl PartialOrd for KernelVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for KernelVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Splits the digits at the start of `text` from the rest.
fn leading_number(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let number = text[..end].parse().ok()?;
    Some((number, &text[end..]))
}

/// Finds an `rcN` marker and returns the text without it.
///
/// The marker must not be the end of a word, so `src2` or `arc1` do not count.
fn split_stage(text: &str) -> (Stage, String) {
    for (start, _) in text.match_indices("rc") {
        let after_letter = text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if after_letter {
            continue;
        }
        if let Some((number, after)) = leading_number(&text[start + 2..]) {
            let remainder = format!("{}{after}", &text[..start]);
            return (Stage::Rc(number), remainder);
        }
    }
    (Stage::Final, text.to_string())
}

fn numbers(text: &str) -> Vec<u64> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> KernelVersion {
        KernelVersion::parse(text).unwrap()
    }

    fn assert_ascending(versions: &[&str]) {
        for pair in versions.windows(2) {
            assert!(
                version(pair[0]) < version(pair[1]),
                "{} should be older than {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn parses_distro_versions() {
        for text in [
            "7.3.0-15-generic",
            "7.2.11-300.fc45.x86_64",
            "7.3.9-2-cachyos",
            "6.12.9+deb13-amd64",
            "7.4~rc3",
        ] {
            assert_eq!(version(text).to_string(), text);
        }
    }

    #[test]
    fn rejects_other_text() {
        for text in ["", "linux", "7", "v7.3", "7.x"] {
            assert_eq!(KernelVersion::parse(text), None, "{text}");
        }
    }

    #[test]
    fn detects_release_candidates() {
        assert_eq!(version("7.4~rc3").stage, Stage::Rc(3));
        assert_eq!(version("6.19rc5-1").stage, Stage::Rc(5));
        assert_eq!(version("6.19.0-061900rc1-generic").stage, Stage::Rc(1));
        assert_eq!(version("6.12.0-0.rc1.20.fc42").stage, Stage::Rc(1));
        assert_eq!(version("7.4.0-rc2").stage, Stage::Rc(2));
        assert_eq!(version("7.4.0-1_rc4").stage, Stage::Rc(4));
        assert!(!version("6.12.1-arch1-1").is_release_candidate());
    }

    #[test]
    fn does_not_mistake_words_for_release_candidates() {
        for text in [
            "7.3.0-1-src2",
            "7.3.0-1-arc1",
            "7.3.0-1-march3",
            "7.3.0-1-source1",
            "7.3.0-1-rc",
            "7.3.0-1-rcx2",
        ] {
            assert!(!version(text).is_release_candidate(), "{text}");
        }
    }

    #[test]
    fn skips_a_false_marker_and_finds_the_real_one() {
        let version = version("7.4.0-1-src2-rc3");
        assert_eq!(version.stage, Stage::Rc(3));
    }

    #[test]
    fn compares_numbers_and_not_text() {
        assert_ascending(&["6.9.0", "6.10.0", "6.10.2", "6.10.10", "7.0"]);
        assert_ascending(&["7.3.0-9-generic", "7.3.0-15-generic"]);
        assert_ascending(&["6.12.1-arch1-1", "6.12.1-arch1-2", "6.12.1-arch2-1"]);
    }

    #[test]
    fn the_architecture_is_not_part_of_the_revision() {
        for end in ["amd64", "rt-amd64", "686", "686-pae"] {
            let revisions = ["deb13", "deb13.1", "deb13.2", "deb14"];
            let versions = revisions.map(|revision| format!("6.12.90+{revision}-{end}"));
            assert_ascending(&versions.each_ref().map(String::as_str));
        }
    }

    #[test]
    fn sorts_release_candidates_before_final() {
        assert_ascending(&["7.3.9", "7.4~rc1", "7.4~rc2", "7.4.0"]);
    }
}
