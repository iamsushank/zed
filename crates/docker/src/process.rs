//! The `docker` command line tool as a child process: bounded runs that collect the output, and
//! streams that hand it over as it arrives.
//!
//! Every child leads its own process group, so ending it reaches what it started in turn (command
//! line plugins such as compose). A child ends when the future or stream that owns it is dropped,
//! and all of them end when the application quits.

use anyhow::{Context as _, Result, bail};
use futures::{
    AsyncRead, AsyncReadExt as _, FutureExt as _, SinkExt as _, StreamExt as _, channel::mpsc,
};
use gpui::{BackgroundExecutor, Task};
use parking_lot::Mutex;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Weak};
use std::time::Duration;
use util::ResultExt as _;
use util::process::Child;

/// How many of a streamed child's last non-blank stderr lines are kept for its error message.
const STDERR_TAIL: usize = 20;
/// Chunks that may wait for a slow reader before the child is held back.
const STREAM_BUFFER: usize = 16;

type SharedChild = Arc<Mutex<Child>>;

/// The children that run right now.
#[derive(Clone, Default)]
pub struct ProcessRegistry(Arc<Mutex<RegistryState>>);

#[derive(Default)]
struct RegistryState {
    children: Vec<Weak<Mutex<Child>>>,
    closed: bool,
}

/// What a bounded run collected.
#[derive(Debug)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exited {
        success: bool,
        stderr_tail: Vec<String>,
    },
}

/// A running child and its output. Dropping it ends the child.
pub struct ProcessStream {
    events: mpsc::Receiver<StreamEvent>,
    _process: ProcessGuard,
    _reader: Task<()>,
}

impl ProcessStream {
    pub async fn next(&mut self) -> Option<StreamEvent> {
        self.events.next().await
    }

    /// The next event if it has already arrived.
    pub fn next_ready(&mut self) -> Option<StreamEvent> {
        self.events.next().now_or_never().flatten()
    }
}

struct ProcessGuard(SharedChild);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        end(&self.0);
    }
}

/// A child that was reaped has given its process id back, so only a running one is signalled.
fn end(child: &SharedChild) {
    let mut child = child.lock();
    if matches!(child.try_status(), Ok(None)) {
        child.kill().log_err();
    }
}

async fn exit_status(child: &SharedChild) -> Result<ExitStatus> {
    let status = child.lock().status();
    Ok(status.await?)
}

impl ProcessRegistry {
    fn spawn(&self, command: Command) -> Result<ProcessGuard> {
        let mut state = self.0.lock();
        if state.closed {
            bail!("One IDE is quitting");
        }
        // The error of `Child::spawn` quotes the arguments, which can carry environment values.
        let child = Child::spawn(command, Stdio::null(), Stdio::piped(), Stdio::piped())
            .map_err(|error| anyhow::anyhow!("Could not run docker: {}", error.root_cause()))?;
        let child = Arc::new(Mutex::new(child));
        state.children.retain(|child| child.strong_count() > 0);
        state.children.push(Arc::downgrade(&child));
        Ok(ProcessGuard(child))
    }

    /// Ends every child and refuses new ones.
    pub fn close(&self) {
        let children = {
            let mut state = self.0.lock();
            state.closed = true;
            std::mem::take(&mut state.children)
        };
        for child in children.iter().filter_map(Weak::upgrade) {
            end(&child);
        }
    }

    /// Runs `command` to completion. A non-zero exit is reported in [`Output::success`].
    pub async fn run(
        &self,
        command: Command,
        timeout: Duration,
        executor: &BackgroundExecutor,
    ) -> Result<Output> {
        let process = self.spawn(command)?;
        let (stdout, stderr) = {
            let mut child = process.0.lock();
            (child.stdout.take(), child.stderr.take())
        };
        let collect = async {
            let (stdout, stderr) = futures::try_join!(read_all(stdout), read_all(stderr))?;
            let status = exit_status(&process.0).await?;
            anyhow::Ok(Output {
                stdout,
                stderr,
                success: status.success(),
            })
        };
        futures::select_biased! {
            output = collect.fuse() => output,
            _ = executor.timer(timeout).fuse() => bail!("Docker did not respond in time"),
        }
    }

