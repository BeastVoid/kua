//! What the helper accepts. Everything else is refused.

use std::ffi::OsString;
use std::fmt;

use kua_core::protocol::Action;

pub const USAGE: &str =
    "usage: kua-helper [check] <install|remove|set-default|start-once> <package>
       kua-helper [check] <always-newest|update-menu>";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Only reports what the safety checks say. Needs no root.
    Check,
    /// Changes the system. Needs root.
    Execute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub mode: Mode,
    pub action: Action,
    /// Empty for an operation that takes none.
    pub package: String,
}

/// As it is written to the log.
impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.action)?;
        if self.action.takes_package() {
            write!(f, " {}", self.package)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidRequest(pub String);

impl fmt::Display for InvalidRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The arguments as text. An argument that is not valid UTF-8 cannot name a kernel
/// package, and is a bad request, not a crash.
pub fn arguments(args: impl Iterator<Item = OsString>) -> Result<Vec<String>, InvalidRequest> {
    args.map(|arg| {
        arg.into_string()
            .map_err(|_| InvalidRequest("arguments must be valid text".to_string()))
    })
    .collect()
}

impl Request {
    /// Parses the arguments after the program name.
    pub fn parse(args: &[String]) -> Result<Self, InvalidRequest> {
        let (mode, rest) = match args {
            [first, rest @ ..] if first == "check" => (Mode::Check, rest),
            _ => (Mode::Execute, args),
        };
        let wrong_count = || InvalidRequest("wrong number of arguments".to_string());
        let (action, rest) = rest.split_first().ok_or_else(wrong_count)?;
        let action: Action = action
            .parse()
            .map_err(|()| InvalidRequest(format!("unknown operation {action:?}")))?;
        let package = match rest {
            [package] if action.takes_package() => package,
            [] if !action.takes_package() => &String::new(),
            _ => return Err(wrong_count()),
        };
        if action.takes_package() && !is_kernel_package(package) {
            return Err(InvalidRequest(format!("not a kernel package: {package:?}")));
        }

        Ok(Self {
            mode,
            action,
            package: package.clone(),
        })
    }
}

/// Kernel image packages: `linux-image-7.3.0-15-generic` with `apt`,
/// `kernel-core-7.3.11-300.fc45.x86_64` with `dnf`, which has many versions of one name, and
/// `linux-zen` with `pacman`, which has one.
///
/// Only a first filter: the package must also be an installed or an offered kernel.
fn is_kernel_package(name: &str) -> bool {
    if is_arch_flavour(name) {
        return true;
    }
    let prefixes = [
        "linux-image-unsigned-",
        "linux-image-",
        "kernel-core-",
        "kernel-debug-core-",
    ];
    let Some(release) = prefixes.iter().find_map(|prefix| name.strip_prefix(prefix)) else {
        return false;
    };
    name.len() <= 120
        && release.starts_with(|c: char| c.is_ascii_digit())
        && release
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".+~_-".contains(c))
}

