//! The text protocol between the app and `kua-helper`.
//!
//! The helper prints one message per line on its standard output, and ends with
//! a `result` line. The exit code tells the same in a number.

use std::fmt;
use std::str::FromStr;

use crate::{Mount, Problem};

/// The meaning of the exit code of `kua-helper`.
pub mod exit {
    pub const OK: i32 = 0;
    /// The change was allowed but failed.
    pub const FAILED: i32 = 1;
    /// The request is not valid.
    pub const BAD_REQUEST: i32 = 2;
    /// The safety checks blocked the change.
    pub const REFUSED: i32 = 3;
    /// This system is not supported.
    pub const UNSUPPORTED: i32 = 4;
    /// Another change is running.
    pub const BUSY: i32 = 5;
    /// Changes need root.
    pub const NOT_ROOT: i32 = 6;
    /// The user cancelled the check or the download. Nothing was changed.
    pub const CANCELLED: i32 = 7;
    /// The download failed. Nothing was changed.
    pub const DOWNLOAD_FAILED: i32 = 8;
}

/// The line that the app writes to the helper to stop the check or the download.
pub const CANCEL: &str = "cancel";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Remove,
    /// The kernel starts by default from now on.
    SetDefault,
    /// The kernel starts on the next restart only.
    StartOnce,
    /// Back to the normal behaviour: no kernel is chosen. Takes no package.
    AlwaysNewest,
    /// Makes the menu of GRUB again, on systems that do not do it by themselves. Takes no
    /// package.
    UpdateMenu,
}

impl Action {
    pub fn takes_package(self) -> bool {
        !matches!(self, Self::AlwaysNewest | Self::UpdateMenu)
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Install => "install",
            Self::Remove => "remove",
            Self::SetDefault => "set-default",
            Self::StartOnce => "start-once",
            Self::AlwaysNewest => "always-newest",
            Self::UpdateMenu => "update-menu",
        })
    }
}

impl FromStr for Action {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        match text {
            "install" => Ok(Self::Install),
            "remove" => Ok(Self::Remove),
            "set-default" => Ok(Self::SetDefault),
            "start-once" => Ok(Self::StartOnce),
            "always-newest" => Ok(Self::AlwaysNewest),
            "update-menu" => Ok(Self::UpdateMenu),
            _ => Err(()),
        }
    }
}

/// One line of the output of the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// The change is blocked for this reason.
    Block(Problem),
    /// The change needs care for this reason.
    Warn(Problem),
    /// What an installation downloads and writes to disk, in bytes, as the package
    /// manager says. Sent before the checks, for the app to show.
    Size { download: u64, installed: u64 },
    /// The download starts, first of the lists of packages. Until [`Self::Installing`] it can be cancelled.
    Downloading,
    /// Everything is downloaded, and the system changes from now on.
    Installing,
    /// A line of what the package manager printed while it made the change.
    Log(String),
    /// The check passed, or the change was made.
    Done,
    /// The safety checks blocked the change.
    Refused,
    /// The request or the change failed.
    Failed(String),
}

/// `text` as one line: a line break would let the text look like another message.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Block(problem) => write!(f, "block {}", code(problem)),
            Self::Warn(problem) => write!(f, "warn {}", code(problem)),
            Self::Size {
                download,
                installed,
            } => write!(f, "size {download} {installed}"),
            Self::Log(line) => write!(f, "log {}", one_line(line)),
            Self::Downloading => f.write_str("downloading"),
            Self::Installing => f.write_str("installing"),
            Self::Done => f.write_str("result ok"),
            Self::Refused => f.write_str("result refused"),
            // One line only, so that the output stays easy to read.
            Self::Failed(reason) => write!(f, "result failed {}", one_line(reason)),
        }
    }
}

impl FromStr for Message {
    type Err = ();