    /// Starts `command` and hands over its output as it arrives.
    pub fn stream(&self, command: Command, executor: &BackgroundExecutor) -> Result<ProcessStream> {
        let process = self.spawn(command)?;
        let (stdout, stderr) = {
            let mut child = process.0.lock();
            (child.stdout.take(), child.stderr.take())
        };
        let (sender, events) = mpsc::channel(STREAM_BUFFER);
        let child = process.0.clone();
        let reader = executor.spawn(async move {
            let mut exit_sender = sender.clone();
            let (_, stderr_tail) = futures::join!(
                forward(stdout, sender.clone(), StreamEvent::Stdout),
                forward(stderr, sender, StreamEvent::Stderr),
            );
            let success = exit_status(&child)
                .await
                .log_err()
                .is_some_and(|status| status.success());
            // The receiver is gone when nobody waits for the end.
            exit_sender
                .send(StreamEvent::Exited {
                    success,
                    stderr_tail,
                })
                .await
                .ok();
        });
        Ok(ProcessStream {
            events,
            _process: process,
            _reader: reader,
        })
    }
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> Result<String> {
    let mut bytes = Vec::new();
    pipe.context("docker has no output")?
        .read_to_end(&mut bytes)
        .await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Returns the last non-blank lines that were read.
async fn forward(
    pipe: Option<impl AsyncRead + Unpin>,
    mut sender: mpsc::Sender<StreamEvent>,
    event: fn(Vec<u8>) -> StreamEvent,
) -> Vec<String> {
    let mut tail = Vec::new();
    let Some(mut pipe) = pipe else { return tail };
    let mut splitter = LineSplitter::default();
    let mut buffer = vec![0u8; 8192];
    loop {
        let read = match pipe.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                log::debug!("reading the output of docker failed: {error}");
                break;
            }
        };
        let Some(bytes) = buffer.get(..read) else {
            break;
        };
        keep_tail(&mut tail, splitter.push(bytes));
        if sender.send(event(bytes.to_vec())).await.is_err() {
            break;
        }
    }
    keep_tail(&mut tail, splitter.finish());
    tail
}

fn keep_tail(tail: &mut Vec<String>, lines: impl IntoIterator<Item = String>) {
    tail.extend(lines.into_iter().filter(|line| !line.trim().is_empty()));
    let excess = tail.len().saturating_sub(STDERR_TAIL);
    tail.drain(..excess);
}

/// Splits output into lines. `\r` ends a line like `\n`: progress output rewrites its line in place.
#[derive(Default)]
pub struct LineSplitter {
    pending: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for byte in bytes {
            if matches!(byte, b'\n' | b'\r') {
                lines.extend(self.finish());
            } else {
                self.pending.push(*byte);
            }
        }
        lines
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let line = String::from_utf8_lossy(&self.pending).trim_end().to_owned();
        self.pending.clear();
        Some(line)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_support::{process_alive, resolve, wait_until};
    use gpui::TestAppContext;
    use std::path::{Path, PathBuf};

    const LONG: Duration = Duration::from_secs(600);

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    fn run(
        registry: &ProcessRegistry,
        command: Command,
        timeout: Duration,
        cx: &TestAppContext,
    ) -> Task<Result<Output>> {
        let registry = registry.clone();
        let executor = cx.executor();
        cx.executor()
            .spawn(async move { registry.run(command, timeout, &executor).await })
    }

    /// A script that records its process id in a file, then runs `rest`.
    fn recording_pid(directory: &Path, rest: &str) -> (Command, PathBuf) {
        let file = directory.join("pid");
        let script = format!(
            "echo $$ > '{0}.tmp' && mv '{0}.tmp' '{0}'; {rest}",
            file.display()
        );
        (shell(&script), file)
    }