/// `linux`, `linux-lts` and so on, but not the names of the other packages of a kernel.
fn is_arch_flavour(name: &str) -> bool {
    let Some(flavour) = name.strip_prefix("linux") else {
        return false;
    };
    name.len() <= 120
        && !flavour.starts_with("-image")
        && !flavour.starts_with("-headers")
        && !flavour.ends_with("-headers")
        && !flavour.ends_with('-')
        && flavour
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-._".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Request, InvalidRequest> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        Request::parse(&args)
    }

    #[test]
    fn accepts_changes_and_checks() {
        let request = parse(&["install", "linux-image-7.3.0-16-generic"]).unwrap();
        assert_eq!(request.mode, Mode::Execute);
        assert_eq!(request.action, Action::Install);

        let request = parse(&["check", "remove", "linux-image-unsigned-7.3.0-9-generic"]).unwrap();
        assert_eq!(request.mode, Mode::Check);
        assert_eq!(request.action, Action::Remove);
    }

    #[test]
    fn accepts_the_changes_of_the_default() {
        for action in ["set-default", "start-once"] {
            let request = parse(&[action, "linux-image-7.3.0-16-generic"]).unwrap();
            assert_eq!(
                request.to_string(),
                format!("{action} linux-image-7.3.0-16-generic")
            );
            assert!(parse(&[action]).is_err());
            assert!(parse(&[action, "gnulinux-advanced-1>gnulinux-2"]).is_err());
        }
        let request = parse(&["check", "always-newest"]).unwrap();
        assert_eq!(request.action, Action::AlwaysNewest);
        assert_eq!(request.to_string(), "always-newest");
        assert!(parse(&["always-newest", "linux-image-7.3.0-16-generic"]).is_err());
        let request = parse(&["update-menu"]).unwrap();
        assert_eq!(request.action, Action::UpdateMenu);
        assert!(parse(&["update-menu", "/boot/grub/grub.cfg"]).is_err());
    }

    #[test]
    fn accepts_real_package_names() {
        for name in [
            "linux-image-6.12.9+deb13-amd64",
            "linux-image-7.3.0-1005-azure-fde",
            "linux-image-6.19.0-061900rc1-generic",
            "linux-image-unsigned-7.3.0-9-generic",
            "kernel-core-7.3.11-300.fc45.x86_64",
            "kernel-debug-core-7.3.11-300.fc45.x86_64",
            "linux",
            "linux-zen",
            "linux-cachyos-rt-bore",
        ] {
            assert!(parse(&["remove", name]).is_ok(), "{name}");
        }
    }

    #[test]
    fn rejects_other_operations() {
        for action in ["purge", "upgrade", "Install", "", "--help", "check"] {
            assert!(parse(&[action, "linux-image-7.3.0-9-generic"]).is_err());
        }
    }

    #[test]
    fn reads_arguments_as_text() {
        let args = ["install", "linux-image-7.3.0-9-generic"].map(OsString::from);
        assert_eq!(
            arguments(args.into_iter()).unwrap(),
            ["install", "linux-image-7.3.0-9-generic"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_arguments_that_are_not_text() {
        use std::os::unix::ffi::OsStringExt;

        let args = [
            OsString::from("install"),
            OsString::from_vec(b"linux-image-\xff\xfe".to_vec()),
        ];
        assert!(arguments(args.into_iter()).is_err());
    }

    #[test]
    fn rejects_wrong_argument_counts() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["install"]).is_err());
        assert!(parse(&["check"]).is_err());
        assert!(parse(&["install", "linux-image-7.3.0-9-generic", "extra"]).is_err());
        assert!(parse(&["check", "check", "install", "linux-image-7.3.0-9-generic"]).is_err());
    }

    #[test]
    fn rejects_packages_that_are_not_kernel_images() {
        for name in [
            "bash",
            "linux-image-generic",
            "linux-image-",
            "linux-headers-7.3.0-9",
            "linux-image-unsigned-",
            "linux-image-7.3.0 -9",
            "linux-image-7.3.0-9;reboot",
            "linux-image-7.3.0-9$(id)",
            "linux-image-7.3.0-9\n",
            "linux-image-7.3.0-9/../x",
            "--purge",
            "-linux-image-7.3.0-9",
            "linux-image-7.3.0-9*",
            "linux-",
            "linux-zen-headers",
            "linux-zen linux",
            "linux-zen=7.3",
            "extra/linux-zen",
            "linux-zen;reboot",
            "../linux",
            "kernel-core",
            "kernel-core-",
            "kernel-7.3.11-300.fc45.x86_64",
            "kernel-modules-core-7.3.11-300.fc45.x86_64",
            "kernel-core-0:7.3.11-300.fc45.x86_64",
            "kernel-core-7.3.11-*",
            "kernel-core-7.3.11 --allowerasing",
        ] {
            assert!(parse(&["install", name]).is_err(), "{name:?}");
        }
        let long = format!("linux-image-7.{}", "0".repeat(200));
        assert!(parse(&["install", &long]).is_err());
    }
}
