//! The Git commands that were run, for the Console tab of the Git tool window.

use gpui::SharedString;
use parking_lot::Mutex;
use regex::Regex;
use std::{
    borrow::Cow, collections::VecDeque, ffi::OsStr, process::Output, sync::LazyLock,
    time::SystemTime,
};
use util::command::Command;

/// The limit of the reference design.
pub const MAX_LINES: usize = 5000;
const MAX_COMMAND_LENGTH: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleKind {
    Command,
    Output,
    Error,
    Info,
}

#[derive(Clone, Debug)]
pub struct ConsoleLine {
    /// Rises by one from line to line, so that a view can tell which lines are new.
    pub id: u64,
    pub time: SystemTime,
    pub kind: ConsoleKind,
    pub text: SharedString,
}

#[derive(Default)]
struct Console {
    lines: VecDeque<ConsoleLine>,
    next_id: u64,
    watchers: Vec<async_channel::Sender<()>>,
}

impl Console {
    fn push(&mut self, kind: ConsoleKind, text: &str) {
        let time = SystemTime::now();
        for line in text.split(['\n', '\r']).filter(|line| !line.is_empty()) {
            if self.lines.len() == MAX_LINES {
                self.lines.pop_front();
            }
            self.lines.push_back(ConsoleLine {
                id: self.next_id,
                time,
                kind,
                text: redact(line).into_owned().into(),
            });
            self.next_id += 1;
        }
    }

    fn notify(&mut self) {
        self.watchers.retain(|watcher| {
            !matches!(
                watcher.try_send(()),
                Err(async_channel::TrySendError::Closed(()))
            )
        });
    }
}

static CONSOLE: LazyLock<Mutex<Console>> = LazyLock::new(Mutex::default);

pub fn record(kind: ConsoleKind, text: &str) {
    let mut console = CONSOLE.lock();
    console.push(kind, text);
    console.notify();
}

pub fn lines() -> Vec<ConsoleLine> {
    CONSOLE.lock().lines.iter().cloned().collect()
}

pub fn clear() {
    let mut console = CONSOLE.lock();
    console.lines.clear();
    console.notify();
}

/// Receives a message after the lines changed; several changes may arrive as one.
pub fn changes() -> async_channel::Receiver<()> {
    let (sender, receiver) = async_channel::bounded(1);
    CONSOLE.lock().watchers.push(sender);
    receiver
}

/// Hides what a command line or the output of Git may carry: passwords and tokens in addresses,
/// credentials in headers, and secrets in variables such as those of askpass.
pub(crate) fn redact(text: &str) -> Cow<'_, str> {
    static SECRETS: LazyLock<Option<[(Regex, &str); 3]>> = LazyLock::new(|| {
        let pattern = |pattern: &str| Regex::new(pattern).ok();
        Some([
            (
                pattern(r#"([A-Za-z][A-Za-z0-9+.\-]*://)[^/\s'"]*@"#)?,
                "${1}***@",
            ),
            (
                pattern(
                    r#"(?i)([?&](?:access_token|private_token|token|password|key|secret|sig|signature)=)[^&\s'"]+"#,
                )?,
                "${1}***",
            ),
            (
                pattern(r#"(?i)((?:authorization|private-token):\s*)[^'"]+"#)?,
                "${1}***",
            ),
        ])
    });
    let Some(secrets) = SECRETS.as_ref() else {
        return Cow::Borrowed("***");
    };
    let mut redacted = Cow::Borrowed(text);
    for (pattern, replacement) in secrets {
        if let Cow::Owned(replaced) = pattern.replace_all(&redacted, *replacement) {
            redacted = Cow::Owned(replaced);
        }
    }
    if redacted.contains('=') {
        redacted = Cow::Owned(util::redact::redact_command(&redacted));
    }
    redacted
}

/// Whether a command changes the repository or talks to a remote. The many commands that only
/// read, which run all the time, are left out of the console.
fn is_recorded<'a>(subcommand: &str, mut arguments: impl Iterator<Item = &'a str>) -> bool {
    match subcommand {
        "add" | "am" | "apply" | "bisect" | "checkout" | "cherry-pick" | "clean" | "clone"
        | "commit" | "fetch" | "hook" | "init" | "merge" | "mv" | "pull" | "push" | "rebase"
        | "reset" | "restore" | "revert" | "rm" | "switch" | "update-index" | "update-ref" => true,
        "branch" => arguments.any(|argument| {
            matches!(
                argument,
                "-d" | "-D"
                    | "-m"
                    | "-M"
                    | "-f"
                    | "--track"
                    | "--set-upstream-to"
                    | "--unset-upstream"
            )
        }),
        "tag" => !arguments.any(|argument| matches!(argument, "--list" | "-l")),
        "stash" => !matches!(arguments.next(), Some("list" | "show")),
        "worktree" => arguments.next() != Some("list"),
        "remote" => matches!(
            arguments.next(),
            Some("add" | "remove" | "rename" | "set-url" | "prune" | "update")
        ),
        "submodule" => !matches!(arguments.next(), Some("status" | "summary") | None),
        "lfs" => matches!(arguments.next(), Some("pull" | "push" | "fetch")),
        _ => false,
    }
}

