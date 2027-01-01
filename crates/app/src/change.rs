//! What the app shows about a kernel change, from the messages of the helper.

use std::path::{Path, PathBuf};
use std::{fs, io};

use kua_core::protocol::Message;
use kua_core::{Mount, Problem};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

/// What a check found out. Messages can come in any order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Review {
    /// What an installation downloads, and what it writes to disk, in bytes.
    pub size: Option<(u64, u64)>,
    pub blocks: Vec<Problem>,
    pub warnings: Vec<Problem>,
}

impl Review {
    pub fn add(&mut self, message: &Message) {
        match message {
            Message::Block(problem) => self.blocks.push(problem.clone()),
            Message::Warn(problem) => self.warnings.push(problem.clone()),
            Message::Size {
                download,
                installed,
            } => self.size = Some((*download, *installed)),
            Message::Downloading
            | Message::Installing
            | Message::Log(_)
            | Message::Done
            | Message::Refused
            | Message::Failed(_) => {}
        }
    }
}

/// A size for people, with a point for decimals whatever the language, as it is only
/// meant to be read.
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{} KiB", bytes.div_ceil(KIB))
    }
}

/// Where the space is missing, as a path. Empty for both `/` and `/boot`, which needs a
/// translation.
pub fn place(mount: Mount) -> &'static str {
    match mount {
        Mount::Boot => "/boot",
        Mount::Usr => "/usr",
        Mount::Var => "/var",
        Mount::Root => "/",
        Mount::BootAndRoot => "",
    }
}

/// The last line of the package manager's output, to show how it goes. Blank lines say
/// nothing.
pub fn progress_line(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

/// A line of `dnf5` without the amounts at its end, such as `100% | 5.0 KiB/s | 124.0 B |`.
/// They tell how a download goes, but for an installation they are only about one package.
pub fn without_amounts(line: &str) -> &str {
    let Some((start, _)) = line.split_once('|').filter(|_| line.starts_with('[')) else {
        return line;
    };
    match start.trim_end().rsplit_once(' ') {
        Some((step, percent)) if percent.ends_with('%') => step.trim_end(),
        _ => line,
    }
}

/// The files with the output of the last change, and with why the last check failed.
pub const LAST_CHANGE: &str = "last-change.log";
pub const LAST_CHECK: &str = "last-check.log";

/// Where one of those files goes: a folder of the user, as only root can read
/// the log of the helper.
pub fn output_path(file: &str, variable: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    // The standard says to ignore a path that is not absolute.
    let folder = |name| {
        variable(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let state = folder("XDG_STATE_HOME").or_else(|| Some(folder("HOME")?.join(".local/state")))?;
    Some(state.join("kua").join(file))
}

/// Replaces the output of the change before.
pub fn save_output(path: &Path, lines: &[String]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, lines.join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_goes_to_a_folder_of_the_user() {
        let path = |state: &str, home: &str| {
            output_path(LAST_CHANGE, |name| {
                let value = if name == "HOME" { home } else { state };
                (!value.is_empty()).then(|| value.to_string())
            })
        };
        let file = "kua/last-change.log";
        assert_eq!(
            path("/state", "/home/a"),
            Some(Path::new("/state").join(file))
        );
        let default = Path::new("/home/a/.local/state").join(file);
        assert_eq!(path("", "/home/a"), Some(default.clone()));
        assert_eq!(path("relative", "/home/a"), Some(default));
        assert_eq!(path("", ""), None);
    }

    #[test]
    fn keeps_the_output_of_the_last_change_only() {
        let folder = std::env::temp_dir().join(format!("kua-output-{}", std::process::id()));
        let path = folder.join("kua").join("last-change.log");
        save_output(&path, &["first".to_string()]).unwrap();
        save_output(&path, &["E: one".to_string(), "two".to_string()]).unwrap();
        let text = fs::read_to_string(&path);
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(text.unwrap(), "E: one\ntwo\n");
    }

    #[test]
    fn collects_what_the_helper_says() {
        let mut review = Review::default();
        for message in [
            Message::Size {
                download: 10,
                installed: 20,
            },
            Message::Warn(Problem::OtherFlavour),
            Message::Block(Problem::LastKernel),
            Message::Log("ignored".to_string()),
            Message::Refused,
        ] {
            review.add(&message);
        }
        assert_eq!(review.size, Some((10, 20)));
        assert_eq!(review.warnings, [Problem::OtherFlavour]);
        assert_eq!(review.blocks, [Problem::LastKernel]);
    }

    #[test]
    fn writes_sizes_for_people() {
        assert_eq!(format_bytes(0), "0 KiB");
        assert_eq!(format_bytes(1), "1 KiB");
        assert_eq!(format_bytes(900 * KIB), "900 KiB");
        assert_eq!(format_bytes(193_083_586), "184 MiB");
        assert_eq!(format_bytes(3 * GIB / 2), "1.5 GiB");
    }

    #[test]
    fn names_the_places() {
        assert_eq!(place(Mount::Boot), "/boot");
        assert_eq!(place(Mount::BootAndRoot), "");
    }

    #[test]
    fn hides_the_amounts_of_an_installation() {
        // From Nobara 44.
        let line =
            "[5/6] Installing kernel-0:7.2.11-200.no 100% |   5.0 KiB/s | 124.0   B |  00m00s";
        assert_eq!(
            without_amounts(line),
            "[5/6] Installing kernel-0:7.2.11-200.no"
        );
        let line =
            "[1/6] Verify package files              100% |   7.0   B/s |   4.0   B |  00m01s";
        assert_eq!(without_amounts(line), "[1/6] Verify package files");
        for other in [
            "Running transaction",
            "Setting up a | b ...",
            "[1/2] a | b",
            "[|",
            "",
        ] {
            assert_eq!(without_amounts(other), other);
        }
    }

    #[test]
    fn skips_blank_progress() {
        assert_eq!(progress_line("  \t"), None);
        assert_eq!(progress_line(" Setting up ... \n"), Some("Setting up ..."));
    }
}
