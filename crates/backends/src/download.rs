//! The first step of an installation: only the download. It changes nothing in the system,
//! so it can fail, be cancelled or be stopped at any time. The installation then takes what
//! was downloaded, and must not be stopped.

use kua_core::BackendError;

use crate::CommandRunner;

/// Why nothing was downloaded. Nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// The user stopped it.
    Cancelled,
    /// The download did not work.
    Failed(String),
    /// Something before it did not work, so it did not start.
    NotStarted(String),
}

impl From<BackendError> for DownloadError {
    fn from(error: BackendError) -> Self {
        match error {
            BackendError::Cancelled => Self::Cancelled,
            error => Self::NotStarted(error.to_string()),
        }
    }
}

/// Runs a package manager that only downloads.
pub(crate) fn download(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[&str],
    progress: &mut dyn FnMut(&str),
) -> Result<(), DownloadError> {
    match runner.run_streaming(program, args, progress) {
        Ok(true) => Ok(()),
        Ok(false) => Err(DownloadError::Failed(format!(
            "{program} could not download the packages"
        ))),
        Err(BackendError::Cancelled) => Err(DownloadError::Cancelled),
        // It took too long, for example.
        Err(error) => Err(DownloadError::Failed(error.to_string())),
    }
}
