//! Common interface of the package manager backends.

use std::error::Error;
use std::fmt;

use crate::{Family, KernelVersion};

/// A kernel provided by a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    pub package: String,
    pub version: KernelVersion,
}

/// Why a backend could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// A system command failed or could not be started.
    Command { program: String, message: String },
    /// The output of a command was not understood.
    Parse(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command { program, message } => write!(f, "{program} failed: {message}"),
            Self::Parse(text) => write!(f, "unexpected output: {text}"),
        }
    }
}

impl Error for BackendError {}

/// Read access to the kernels of one package manager.
///
/// Implementations must not change the system.
pub trait Backend {
    fn family(&self) -> Family;

    /// Kernels present on the system.
    fn installed(&self) -> Result<Vec<Kernel>, BackendError>;

    /// Kernels offered by the configured repositories.
    fn available(&self) -> Result<Vec<Kernel>, BackendError>;

    /// The variant of `kernel`, such as `generic`. Empty if it has none.
    fn flavour(&self, kernel: &Kernel) -> String;

    /// Whether `kernel` is the one reported by `uname -r` as `release`.
    fn is_running(&self, kernel: &Kernel, release: &str) -> bool;
}
