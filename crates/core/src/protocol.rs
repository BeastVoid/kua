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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Remove,
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Install => "install",
            Self::Remove => "remove",
        })
    }
}

impl FromStr for Action {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        match text {
            "install" => Ok(Self::Install),
            "remove" => Ok(Self::Remove),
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
    /// The check passed, or the change was made.
    Done,
    /// The safety checks blocked the change.
    Refused,
    /// The request or the change failed.
    Failed(String),
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Block(problem) => write!(f, "block {}", code(problem)),
            Self::Warn(problem) => write!(f, "warn {}", code(problem)),
            Self::Done => f.write_str("result ok"),
            Self::Refused => f.write_str("result refused"),
            // One line only, so that the output stays easy to read.
            Self::Failed(reason) => write!(f, "result failed {}", reason.replace('\n', " ")),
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
        match line {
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
        Problem::NoFallback => "no-fallback".to_string(),
        Problem::OtherFlavour => "other-flavour".to_string(),
        Problem::SpaceUnknown => "space-unknown".to_string(),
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
        "no-fallback" => Problem::NoFallback,
        "other-flavour" => Problem::OtherFlavour,
        "space-unknown" => Problem::SpaceUnknown,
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
            Message::Warn(Problem::NoFallback),
            Message::Done,
            Message::Refused,
            Message::Failed("apt-get failed: exit status 100".to_string()),
        ];
        for message in messages {
            assert_eq!(message.to_string().parse(), Ok(message));
        }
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
            "result maybe",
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
        assert_eq!("remove".parse(), Ok(Action::Remove));
        assert_eq!("purge".parse::<Action>(), Err(()));
        assert_eq!(Action::Remove.to_string(), "remove");
    }
}