/// The command line without the options that are added to every command, or `None` for a
/// command that the console does not show.
fn command_line<'a>(arguments: impl Iterator<Item = &'a OsStr>) -> Option<String> {
    let mut arguments = arguments.map(OsStr::to_string_lossy).peekable();
    while let Some(argument) =
        arguments.next_if(|argument| argument == "-c" || argument.starts_with("--"))
    {
        if argument == "-c" {
            arguments.next();
        }
    }
    let subcommand = arguments.next()?;
    let rest = arguments.collect::<Vec<_>>();
    if !is_recorded(&subcommand, rest.iter().map(|argument| argument.as_ref())) {
        return None;
    }
    let mut line = format!("git {subcommand}");
    for argument in &rest {
        if line.len() > MAX_COMMAND_LENGTH {
            line.push_str(" …");
            break;
        }
        line.push(' ');
        let first_line = argument.lines().next().unwrap_or_default();
        let is_cut = first_line.len() < argument.trim_end().len();
        if first_line.is_empty() || is_cut || first_line.contains(char::is_whitespace) {
            let ellipsis = if is_cut { "…" } else { "" };
            line.push_str(&format!("'{first_line}{ellipsis}'"));
        } else {
            line.push_str(first_line);
        }
    }
    Some(line)
}

/// Records that `command` runs. Returns whether its result belongs in the console as well.
pub(crate) fn record_command(command: &Command) -> bool {
    let Some(line) = command_line(command.get_args()) else {
        return false;
    };
    record(ConsoleKind::Command, &line);
    true
}

pub(crate) fn record_output(output: &std::io::Result<Output>) {
    match output {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let message = if output.stderr.trim_ascii().is_empty() {
                &output.stdout
            } else {
                &output.stderr
            };
            record(ConsoleKind::Error, &String::from_utf8_lossy(message));
        }
        Err(error) => record(ConsoleKind::Error, &error.to_string()),
    }
}

pub(crate) trait RecordedCommand {
    /// Like `output`, and shows the command and its error in the console.
    async fn recorded_output(&mut self) -> std::io::Result<Output>;
}

impl RecordedCommand for Command {
    async fn recorded_output(&mut self) -> std::io::Result<Output> {
        let is_shown = record_command(self);
        let output = self.output().await;
        if is_shown {
            record_output(&output);
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::GitBinary;
    use gpui::TestAppContext;

    fn line(arguments: &[&str]) -> Option<String> {
        command_line(arguments.iter().map(OsStr::new))
    }

    #[test]
    fn only_commands_that_change_something_are_shown() {
        assert_eq!(
            line(&[
                "-c",
                "core.fsmonitor=false",
                "--no-optional-locks",
                "--no-pager",
                "push",
                "origin",
                "main",
            ])
            .as_deref(),
            Some("git push origin main")
        );
        assert_eq!(
            line(&["commit", "-m", "Fix it\n\nBecause."]).as_deref(),
            Some("git commit -m 'Fix it…'")
        );
        assert!(line(&["branch", "-D", "old"]).is_some());
        for reading in [
            &["status", "--porcelain"][..],
            &["--no-pager", "log"],
            &["rev-parse", "HEAD"],
            &["branch", "--list"],
            &["tag", "--list"],
            &["stash", "list"],
            &["worktree", "list", "--porcelain"],
            &["remote", "-v"],
            &["config", "--get", "user.name"],
        ] {
            assert_eq!(line(reading), None, "{reading:?}");
        }
    }

    #[test]
    fn secrets_are_hidden() {
        for (text, shown) in [
            (
                "git clone https://oauth2:ghp_abc123@github.com/a/b.git",
                "git clone https://***@github.com/a/b.git",
            ),
            (
                "fatal: unable to access 'https://user:p@ss@host.example/r/': 403",
                "fatal: unable to access 'https://***@host.example/r/': 403",
            ),
            (
                "git fetch https://host.example/r?private_token=abc&x=1",
                "git fetch https://host.example/r?private_token=***&x=1",
            ),
            ("Authorization: Bearer abc.def", "Authorization: ***"),
            (
                "GIT_PASSWORD=hunter2 askpass failed",
                "GIT_PASSWORD=\"[REDACTED]\" askpass failed",
            ),
            (
                "git push git@github.com:a/b.git",
                "git push git@github.com:a/b.git",
            ),
        ] {
            assert_eq!(redact(text), shown);
        }
    }

    #[test]
    fn the_oldest_lines_make_room() {
        let mut console = Console::default();
        console.push(ConsoleKind::Output, &"line\r\n".repeat(MAX_LINES + 2));
        assert_eq!(console.lines.len(), MAX_LINES);
        assert_eq!(console.lines.front().map(|line| line.id), Some(2));
    }

    #[gpui::test]
    async fn a_failing_command_is_shown_with_its_error(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("temporary directory");
        let git = GitBinary::new(
            "git".into(),
            directory.path().to_path_buf(),
            directory.path().join(".git"),
            cx.executor(),
            true,
        );
        git.run(&["init", "--quiet"]).await.expect("git init");
        let result = git
            .run(&["checkout", "no-such-branch-of-the-console"])
            .await;
        assert!(result.is_err());

        let lines = lines();
        let command = lines
            .iter()
            .position(|line| line.text == "git checkout no-such-branch-of-the-console")
            .expect("the command");
        assert!(lines.iter().skip(command).any(|line| {
            line.kind == ConsoleKind::Error && line.text.contains("no-such-branch-of-the-console")
        }));
    }
}
