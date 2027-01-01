//! How the app talks to `kua-helper`.
//!
//! Three rules keep a changed or fake program from getting the user's password or root:
//! the programs are started by their absolute path, never found through `PATH`; only
//! what the helper prints on its standard output is read, and it is only shown, as the
//! result is decided by the exit code.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

use kua_core::protocol::{exit, Action, Message, CANCEL};

/// Asks the user for a password and starts the helper as root.
pub const PKEXEC: &str = "/usr/bin/pkexec";
/// Where `contrib/install-helper.sh` puts the helper. It must belong to root.
pub const HELPER: &str = "/usr/libexec/kua/kua-helper";

/// What `pkexec` returns when the user closes the password window.
const PKEXEC_DISMISSED: i32 = 126;
/// What `pkexec` returns when the user is not allowed, or the password was wrong.
const PKEXEC_NOT_AUTHORIZED: i32 = 127;

/// How a request to the helper ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The check passed, or the change was made.
    Done,
    /// The safety checks blocked it. The reasons were sent as messages.
    Refused,
    /// The user closed the password window.
    Cancelled,
    /// The user was not allowed to make changes.
    NotAuthorized,
    /// Another change is running.
    Busy,
    /// `pkexec` or the helper is not installed.
    Missing,
    /// The user cancelled the check or the download. Nothing was changed.
    DownloadCancelled,
    /// The download failed, for this reason. Nothing was changed.
    DownloadFailed(String),
    /// It did not work, for this reason.
    Failed(String),
}

/// Cancels a check, or the download of a change, that runs in another thread.
#[derive(Debug, Clone, Default)]
pub struct Canceller(Arc<Mutex<Option<ChildStdin>>>);

impl Canceller {
    /// Does nothing if nothing is running. The helper ignores it once it installs.
    pub fn cancel(&self) {
        if let Some(input) = self.input().as_mut() {
            // It fails if the helper just ended, and then there is nothing to cancel.
            let _ = writeln!(input, "{CANCEL}");
        }
    }

    fn input(&self) -> std::sync::MutexGuard<'_, Option<ChildStdin>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

#[derive(Debug, Clone)]
pub struct HelperClient {
    pkexec: PathBuf,
    helper: PathBuf,
}

impl Default for HelperClient {
    fn default() -> Self {
        Self::with_programs(Path::new(PKEXEC), Path::new(HELPER))
    }
}

impl HelperClient {
    /// For tests, with other programs than the real ones.
    pub fn with_programs(pkexec: &Path, helper: &Path) -> Self {
        Self {
            pkexec: pkexec.to_path_buf(),
            helper: helper.to_path_buf(),
        }
    }

    /// Asks what the safety checks say, without changing anything. Needs no password.
    /// `canceller` stops it.
    pub fn check(
        &self,
        action: Action,
        package: &str,
        canceller: &Canceller,
        on_message: &mut dyn FnMut(&Message),
    ) -> Outcome {
        let mut command = Command::new(&self.helper);
        command.arg("check").args(request(action, package));
        run(command, canceller, on_message)
    }