    fn recorded_pid(file: &Path, cx: &mut TestAppContext) -> i32 {
        wait_until(cx, "the process to start", |_| file.exists());
        std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn assert_ends(pid: i32, cx: &mut TestAppContext) {
        wait_until(cx, "the process to end", |_| !process_alive(pid));
    }

    fn collect(script: &str, cx: &mut TestAppContext) -> (Vec<u8>, Vec<u8>, bool, Vec<String>) {
        let mut stream = ProcessRegistry::default()
            .stream(shell(script), &cx.executor())
            .unwrap();
        let task = cx.executor().spawn(async move {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            while let Some(event) = stream.next().await {
                match event {
                    StreamEvent::Stdout(bytes) => stdout.extend(bytes),
                    StreamEvent::Stderr(bytes) => stderr.extend(bytes),
                    StreamEvent::Exited {
                        success,
                        stderr_tail,
                    } => return (stdout, stderr, success, stderr_tail),
                }
            }
            panic!("the stream ended without an exit status");
        });
        resolve(cx, task)
    }

    #[gpui::test]
    fn the_exit_status_is_reported_not_raised(cx: &mut TestAppContext) {
        let registry = ProcessRegistry::default();
        let task = run(&registry, shell("exit 0"), LONG, cx);
        assert!(resolve(cx, task).unwrap().success);
        let task = run(&registry, shell("exit 3"), LONG, cx);
        assert!(!resolve(cx, task).unwrap().success);
    }

    #[gpui::test]
    fn both_streams_are_captured_separately_and_in_order(cx: &mut TestAppContext) {
        let command = shell("printf 'a\\nb\\nc\\n'; printf 'x\\n\\377\\n' >&2");
        let task = run(&ProcessRegistry::default(), command, LONG, cx);
        let output = resolve(cx, task).unwrap();
        assert_eq!(output.stdout, "a\nb\nc\n");
        assert_eq!(output.stderr, "x\n\u{FFFD}\n");
        assert!(output.success);
    }

    #[gpui::test]
    fn stdin_is_closed(cx: &mut TestAppContext) {
        let command = shell("cat; echo done");
        let task = run(&ProcessRegistry::default(), command, LONG, cx);
        assert_eq!(resolve(cx, task).unwrap().stdout, "done\n");
    }

    #[gpui::test]
    fn a_missing_program_is_reported_without_its_arguments(cx: &mut TestAppContext) {
        let mut command = Command::new("/nonexistent/docker");
        command.args(["run", "--env", "PASSWORD=hunter2"]);
        let task = run(&ProcessRegistry::default(), command, LONG, cx);
        let error = format!("{:#}", resolve(cx, task).unwrap_err());
        assert!(error.starts_with("Could not run docker: "), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
    }

    #[gpui::test]
    fn a_run_past_its_timeout_fails_and_the_child_ends(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (command, file) = recording_pid(directory.path(), "exec sleep 30");
        let task = run(&ProcessRegistry::default(), command, LONG, cx);
        let pid = recorded_pid(&file, cx);
        cx.executor().advance_clock(LONG);
        let error = resolve(cx, task).unwrap_err();
        assert_eq!(error.to_string(), "Docker did not respond in time");
        assert_ends(pid, cx);
    }

    #[gpui::test]
    fn dropping_a_run_ends_the_child_and_what_it_started(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("nested");
        let script = format!("sleep 30 & echo $! > '{}'; wait", nested.display());
        let (command, file) = recording_pid(directory.path(), &script);
        let task = run(&ProcessRegistry::default(), command, LONG, cx);
        let pid = recorded_pid(&file, cx);
        wait_until(cx, "the nested process to start", |_| {
            std::fs::read_to_string(&nested).is_ok_and(|text| text.ends_with('\n'))
        });
        let nested_pid = recorded_pid(&nested, cx);
        drop(task);
        assert_ends(pid, cx);
        assert_ends(nested_pid, cx);
    }

    #[gpui::test]
    fn dropping_a_stream_ends_the_child(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (command, file) = recording_pid(directory.path(), "exec sleep 30");
        let stream = ProcessRegistry::default()
            .stream(command, &cx.executor())
            .unwrap();
        let pid = recorded_pid(&file, cx);
        drop(stream);
        assert_ends(pid, cx);
    }

    #[gpui::test]
    fn closing_the_registry_ends_every_child_and_refuses_new_ones(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let registry = ProcessRegistry::default();
        let (command, file) = recording_pid(directory.path(), "exec sleep 30");
        let _stream = registry.stream(command, &cx.executor()).unwrap();
        let pid = recorded_pid(&file, cx);
        registry.close();
        assert_ends(pid, cx);
        assert!(registry.stream(shell("exit 0"), &cx.executor()).is_err());
    }

    #[gpui::test]
    fn a_stream_labels_its_output_and_reports_the_exit_status(cx: &mut TestAppContext) {
        let (stdout, stderr, success, _) = collect("echo out1; echo err1 >&2; echo out2", cx);
        assert_eq!(stdout, b"out1\nout2\n");
        assert_eq!(stderr, b"err1\n");
        assert!(success);
        assert!(!collect("exit 2", cx).2);
    }

    #[gpui::test]
    fn a_stream_keeps_the_last_twenty_non_blank_stderr_lines(cx: &mut TestAppContext) {
        let script = "echo '   ' >&2; i=1; while [ $i -le 25 ]; do echo e$i >&2; i=$((i+1)); done";
        let expected: Vec<String> = (6..=25).map(|index| format!("e{index}")).collect();
        assert_eq!(collect(script, cx).3, expected);
    }

    #[test]
    fn lines_end_at_lf_cr_and_crlf_and_their_ends_are_trimmed() {
        let mut splitter = LineSplitter::default();
        let mut lines = splitter.push(b"a\nb\r\nc\rd  \n\n\ne\xfff");
        lines.extend(splitter.finish());
        assert_eq!(lines, ["a", "b", "c", "d", "e\u{FFFD}f"]);
    }

    #[test]
    fn lines_continue_across_chunks() {
        let mut splitter = LineSplitter::default();
        assert!(splitter.push(b"{\"a\":").is_empty());
        assert_eq!(splitter.push(b"1}\n{"), ["{\"a\":1}"]);
    }
}