    fn from_str(line: &str) -> Result<Self, ()> {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("block ") {
            return from_code(rest).map(Self::Block).ok_or(());
        }
        if let Some(rest) = line.strip_prefix("warn ") {
            return from_code(rest).map(Self::Warn).ok_or(());
        }
        if let Some(reason) = line.strip_prefix("result failed ") {
            return Ok(Self::Failed(reason.to_string()));
        }
        if let Some(rest) = line.strip_prefix("size ") {
            let mut numbers = rest.split(' ').map(|word| word.parse::<u64>().ok());
            return match (
                numbers.next().flatten(),
                numbers.next().flatten(),
                numbers.next(),
            ) {
                (Some(download), Some(installed), None) => Ok(Self::Size {
                    download,
                    installed,
                }),
                _ => Err(()),
            };
        }
        // Trailing spaces were removed above, so an empty line is `log`.
        if let Some(text) = line.strip_prefix("log ") {
            return Ok(Self::Log(text.to_string()));
        }
        match line {
            "log" => Ok(Self::Log(String::new())),
            "downloading" => Ok(Self::Downloading),
            "installing" => Ok(Self::Installing),
            "result ok" => Ok(Self::Done),
            "result refused" => Ok(Self::Refused),
            _ => Err(()),
        }
    }
}

fn mount_code(mount: Mount) -> &'static str {
    match mount {
        Mount::Boot => "boot",
        Mount::Usr => "usr",
        Mount::Var => "var",
        Mount::Root => "root",
        Mount::BootAndRoot => "boot-and-root",
    }
}

fn code(problem: &Problem) -> String {
    match problem {
        Problem::RunningKernel => "running-kernel".to_string(),
        Problem::NotInstalled => "not-installed".to_string(),
        Problem::LastKernel => "last-kernel".to_string(),
        Problem::AlreadyInstalled => "already-installed".to_string(),
        Problem::LowSpace {
            mount,
            free,
            needed,
        } => format!("low-space {} {free} {needed}", mount_code(*mount)),
        // The names of packages have no spaces.
        Problem::NeededBy(packages) => format!("needed-by {packages}"),
        Problem::CannotInstall => "cannot-install".to_string(),
        Problem::NoFallback => "no-fallback".to_string(),
        Problem::OtherFlavour => "other-flavour".to_string(),
        Problem::Upgrades(packages) => format!("upgrades {packages}"),
        Problem::SpaceUnknown => "space-unknown".to_string(),
        Problem::DefaultKernel => "default-kernel".to_string(),
        Problem::OtherDefault => "other-default".to_string(),
        Problem::NotInBootMenu => "not-in-boot-menu".to_string(),
        Problem::StillInBootMenu => "still-in-boot-menu".to_string(),
        Problem::BootManaged => "boot-managed".to_string(),
        Problem::OnceWouldStay => "once-would-stay".to_string(),
        Problem::OnlyOnce => "only-once".to_string(),
        Problem::OnceNeedsUefi => "once-needs-uefi".to_string(),
    }
}

