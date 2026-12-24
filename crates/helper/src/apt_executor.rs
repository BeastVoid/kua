//! Makes the changes with `apt-get`.

use std::time::Duration;

use kua_backends::{AptChanger, SystemRunner};
use kua_core::protocol::Action;
use kua_core::Kernel;

use crate::service::Executor;

/// An installation downloads and builds an initramfs, and can wait for another `apt`.
/// Stopping `apt-get` in the middle can leave a package half installed, so this is only
/// a limit for a command that is stuck.
const TIMEOUT: Duration = Duration::from_secs(60 * 60);

pub struct AptExecutor {
    changer: AptChanger<SystemRunner>,
    /// The running kernel.
    release: String,
}

impl AptExecutor {
    pub fn new(release: &str) -> Self {
        let runner = SystemRunner::default().with_timeout(TIMEOUT);
        Self {
            changer: AptChanger::new(runner),
            release: release.to_string(),
        }
    }
}

impl Executor for AptExecutor {
    fn run(
        &self,
        action: Action,
        kernel: &Kernel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        match action {
            Action::Install => self.changer.install(kernel, &self.release, progress),
            Action::Remove => self.changer.remove(kernel, progress),
        }
    }
}
