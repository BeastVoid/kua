//! Running system commands, replaceable in tests.

use std::io::{ErrorKind, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use kua_core::BackendError;

/// How long a command may run, unless the runner is configured otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// How much a command may print on each of its outputs.
pub const DEFAULT_MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// How often a running command is checked.
const POLL: Duration = Duration::from_millis(10);
/// How long the outputs must be quiet after a command ended, if something it started
/// still holds them open.
const GRACE: Duration = Duration::from_millis(500);
/// How long a command that is stopped has to clean up. It gets the signal of Ctrl+C, the one
/// that makes `pacman` delete the file that locks its database. That file would block every
/// change after it.
#[cfg(unix)]
const CLEAN_UP: Duration = Duration::from_secs(5);

/// Result of a finished command.
#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError>;

    /// Runs a command also if the user cancelled, to clean up after the one that was stopped.
    fn run_anyway(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
        self.run(program, args)
    }

    /// Runs a command that takes long, such as an installation, and hands each line it
    /// prints to `on_line` as soon as it is printed. Returns whether it succeeded.
    ///
    /// By default the lines come after the command ended, which is enough for tests.
    fn run_streaming(
        &self,
        program: &str,
        args: &[&str],
        on_line: &mut dyn FnMut(&str),
    ) -> Result<bool, BackendError> {
        let output = self.run(program, args)?;
        for line in output.stdout.lines().chain(output.stderr.lines()) {
            on_line(line);
        }
        Ok(output.success)
    }
}

/// A line longer than this is passed on in pieces, so that output without line breaks
/// cannot fill the memory.
const MAX_LINE: usize = 16 * 1024;

/// Runs commands on the real system.
///
/// A command that takes too long, or prints too much, is killed and reported as an
/// error, so a stuck package manager cannot hang the app or hold the helper's lock.
#[derive(Debug, Clone, Copy)]
pub struct SystemRunner {
    timeout: Duration,
    max_output: usize,
    /// Stops the command when it becomes true.
    cancel: Option<&'static AtomicBool>,
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            max_output: DEFAULT_MAX_OUTPUT,
            cancel: None,
        }
    }
}

impl SystemRunner {
    /// Changes how long a command may run.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Changes how many bytes a command may print on each of its outputs.
    pub fn with_max_output(mut self, max_output: usize) -> Self {
        self.max_output = max_output;
        self
    }

    /// Lets the user stop commands, so only for those that change nothing.
    pub fn with_cancel(mut self, cancel: &'static AtomicBool) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
    }
}

/// Which of its outputs a command wrote to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pipe {
    Out,
    Err,
}

/// Gets what a command prints. An error stops the command.
type OnOutput<'a> = dyn FnMut(Pipe, &[u8]) -> Result<(), String> + 'a;

