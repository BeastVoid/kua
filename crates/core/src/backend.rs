//! Common interface of the package manager backends.

use std::error::Error;
use std::fmt;

use crate::KernelVersion;

/// A kernel provided by a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    pub package: String,
    pub version: KernelVersion,
}

/// What installing a kernel takes, as the package manager says, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallSize {
    /// To download, without what is already in the cache.
    pub download: u64,
    /// More space on disk once it is installed.
    pub installed: u64,
}

/// What installing a kernel would do, as the package manager says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub size: InstallSize,
    /// Installed packages that would be upgraded too, as the kernel needs a newer version.
    pub upgrades: Vec<String>,
}

/// Why a backend could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// A system command failed or could not be started.
    Command { program: String, message: String },
    /// The output of a command was not understood.
    Parse(String),
    /// The user stopped the command.
    Cancelled,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command { program, message } => write!(f, "{program} failed: {message}"),
            Self::Parse(text) => write!(f, "unexpected output: {text}"),
            Self::Cancelled => f.write_str("it was cancelled"),
        }
    }
}

impl Error for BackendError {}

/// Read access to the kernels of one package manager.
///
/// Implementations must not change the system.
pub trait Backend {
    /// Kernels present on the system.
    fn installed(&self) -> Result<Vec<Kernel>, BackendError>;

    /// Kernels offered by the configured repositories.
    fn available(&self) -> Result<Vec<Kernel>, BackendError>;

    /// The variant of `kernel`, such as `generic`. Empty if it has none.
    fn flavour(&self, kernel: &Kernel) -> String;

    /// Whether both are the same kernel, so that one is not offered when the other is
    /// installed. By version, as the installed package can be the unsigned build.
    fn is_same(&self, one: &Kernel, other: &Kernel) -> bool {
        one.version == other.version
    }

    /// Whether `kernel` is the one that `uname -r` reports as `release` when it runs.
    fn is_running(&self, kernel: &Kernel, release: &str) -> bool;

    /// What installing `kernel` would download and write, asked from the package
    /// manager without installing anything. `None` if it cannot tell, and an error if the
    /// installation would fail. It includes the packages that the running kernel, with
    /// `release`, has too.
    fn install_plan(
        &self,
        _kernel: &Kernel,
        _release: &str,
    ) -> Result<Option<InstallPlan>, BackendError> {
        Ok(None)
    }

    /// The packages of others that would be removed together with `kernel`, as they need
    /// it. Nothing is removed to find out.
    fn needed_by(&self, _kernel: &Kernel) -> Result<Vec<String>, BackendError> {
        Ok(Vec::new())
    }
}