fn from_code(text: &str) -> Option<Problem> {
    let mut words = text.split(' ');
    let problem = match words.next()? {
        "running-kernel" => Problem::RunningKernel,
        "not-installed" => Problem::NotInstalled,
        "last-kernel" => Problem::LastKernel,
        "already-installed" => Problem::AlreadyInstalled,
        "low-space" => {
            let mount = match words.next()? {
                "boot" => Mount::Boot,
                "usr" => Mount::Usr,
                "var" => Mount::Var,
                "root" => Mount::Root,
                "boot-and-root" => Mount::BootAndRoot,
                _ => return None,
            };
            Problem::LowSpace {
                mount,
                free: words.next()?.parse().ok()?,
                needed: words.next()?.parse().ok()?,
            }
        }
        "needed-by" => Problem::NeededBy(words.next()?.to_string()),
        "cannot-install" => Problem::CannotInstall,
        "no-fallback" => Problem::NoFallback,
        "other-flavour" => Problem::OtherFlavour,
        "upgrades" => Problem::Upgrades(words.next()?.to_string()),
        "space-unknown" => Problem::SpaceUnknown,
        "default-kernel" => Problem::DefaultKernel,
        "other-default" => Problem::OtherDefault,
        "not-in-boot-menu" => Problem::NotInBootMenu,
        "still-in-boot-menu" => Problem::StillInBootMenu,
        "boot-managed" => Problem::BootManaged,
        "once-would-stay" => Problem::OnceWouldStay,
        "only-once" => Problem::OnlyOnce,
        "once-needs-uefi" => Problem::OnceNeedsUefi,
        _ => return None,
    };
    // Nothing may follow the code.
    words.next().is_none().then_some(problem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_a_round_trip() {
        let messages = [
            Message::Block(Problem::RunningKernel),
            Message::Block(Problem::LowSpace {
                mount: Mount::BootAndRoot,
                free: 123,
                needed: 456,
            }),
            Message::Block(Problem::NeededBy(
                "linux-image-generic,linux-generic".to_string(),
            )),
            Message::Block(Problem::CannotInstall),
            Message::Block(Problem::DefaultKernel),
            Message::Block(Problem::NotInBootMenu),
            Message::Warn(Problem::StillInBootMenu),
            Message::Block(Problem::OnceWouldStay),
            Message::Block(Problem::OnlyOnce),
            Message::Block(Problem::OnceNeedsUefi),
            Message::Warn(Problem::OtherDefault),
            Message::Warn(Problem::NoFallback),
            Message::Warn(Problem::Upgrades("linux-base,linux-perf".to_string())),
            Message::Size {
                download: 190_000_000,
                installed: 308_000_000,
            },
            Message::Log("Setting up linux-image-7.3.0-11-generic (7.3.0-11.11) ...".to_string()),
            Message::Log(String::new()),
            Message::Downloading,
            Message::Installing,
            Message::Done,
            Message::Refused,
            Message::Failed("apt-get failed: exit status 100".to_string()),
        ];
        for message in messages {
            assert_eq!(message.to_string().parse(), Ok(message));
        }
    }

    #[test]
    fn what_the_package_manager_prints_cannot_pass_for_a_message() {
        // A package script that prints what looks like a result is only a log line.
        let message = Message::Log("done\nresult ok\r\nblock running-kernel".to_string());
        let line = message.to_string();
        assert_eq!(line.lines().count(), 1);
        assert_eq!(
            line.parse(),
            Ok(Message::Log(
                "done result ok  block running-kernel".to_string()
            ))
        );
        let tab = Message::Log("a\tb\u{1b}[0m".to_string()).to_string();
        assert!(tab.chars().all(|c| !c.is_control()));
    }

    #[test]
    fn every_mount_survives_a_round_trip() {
        for mount in [
            Mount::Boot,
            Mount::Usr,
            Mount::Var,
            Mount::Root,
            Mount::BootAndRoot,
        ] {
            let message = Message::Block(Problem::LowSpace {
                mount,
                free: 1,
                needed: 2,
            });
            assert_eq!(message.to_string().parse(), Ok(message));
        }
        assert_eq!(
            Message::Block(Problem::LowSpace {
                mount: Mount::Usr,
                free: 5,
                needed: 9
            })
            .to_string(),
            "block low-space usr 5 9"
        );
    }

    #[test]
    fn rejects_unknown_or_malformed_lines() {
        for line in [
            "",
            "hello",
            "block",
            "block unknown-problem",
            "block low-space boot 1",
            "block low-space sideways 1 2",
            "block running-kernel extra",
            "block needed-by",
            "block needed-by linux-generic extra",
            "result maybe",
            "size",
            "size 1",
            "size 1 x",
            "size 1 2 3",
            "size -1 2",
            "logs",
        ] {
            assert_eq!(line.parse::<Message>(), Err(()), "{line:?}");
        }
    }

    #[test]
    fn failures_stay_on_one_line() {
        let message = Message::Failed("first\nsecond".to_string());
        assert_eq!(message.to_string(), "result failed first second");
    }

    #[test]
    fn parses_actions() {
        assert_eq!("install".parse(), Ok(Action::Install));
        assert_eq!("purge".parse::<Action>(), Err(()));
        for action in [
            Action::Install,
            Action::Remove,
            Action::SetDefault,
            Action::StartOnce,
            Action::AlwaysNewest,
            Action::UpdateMenu,
        ] {
            assert_eq!(action.to_string().parse(), Ok(action));
        }
    }
}