    /// Makes the change. The user is asked for a password, and the helper tells how it
    /// goes in `on_message`. It can take minutes, so call it from a thread. `canceller` stops
    /// the download.
    pub fn execute(
        &self,
        action: Action,
        package: &str,
        canceller: &Canceller,
        on_message: &mut dyn FnMut(&Message),
    ) -> Outcome {
        let mut command = Command::new(&self.pkexec);
        command.arg(&self.helper).args(request(action, package));
        run(command, canceller, on_message)
    }
}

/// The arguments of a request. An operation that takes no package gets none.
fn request(action: Action, package: &str) -> Vec<String> {
    let mut args = vec![action.to_string()];
    if action.takes_package() {
        args.push(package.to_string());
    }
    args
}

fn run(
    mut command: Command,
    canceller: &Canceller,
    on_message: &mut dyn FnMut(&Message),
) -> Outcome {
    let started = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // The error output is for people at a terminal, and could be anything.
        .stderr(Stdio::null())
        .spawn();
    let mut child = match started {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return Outcome::Missing,
        Err(error) => return Outcome::Failed(format!("could not start the helper: {error}")),
    };

    *canceller.input() = child.stdin.take();

    let mut reason = None;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            // A line that is not a message is ignored.
            let Ok(message) = line.parse::<Message>() else {
                continue;
            };
            if let Message::Failed(text) = &message {
                reason = Some(text.clone());
            }
            on_message(&message);
        }
    }
    canceller.input().take();
    let status = match child.wait() {
        Ok(status) => status,
        Err(error) => return Outcome::Failed(error.to_string()),
    };

    match status.code() {
        Some(exit::OK) => Outcome::Done,
        Some(exit::REFUSED) => Outcome::Refused,
        Some(exit::BUSY) => Outcome::Busy,
        Some(exit::CANCELLED) => Outcome::DownloadCancelled,
        Some(exit::DOWNLOAD_FAILED) => Outcome::DownloadFailed(reason.unwrap_or_default()),
        Some(PKEXEC_DISMISSED) => Outcome::Cancelled,
        Some(PKEXEC_NOT_AUTHORIZED) => Outcome::NotAuthorized,
        Some(code) => {
            Outcome::Failed(reason.unwrap_or_else(|| format!("the helper ended with code {code}")))
        }
        None => Outcome::Failed("the helper was stopped".to_string()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use kua_core::{Mount, Problem};

    use super::*;

    /// A folder with fake programs, removed afterwards.
    struct Fakes(PathBuf);

    impl Fakes {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kua-client-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn program(&self, name: &str, script: &str) -> PathBuf {
            let path = self.0.join(name);
            // Another process writes the file. If this one did, a test that starts a program
            // at the same moment could keep it open, and running it fails: "Text file busy".
            let written = Command::new("/bin/sh")
                .args([
                    "-c",
                    r##"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod 755 "$1""##,
                ])
                .arg("sh")
                .arg(&path)
                .arg(script)
                .status()
                .unwrap();
            assert!(written.success());
            path
        }
    }

    impl Drop for Fakes {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A client whose helper prints `output` and ends with `code`, and whose `pkexec`
    /// just runs what it is given, like a successful login.
    fn client(fakes: &Fakes, output: &str, code: i32) -> HelperClient {
        let helper = fakes.program("helper", &format!("printf '%s\\n' '{output}'\nexit {code}"));
        let pkexec = fakes.program("pkexec", "exec \"$@\"");
        HelperClient::with_programs(&pkexec, &helper)
    }

    fn collect(client: &HelperClient, execute: bool) -> (Outcome, Vec<Message>) {
        let mut messages = Vec::new();
        let mut on_message = |message: &Message| messages.push(message.clone());
        let outcome = if execute {
            client.execute(
                Action::Install,
                "linux-image-7.3.0-11-generic",
                &Canceller::default(),
                &mut on_message,
            )
        } else {
            client.check(
                Action::Install,
                "linux-image-7.3.0-11-generic",
                &Canceller::default(),
                &mut on_message,
            )
        };
        (outcome, messages)
    }

    #[test]
    fn a_change_that_works_reports_its_messages() {
        let fakes = Fakes::new("done");
        let output = "size 190000000 308000000\nwarn other-flavour\nlog Setting up ...\nresult ok";
        let (outcome, messages) = collect(&client(&fakes, output, 0), true);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(
            messages,
            [
                Message::Size {
                    download: 190_000_000,
                    installed: 308_000_000
                },
                Message::Warn(Problem::OtherFlavour),
                Message::Log("Setting up ...".to_string()),
                Message::Done,
            ]
        );
    }

    #[test]
    fn a_refused_change_reports_why() {
        let fakes = Fakes::new("refused");
        let output = "block low-space boot 1 2\nresult refused";
        let (outcome, messages) = collect(&client(&fakes, output, exit::REFUSED), true);
        assert_eq!(outcome, Outcome::Refused);
        assert_eq!(
            messages[0],
            Message::Block(Problem::LowSpace {
                mount: Mount::Boot,
                free: 1,
                needed: 2
            })
        );
    }

    #[test]
    fn exit_codes_decide_the_outcome() {
        let fakes = Fakes::new("codes");
        let failed = |code| collect(&client(&fakes, "result failed it broke", code), true).0;
        let broke = Outcome::Failed("it broke".to_string());
        assert_eq!(failed(exit::FAILED), broke);
        assert_eq!(failed(exit::BAD_REQUEST), broke);
        assert_eq!(failed(exit::UNSUPPORTED), broke);
        assert_eq!(failed(exit::NOT_ROOT), broke);
        assert_eq!(failed(exit::BUSY), Outcome::Busy);
        assert_eq!(failed(exit::CANCELLED), Outcome::DownloadCancelled);
        let no_download = Outcome::DownloadFailed("it broke".to_string());
        assert_eq!(failed(exit::DOWNLOAD_FAILED), no_download);
        assert_eq!(failed(PKEXEC_DISMISSED), Outcome::Cancelled);
        assert_eq!(failed(PKEXEC_NOT_AUTHORIZED), Outcome::NotAuthorized);
    }

    #[test]
    fn a_download_can_be_cancelled() {
        let fakes = Fakes::new("cancel");
        // It waits for a line, and only the right one gives this code.
        let script = "echo downloading; read line; [ \"$line\" = cancel ] && exit 7; exit 1";
        let helper = fakes.program("helper", script);
        let pkexec = fakes.program("pkexec", "exec \"$@\"");
        let client = HelperClient::with_programs(&pkexec, &helper);
        let canceller = Canceller::default();
        // Nothing runs yet.
        canceller.cancel();
        let outcome = client.execute(Action::Install, "linux-image-x", &canceller, &mut |m| {
            assert_eq!(*m, Message::Downloading);
            canceller.cancel();
        });
        assert_eq!(outcome, Outcome::DownloadCancelled);
        canceller.cancel();
    }

    #[test]
    fn what_the_helper_prints_does_not_decide_the_result() {
        // It says ok, but the exit code says it failed: the code counts.
        let fakes = Fakes::new("liar");
        let (outcome, _) = collect(&client(&fakes, "result ok", exit::FAILED), true);
        assert!(matches!(outcome, Outcome::Failed(_)));
        // And the other way round.
        let (outcome, _) = collect(&client(&fakes, "result failed no", exit::OK), true);
        assert_eq!(outcome, Outcome::Done);
    }

    #[test]
    fn lines_that_are_not_messages_are_ignored() {
        let fakes = Fakes::new("noise");
        let output = "hello\nrm -rf /\nblock nonsense\nresult ok";
        let (outcome, messages) = collect(&client(&fakes, output, 0), true);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(messages, [Message::Done]);
    }

    #[test]
    fn a_failure_without_a_message_still_has_a_reason() {
        let fakes = Fakes::new("silent");
        let (outcome, _) = collect(&client(&fakes, "", 9), true);
        assert_eq!(
            outcome,
            Outcome::Failed("the helper ended with code 9".to_string())
        );
    }

    #[test]
    fn a_check_does_not_use_pkexec() {
        let fakes = Fakes::new("check");
        let helper = fakes.program("helper", "echo 'result ok'");
        // A `pkexec` that fails: a check must not need it.
        let pkexec = fakes.program("pkexec", "exit 127");
        let client = HelperClient::with_programs(&pkexec, &helper);
        assert_eq!(collect(&client, false).0, Outcome::Done);
        assert_eq!(collect(&client, true).0, Outcome::NotAuthorized);
    }

    #[test]
    fn passes_the_request_as_separate_arguments() {
        // The helper prints what it got, one argument for each line.
        let fakes = Fakes::new("args");
        let helper = fakes.program("helper", "for a in \"$@\"; do echo \"log $a\"; done");
        let pkexec = fakes.program("pkexec", "exec \"$@\"");
        let client = HelperClient::with_programs(&pkexec, &helper);
        let mut messages = Vec::new();
        client.execute(
            Action::Remove,
            "linux-image-x; rm -rf /",
            &Canceller::default(),
            &mut |m| messages.push(m.to_string()),
        );
        assert_eq!(messages, ["log remove", "log linux-image-x; rm -rf /"]);

        messages.clear();
        let nobody = Canceller::default();
        client.check(Action::Install, "linux-image-y", &nobody, &mut |m| {
            messages.push(m.to_string())
        });
        assert_eq!(messages, ["log check", "log install", "log linux-image-y"]);

        messages.clear();
        client.execute(Action::AlwaysNewest, "", &Canceller::default(), &mut |m| {
            messages.push(m.to_string())
        });
        assert_eq!(messages, ["log always-newest"]);
    }

    #[test]
    fn a_missing_helper_is_reported_not_a_crash() {
        let client = HelperClient::with_programs(
            Path::new("/nonexistent/pkexec"),
            Path::new("/nonexistent/helper"),
        );
        for execute in [false, true] {
            let (outcome, messages) = collect(&client, execute);
            assert_eq!(outcome, Outcome::Missing);
            assert!(messages.is_empty());
        }
    }

    #[test]
    fn the_real_programs_are_given_by_absolute_path() {
        let client = HelperClient::default();
        assert!(client.pkexec.is_absolute() && client.helper.is_absolute());
        assert_eq!(client.pkexec, Path::new("/usr/bin/pkexec"));
        assert_eq!(client.helper, Path::new("/usr/libexec/kua/kua-helper"));
    }
}
