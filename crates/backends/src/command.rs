//! Running system commands, replaceable in tests.

use std::io::{ErrorKind, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use kua_core::BackendError;

/// How long a command may run, unless the runner is configured otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// How much a command may print on each of its outputs.
pub const DEFAULT_MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// How often a running command is checked.
const POLL: Duration = Duration::from_millis(10);

/// Result of a finished command.
#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError>;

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
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            max_output: DEFAULT_MAX_OUTPUT,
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
}

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
        let fail = |message: String| BackendError::Command {
            program: program.to_string(),
            message,
        };
        let timed_out = || fail(format!("timed out after {}", describe(self.timeout)));

        let mut child = Command::new(program)
            .args(args)
            // The output is parsed, so it must not be translated.
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| fail(error.to_string()))?;
        let deadline = Instant::now() + self.timeout;

        // Both outputs are read while the command runs, so that a full pipe cannot block it.
        let too_much = Arc::new(AtomicBool::new(false));
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            stop(&mut child);
            return Err(fail("could not read the output".to_string()));
        };
        let stdout = read_in_background(stdout, self.max_output, &too_much);
        let stderr = read_in_background(stderr, self.max_output, &too_much);
        let too_much_error = || {
            let limit = self.max_output;
            fail(format!("printed more than {limit} bytes"))
        };

        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    stop(&mut child);
                    return Err(fail(error.to_string()));
                }
            }
            if too_much.load(Ordering::SeqCst) {
                stop(&mut child);
                return Err(too_much_error());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                stop(&mut child);
                return Err(timed_out());
            }
            thread::sleep(POLL.min(remaining));
        };

        // The command is done, but a process it started may still hold the outputs open.
        // The readers are not waited for beyond the deadline, and end by themselves.
        let collect = |receiver: Receiver<Vec<u8>>| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(remaining) {
                Ok(bytes) => Ok(bytes),
                Err(RecvTimeoutError::Timeout) => Err(timed_out()),
                Err(RecvTimeoutError::Disconnected) => {
                    Err(fail("could not read the output".to_string()))
                }
            }
        };
        let (stdout, stderr) = (collect(stdout)?, collect(stderr)?);
        if too_much.load(Ordering::SeqCst) {
            return Err(too_much_error());
        }

        Ok(CommandOutput {
            success: status.success(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    /// The timeout counts for the whole command, so it should be long for installations.
    /// What the command prints is passed on, not kept, so there is no limit on it.
    fn run_streaming(
        &self,
        program: &str,
        args: &[&str],
        on_line: &mut dyn FnMut(&str),
    ) -> Result<bool, BackendError> {
        let fail = |message: String| BackendError::Command {
            program: program.to_string(),
            message,
        };
        let timed_out = || fail(format!("timed out after {}", describe(self.timeout)));

        let mut child = Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| fail(error.to_string()))?;
        let deadline = Instant::now() + self.timeout;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            stop(&mut child);
            return Err(fail("could not read the output".to_string()));
        };

        // Both outputs end up in one channel, which closes when both pipes are closed.
        let (sender, lines) = mpsc::channel();
        read_lines_in_background(stdout, sender.clone());
        read_lines_in_background(stderr, sender);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match lines.recv_timeout(remaining) {
                Ok(line) => on_line(&line),
                Err(RecvTimeoutError::Timeout) => {
                    stop(&mut child);
                    return Err(timed_out());
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        // The outputs are closed, so the command is ending.
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status.success()),
                Ok(None) => {}
                Err(error) => {
                    stop(&mut child);
                    return Err(fail(error.to_string()));
                }
            }
            if Instant::now() >= deadline {
                stop(&mut child);
                return Err(timed_out());
            }
            thread::sleep(POLL);
        }
    }
}

/// Reads `pipe` on its own thread and sends each line. A carriage return also ends a
/// line, as progress bars use it to draw over themselves.
fn read_lines_in_background(mut pipe: impl Read + Send + 'static, sender: Sender<String>) {
    thread::spawn(move || {
        let send = |line: &mut Vec<u8>| {
            let text = String::from_utf8_lossy(line).into_owned();
            line.clear();
            // The receiver is gone if the command was stopped.
            sender.send(text).is_ok()
        };
        let mut line = Vec::new();
        let mut chunk = [0_u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    for &byte in &chunk[..count] {
                        let ends = byte == b'\n' || byte == b'\r';
                        if !ends {
                            line.push(byte);
                        }
                        if (ends && !line.is_empty() || line.len() >= MAX_LINE) && !send(&mut line)
                        {
                            return;
                        }
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if !line.is_empty() {
            send(&mut line);
        }
    });
}

/// Kills the command and collects its exit status, so that no zombie is left.
fn stop(child: &mut Child) {
    // Both fail if the command already ended, which is the wanted state anyway.
    let _ = child.kill();
    let _ = child.wait();
}

/// Reads `pipe` to the end on its own thread, and sends what was read.
///
/// Stops and sets `too_much` as soon as more than `max` bytes are read.
fn read_in_background(
    mut pipe: impl Read + Send + 'static,
    max: usize,
    too_much: &Arc<AtomicBool>,
) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    let too_much = Arc::clone(too_much);
    thread::spawn(move || {
        let mut data = Vec::new();
        let mut chunk = [0_u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) if data.len() + count > max => {
                    too_much.store(true, Ordering::SeqCst);
                    break;
                }
                Ok(count) => data.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        // The receiver is gone if the command was stopped.
        let _ = sender.send(data);
    });
    receiver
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
        fn does_not_wait_for_a_process_that_keeps_the_output_open() {
            // The shell ends at once, but the `sleep` it started holds the pipes.
            let runner = SystemRunner::default().with_timeout(Duration::from_millis(300));
            let start = Instant::now();
            let result = shell(&runner, "sleep 3 & echo started");
            assert_eq!(error_message(result), "timed out after 300ms");
            assert!(seconds_since(start) < 2.5, "took {}s", seconds_since(start));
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