impl SystemRunner {
    /// Runs a command and hands over what it prints, in pieces, as it prints it. An error
    /// from `on_output` stops the command. Returns whether it succeeded.
    fn supervise(
        &self,
        program: &str,
        args: &[&str],
        on_output: &mut OnOutput,
    ) -> Result<bool, BackendError> {
        let fail = |message: String| BackendError::Command {
            program: program.to_string(),
            message,
        };

        if self.is_cancelled() {
            return Err(BackendError::Cancelled);
        }
        let mut command = Command::new(program);
        command
            .args(args)
            // The output is parsed, so it must not be translated.
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own group, so that `stop` reaches the processes it starts too.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().map_err(|error| fail(error.to_string()))?;
        let deadline = Instant::now() + self.timeout;

        // Both outputs are read while the command runs, so that a full pipe cannot block
        // it. They share one channel, which closes when both outputs are closed.
        let (sender, pieces) = mpsc::sync_channel(16);
        if let Some(stdout) = child.stdout.take() {
            read_in_background(stdout, Pipe::Out, sender.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            read_in_background(stderr, Pipe::Err, sender);
        }

        let mut status = None;
        let mut closed = false;
        let mut last_output = Instant::now();
        loop {
            match pieces.recv_timeout(POLL) {
                Ok((pipe, bytes)) => {
                    last_output = Instant::now();
                    if let Err(message) = on_output(pipe, &bytes) {
                        if status.is_none() {
                            stop(&mut child);
                        }
                        return Err(fail(message));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    closed = true;
                    thread::sleep(POLL);
                }
            }

            if status.is_none() {
                match child.try_wait() {
                    Ok(None) => {}
                    Ok(ended) => {
                        status = ended;
                        last_output = Instant::now();
                    }
                    Err(error) => {
                        stop(&mut child);
                        return Err(fail(error.to_string()));
                    }
                }
            }
            // Also if it just ended well, as the user was told that nothing changes.
            if self.is_cancelled() {
                if status.is_none() {
                    stop(&mut child);
                }
                return Err(BackendError::Cancelled);
            }
            let late = Instant::now() >= deadline;
            match status {
                // The exit of the command counts, not the end of its output: a process it
                // left in the background can hold the outputs open for as long as it runs.
                Some(status) if closed || late || last_output.elapsed() >= GRACE => {
                    return Ok(status.success());
                }
                None if late => {
                    stop(&mut child);
                    return Err(fail(format!("timed out after {}", describe(self.timeout))));
                }
                _ => {}
            }
        }
    }
}

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let success = self.supervise(program, args, &mut |pipe, bytes| {
            let output = match pipe {
                Pipe::Out => &mut stdout,
                Pipe::Err => &mut stderr,
            };
            if output.len() + bytes.len() > self.max_output {
                return Err(format!("printed more than {} bytes", self.max_output));
            }
            output.extend_from_slice(bytes);
            Ok(())
        })?;
        Ok(CommandOutput {
            success,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    fn run_anyway(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
        let runner = Self {
            cancel: None,
            ..*self
        };
        runner.run(program, args)
    }

    /// The timeout counts for the whole command, so it should be long for installations.
    /// What the command prints is passed on, not kept, so there is no limit on it.
    fn run_streaming(
        &self,
        program: &str,
        args: &[&str],
        on_line: &mut dyn FnMut(&str),
    ) -> Result<bool, BackendError> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let result = self.supervise(program, args, &mut |pipe, bytes| {
            let line = match pipe {
                Pipe::Out => &mut out,
                Pipe::Err => &mut err,
            };
            for &byte in bytes {
                // Progress bars use a carriage return to draw over themselves.
                let ends = byte == b'\n' || byte == b'\r';
                if !ends {
                    line.push(byte);
                }
                if ends && !line.is_empty() || line.len() >= MAX_LINE {
                    on_line(&String::from_utf8_lossy(line));
                    line.clear();
                }
            }
            Ok(())
        });
        // Last lines without a line break.
        for line in [out, err].iter().filter(|line| !line.is_empty()) {
            on_line(&String::from_utf8_lossy(line));
        }
        result
    }
}

/// Reads `pipe` on its own thread and sends what it reads, until the pipe is closed or
/// nobody listens any more.
fn read_in_background(
    mut pipe: impl Read + Send + 'static,
    name: Pipe,
    sender: SyncSender<(Pipe, Vec<u8>)>,
) {
    thread::spawn(move || {
        let mut chunk = [0_u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    if sender.send((name, chunk[..count].to_vec())).is_err() {
                        break;
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
}

/// Asks the command and the processes it started to end, kills them if they do not, and
/// collects its exit status, so that no zombie is left. Only for a command whose status was
/// not collected yet, as its id can belong to another process afterwards.
fn stop(child: &mut Child) {
    // These fail if the command already ended, which is the wanted state anyway.
    #[cfg(unix)]
    {
        use rustix::process::{kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions};

        let pid = Pid::from_child(child);
        let _ = kill_process_group(pid, Signal::INT);
        // Looks without collecting the status, so that the id stays taken.
        let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let deadline = Instant::now() + CLEAN_UP;
        while matches!(waitid(WaitId::Pid(pid), look), Ok(None)) && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        let _ = kill_process_group(pid, Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `60s` or `250ms`.
fn describe(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        format!("{}s", duration.as_secs())
    } else {
        format!("{}ms", duration.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_message(result: Result<CommandOutput, BackendError>) -> String {
        match result {
            Err(BackendError::Command { message, .. }) => message,
            other => panic!("expected a command error, got {other:?}"),
        }
    }

    #[test]
    fn has_sensible_defaults() {
        let runner = SystemRunner::default();
        assert_eq!(runner.timeout, Duration::from_secs(60));
        assert_eq!(runner.max_output, 8 * 1024 * 1024);

        let runner = runner
            .with_timeout(Duration::from_secs(5))
            .with_max_output(100);
        assert_eq!(
            (runner.timeout, runner.max_output),
            (Duration::from_secs(5), 100)
        );
    }

    #[test]
    fn describes_durations() {
        assert_eq!(describe(Duration::from_secs(60)), "60s");
        assert_eq!(describe(Duration::from_millis(250)), "250ms");
        assert_eq!(describe(Duration::from_millis(1500)), "1500ms");
    }

    #[test]
    fn a_missing_program_is_an_error() {
        let result = SystemRunner::default().run("/nonexistent/kua-test-program", &[]);
        assert!(!error_message(result).is_empty());
    }

    /// The tests below start real processes.
    #[cfg(unix)]
    mod processes {
        use std::fs;
        use std::path::Path;

        use super::*;

        fn shell(runner: &SystemRunner, script: &str) -> Result<CommandOutput, BackendError> {
            runner.run("/bin/sh", &["-c", script])
        }

        fn seconds_since(start: Instant) -> f64 {
            start.elapsed().as_secs_f64()
        }

        #[test]
        fn returns_the_output_of_a_command() {
            let output = SystemRunner::default()
                .run("/bin/echo", &["hello"])
                .unwrap();
            assert!(output.success);
            assert_eq!(output.stdout, "hello\n");
            assert_eq!(output.stderr, "");
        }

        #[test]
        fn returns_a_failed_command_with_its_error_output() {
            let output = shell(&SystemRunner::default(), "echo oops >&2; exit 3").unwrap();
            assert!(!output.success);
            assert_eq!(output.stdout, "");
            assert_eq!(output.stderr, "oops\n");
        }

        #[test]
        fn a_command_cannot_read_the_input_of_the_app() {
            // `cat` ends at once if its input is closed, instead of waiting.
            let runner = SystemRunner::default().with_timeout(Duration::from_secs(20));
            let start = Instant::now();
            let output = runner.run("/bin/cat", &[]).unwrap();
            assert!(output.success && output.stdout.is_empty());
            assert!(seconds_since(start) < 10.0);
        }

        #[test]
        fn stops_a_command_that_takes_too_long() {
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(200));
            let start = Instant::now();
            let result = runner.run("/bin/sleep", &["30"]);
            assert_eq!(error_message(result), "timed out after 200ms");
            // The command would take 30 seconds.
            assert!(
                seconds_since(start) < 10.0,
                "took {}s",
                seconds_since(start)
            );
        }

        #[test]
        fn a_command_can_clean_up_before_it_is_stopped() {
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(1000));
            let script = "trap 'echo cleaned; exit' INT; echo ready; while :; do sleep 0.1; done";
            let file = std::env::temp_dir().join(format!("kua-clean-{}", std::process::id()));
            let script = script.replace("echo cleaned", &format!("echo ok > {}", file.display()));
            assert!(shell(&runner, &script).is_err());
            let text = fs::read_to_string(&file);
            let _ = fs::remove_file(&file);
            assert_eq!(text.unwrap(), "ok\n");
        }

        #[test]
        fn a_command_that_does_not_want_to_end_is_killed() {
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(500));
            let start = Instant::now();
            assert!(shell(&runner, "trap '' INT; while :; do sleep 0.1; done").is_err());
            assert!(seconds_since(start) >= CLEAN_UP.as_secs_f64());
            assert!(seconds_since(start) < 20.0);
        }

        #[test]
        fn a_command_can_be_cancelled() {
            static CANCEL: AtomicBool = AtomicBool::new(false);
            let runner = SystemRunner::default().with_cancel(&CANCEL);
            assert!(shell(&runner, "true").is_ok());
            let start = Instant::now();
            let result = runner.run_streaming("/bin/sh", &["-c", "echo go; sleep 30"], &mut |_| {
                CANCEL.store(true, Ordering::Relaxed)
            });
            assert_eq!(result, Err(BackendError::Cancelled));
            assert!(seconds_since(start) < 10.0);
            // The next one does not even start.
            let file = std::env::temp_dir().join(format!("kua-cancel-{}", std::process::id()));
            let result = shell(&runner, &format!("touch {}", file.display()));
            assert!(matches!(result, Err(BackendError::Cancelled)));
            assert!(!file.exists());
        }

        #[test]
        fn does_not_wait_for_a_process_that_keeps_the_output_open() {
            // The shell ends at once, but the `sleep` it started holds the pipes.
            let runner = SystemRunner::default();
            let start = Instant::now();
            let output = shell(&runner, "sleep 20 & echo started").unwrap();
            assert!(output.success);
            assert_eq!(output.stdout, "started\n");
            // The same for a command that is streamed, and its exit status counts.
            let (result, lines) = stream(&runner, "sleep 20 & echo started; exit 3");
            assert_eq!(result, Ok(false));
            assert_eq!(texts(&lines), ["started"]);
            assert!(
                seconds_since(start) < 10.0,
                "took {}s",
                seconds_since(start)
            );
        }

        #[test]
        fn stops_what_the_command_started_too() {
            // As `apt-get` does with `dpkg`: the shell waits for another process.
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(1000));
            let (result, lines) = stream(&runner, "sleep 30 & echo $!; wait");
            assert!(result.is_err());
            let process = Path::new("/proc").join(&lines[0].1);
            // Whoever adopts the process may need a moment to clear it, so a zombie is fine.
            let start = Instant::now();
            while fs::read_to_string(process.join("stat")).is_ok_and(|s| !s.contains(") Z")) {
                assert!(seconds_since(start) < 5.0, "it still runs");
                thread::sleep(POLL);
            }
        }

        #[test]
        fn a_stopped_command_leaves_no_zombie() {
            let pid_file =
                std::env::temp_dir().join(format!("kua-runner-{}.pid", std::process::id()));
            // `exec` makes the shell the `sleep` itself, so the pid is the one that was killed.
            let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(1000));
            assert!(shell(&runner, &script).is_err());

            let pid = fs::read_to_string(&pid_file).unwrap();
            let _ = fs::remove_file(&pid_file);
            let pid = pid.trim();
            assert!(!pid.is_empty());
            // A zombie would still have an entry.
            assert!(
                !Path::new("/proc").join(pid).exists(),
                "process {pid} is still there"
            );
        }

        #[test]
        fn stops_a_command_that_prints_without_end() {
            let runner = SystemRunner::default()
                .with_timeout(Duration::from_secs(30))
                .with_max_output(10_000);
            let start = Instant::now();
            let result = shell(
                &runner,
                "while :; do echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa; done",
            );
            assert_eq!(error_message(result), "printed more than 10000 bytes");
            // The limit applies, not the timeout.
            assert!(
                seconds_since(start) < 15.0,
                "took {}s",
                seconds_since(start)
            );
        }

        #[test]
        fn the_limit_applies_to_the_error_output_too() {
            let runner = SystemRunner::default().with_max_output(1000);
            let result = shell(&runner, "head -c 50000 /dev/zero | tr '\\0' a >&2");
            assert!(error_message(result).starts_with("printed more than"));
        }

        #[test]
        fn returns_all_of_a_large_output_below_the_limit() {
            let script = "head -c 1000000 /dev/zero | tr '\\0' a";
            let output = shell(&SystemRunner::default(), script).unwrap();
            assert!(output.success);
            assert_eq!(output.stdout.len(), 1_000_000);
        }

        /// The lines the command printed, and whether it succeeded.
        fn stream(
            runner: &SystemRunner,
            script: &str,
        ) -> (Result<bool, BackendError>, Vec<(f64, String)>) {
            let start = Instant::now();
            let mut lines = Vec::new();
            let result = runner.run_streaming("/bin/sh", &["-c", script], &mut |line| {
                lines.push((seconds_since(start), line.to_string()));
            });
            (result, lines)
        }

        fn texts(lines: &[(f64, String)]) -> Vec<&str> {
            lines.iter().map(|(_, text)| text.as_str()).collect()
        }

        #[test]
        fn streams_the_lines_while_the_command_runs() {
            let (result, lines) =
                stream(&SystemRunner::default(), "echo first; sleep 1; echo second");
            assert_eq!(result, Ok(true));
            assert_eq!(texts(&lines), ["first", "second"]);
            // The first line arrived long before the command ended.
            assert!(lines[1].0 - lines[0].0 > 0.5, "{lines:?}");
        }

        #[test]
        fn streams_the_error_output_and_the_exit_status() {
            let (result, lines) =
                stream(&SystemRunner::default(), "echo out; echo err >&2; exit 3");
            assert_eq!(result, Ok(false));
            let mut texts = texts(&lines);
            texts.sort();
            assert_eq!(texts, ["err", "out"]);
        }

        #[test]
        fn a_progress_bar_is_one_line_for_each_step() {
            let script = "printf 'Progress: [ 10%%]\\rProgress: [ 50%%]\\rProgress: [100%%]\\n'";
            let (_, lines) = stream(&SystemRunner::default(), script);
            assert_eq!(
                texts(&lines),
                ["Progress: [ 10%]", "Progress: [ 50%]", "Progress: [100%]"]
            );
        }

        #[test]
        fn passes_on_output_without_line_breaks_in_pieces() {
            let script = "head -c 40000 /dev/zero | tr '\\0' a";
            let (result, lines) = stream(&SystemRunner::default(), script);
            assert_eq!(result, Ok(true));
            assert!(lines.iter().all(|(_, text)| text.len() <= MAX_LINE));
            assert_eq!(
                lines.iter().map(|(_, text)| text.len()).sum::<usize>(),
                40_000
            );
        }

        #[test]
        fn a_streamed_command_that_takes_too_long_is_stopped() {
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(300));
            let start = Instant::now();
            let (result, lines) = stream(&runner, "echo started; sleep 30");
            assert_eq!(
                error_message(result.map(|_| CommandOutput::default())),
                "timed out after 300ms"
            );
            // What it printed before is not lost.
            assert_eq!(texts(&lines), ["started"]);
            assert!(seconds_since(start) < 10.0);
        }

        #[test]
        fn a_missing_program_cannot_be_streamed() {
            let result =
                SystemRunner::default().run_streaming("/nonexistent/kua", &[], &mut |_| {});
            assert!(result.is_err());
        }

        #[test]
        fn a_full_error_pipe_does_not_block_the_command() {
            // More than a pipe holds, on the error output first, then the normal one.
            let script = "head -c 300000 /dev/zero | tr '\\0' b >&2; echo out";
            let output = shell(&SystemRunner::default(), script).unwrap();
            assert_eq!(output.stdout, "out\n");
            assert_eq!(output.stderr.len(), 300_000);
        }
    }
}
