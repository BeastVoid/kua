//! What the app shows about a kernel change, from the messages of the helper.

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
            Message::Log(_) | Message::Done | Message::Refused | Message::Failed(_) => {}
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

/// Where the space is missing, as a path.
pub fn place(mount: Mount) -> &'static str {
    match mount {
        Mount::Boot => "/boot",
        Mount::Usr => "/usr",
        Mount::Var => "/var",
        Mount::Root => "/",
        Mount::BootAndRoot => "/ and /boot",
    }
}

/// The last line of the package manager's output, to show how it goes. Blank lines say
/// nothing.
pub fn progress_line(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(place(Mount::BootAndRoot), "/ and /boot");
    }

    #[test]
    fn skips_blank_progress() {
        assert_eq!(progress_line("  \t"), None);
        assert_eq!(progress_line(" Setting up ... \n"), Some("Setting up ..."));
    }
}
