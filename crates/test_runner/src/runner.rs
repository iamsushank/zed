use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::LazyLock;

use anyhow::Result;
use collections::HashMap;
use futures::{AsyncBufReadExt as _, AsyncRead, FutureExt as _, channel::oneshot, io::BufReader};
use regex::Regex;
use task::SpawnInTerminal;
use util::{ResultExt as _, process::Child, shell_builder::ShellBuilder};

use crate::{
    CargoTestParser, GoTestParser, JsTestParser, TestEvent, TestFramework, TestOutputParser,
    js_tests::{self, JsLaunch},
    strip_ansi,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputLink {
    pub start: usize,
    pub end: usize,
    pub path: String,
    pub line: u32,
    pub col: Option<u32>,
}

#[derive(Debug)]
pub enum RunnerMessage {
    Events(Vec<TestEvent>),
    RawLine {
        line: String,
        show_in_fallback: bool,
    },
    Finished {
        exit_code: Option<i32>,
    },
    SpawnError(String),
}

pub struct ProcessHandle {
    cancel_tx: Option<oneshot::Sender<()>>,
}

impl ProcessHandle {
    pub fn stop(&mut self) {
        if let Some(cancel_tx) = self.cancel_tx.take() {
            cancel_tx.send(()).ok();
        }
    }
}

pub(crate) fn command_basename(command: &str) -> &str {
    Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command)
        .strip_suffix(".exe")
        .unwrap_or_else(|| {
            Path::new(command)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(command)
        })
}

pub fn classify_test_task(task: &SpawnInTerminal) -> Option<TestFramework> {
    let command = task.command.as_deref()?.trim();
    if command.is_empty() {
        return None;
    }
    let basename = command_basename(command);
    if basename == "go" {
        let first = task.args.first().map(String::as_str)?;
        if first == "test" && !task.args.iter().any(|arg| arg == "-h" || arg == "--help") {
            return Some(TestFramework::Go);
        }
        return None;
    }
    if basename == "cargo" {
        let mut iter = task.args.iter().map(String::as_str);
        while let Some(arg) = iter.next() {
            if arg == "--" {
                break;
            }
            if arg.starts_with('+') {
                continue;
            }
            if matches!(
                arg,
                "--target-dir" | "--manifest-path" | "-Z" | "-C" | "--color" | "--config"
            ) {
                iter.next();
                continue;
            }
            if arg.starts_with('-') {
                continue;
            }
            return (arg == "test").then_some(TestFramework::Cargo);
        }
        return None;
    }
    match js_tests::js_launch(command, &task.args)? {
        JsLaunch::Runner(_) => Some(TestFramework::JavaScript),
        JsLaunch::PackageScript(_) => None,
    }
}

pub fn prepare_test_args(framework: TestFramework, command: &str, args: &[String]) -> Vec<String> {
    match framework {
        TestFramework::Go => with_go_json_flag(args),
        TestFramework::Cargo => args.to_vec(),
        TestFramework::JavaScript => js_tests::with_verbose_reporter(command, args),
    }
}

pub fn with_go_json_flag(args: &[String]) -> Vec<String> {
    let mut has_json = false;
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "-json" || arg == "-json=true" {
            has_json = true;
            break;
        }
    }
    if has_json {
        return args.to_vec();
    }
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut inserted = false;
    for arg in args {
        out.push(arg.clone());
        if !inserted && arg == "test" {
            out.push("-json".to_string());
            inserted = true;
        }
    }
    out
}

pub(crate) fn escape_regex_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(
            ch,
            '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn shell_single_quote(input: &str) -> String {
    let escaped = input.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn strip_go_selection_flags(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            out.push(arg.clone());
            out.extend(iter.cloned());
            break;
        }
        if matches!(arg.as_str(), "-run" | "-bench" | "-fuzz") {
            iter.next();
            continue;
        }
        if arg.starts_with("-run=") || arg.starts_with("-bench=") || arg.starts_with("-fuzz=") {
            continue;
        }
        out.push(arg.clone());
    }
    out
}

pub fn build_rerun_failed_task(
    base: &SpawnInTerminal,
    framework: TestFramework,
    failed_paths: &[Vec<String>],
) -> Option<SpawnInTerminal> {
    if failed_paths.is_empty() {
        return None;
    }
    let command = base.command.clone()?;
    let args = match framework {
        TestFramework::Go => build_go_rerun_args(&base.args, failed_paths)?,
        TestFramework::Cargo => build_cargo_rerun_args(&base.args, failed_paths)?,
        TestFramework::JavaScript => {
            js_tests::selected_tests_args(&command, &base.args, failed_paths)?
        }
    };
    let label = if base.label.starts_with("Failed: ") {
        base.label.clone()
    } else {
        format!("Failed: {}", base.label)
    };
    Some(SpawnInTerminal {
        label: label.clone(),
        full_label: label,
        command: Some(command),
        args,
        ..base.clone()
    })
}

fn build_go_rerun_args(base_args: &[String], failed_paths: &[Vec<String>]) -> Option<Vec<String>> {
    let mut flags = strip_go_selection_flags(base_args);
    if !flags.iter().any(|arg| arg == "-json" || arg == "-json=true") {
        flags = with_go_json_flag(&flags);
    }

    let test_patterns: Vec<String> = failed_paths
        .iter()
        .filter(|path| path.len() >= 2)
        .map(|path| {
            path[1..]
                .iter()
                .map(|segment| format!("^{}$", escape_regex_literal(segment)))
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();

    if test_patterns.is_empty() {
        return Some(flags);
    }

    let mut unique_patterns = Vec::new();
    for pattern in test_patterns {
        if !unique_patterns.contains(&pattern) {
            unique_patterns.push(pattern);
        }
    }
    let all_top_level = failed_paths.iter().all(|path| path.len() == 2);
    let combined = if all_top_level {
        let mut names = Vec::new();
        for path in failed_paths {
            if let Some(name) = path.get(1) {
                let escaped = escape_regex_literal(name);
                if !names.contains(&escaped) {
                    names.push(escaped);
                }
            }
        }
        format!("^({})$", names.join("|"))
    } else {
        unique_patterns.join("|")
    };

    let mut before_targets = Vec::new();
    let mut targets = Vec::new();
    let mut after_dd = Vec::new();
    let mut seen_dd = false;
    let mut iter = flags.into_iter();
    while let Some(arg) = iter.next() {
        if seen_dd {
            after_dd.push(arg);
            continue;
        }
        if arg == "--" {
            seen_dd = true;
            continue;
        }
        if arg == "test" || arg.starts_with('-') {
            before_targets.push(arg);
        } else {
            targets.push(arg);
        }
    }

    before_targets.push("-run".to_string());
    before_targets.push(shell_single_quote(&combined));
    before_targets.extend(targets);
    if seen_dd {
        before_targets.push("--".to_string());
        before_targets.extend(after_dd);
    }
    Some(before_targets)
}

fn build_cargo_rerun_args(
    base_args: &[String],
    failed_paths: &[Vec<String>],
) -> Option<Vec<String>> {
    let mut test_names = Vec::new();
    for path in failed_paths {
        let name = if path.len() >= 2 {
            path[1..].join("::")
        } else {
            continue;
        };
        if !name.is_empty() && !test_names.contains(&name) {
            test_names.push(name);
        }
    }
    if test_names.is_empty() {
        return None;
    }

    let mut before_dd = Vec::new();
    let mut after_dd = Vec::new();
    let mut seen_dd = false;
    for arg in base_args {
        if seen_dd {
            after_dd.push(arg.clone());
        } else if arg == "--" {
            seen_dd = true;
        } else {
            before_dd.push(arg.clone());
        }
    }

    let mut libtest_args = Vec::new();
    for arg in after_dd {
        if arg == "--exact" || arg == "--nocapture" || arg == "--include-ignored" || arg == "--ignored"
        {
            libtest_args.push(arg);
        }
    }
    if !libtest_args.iter().any(|arg| arg == "--exact") {
        libtest_args.push("--exact".to_string());
    }

    before_dd.push("--".to_string());
    before_dd.extend(test_names);
    before_dd.extend(libtest_args);
    Some(before_dd)
}

pub fn parse_output_links(line: &str) -> Vec<OutputLink> {
    static LINK_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"([A-Za-z0-9_./\\-]+\.(?:go|rs|ts|tsx|js|jsx|mjs|cjs|py|java|kt|c|cc|cpp|h|hpp)):(\d+)(?::(\d+))?")
            .ok()
    });
    let Some(regex) = LINK_RE.as_ref() else {
        return Vec::new();
    };
    let mut links = Vec::new();
    for captures in regex.captures_iter(line) {
        let (Some(full), Some(path_match), Some(line_match)) =
            (captures.get(0), captures.get(1), captures.get(2))
        else {
            continue;
        };
        let prefix = &line[..full.start()];
        if prefix.ends_with("http://") || prefix.ends_with("https://") {
            continue;
        }
        let Ok(line_num) = line_match.as_str().parse::<u32>() else {
            continue;
        };
        let col = captures
            .get(3)
            .and_then(|match_col| match_col.as_str().parse::<u32>().ok());
        links.push(OutputLink {
            start: full.start(),
            end: full.end(),
            path: path_match.as_str().to_string(),
            line: line_num,
            col,
        });
    }
    links
}

pub fn create_parser(framework: TestFramework) -> Box<dyn TestOutputParser> {
    match framework {
        TestFramework::Go => Box::new(GoTestParser::new()),
        TestFramework::Cargo => Box::new(CargoTestParser::new()),
        TestFramework::JavaScript => Box::new(JsTestParser::new()),
    }
}

type OutputReaders = Vec<smol::Task<()>>;

fn read_lines(
    stream: impl AsyncRead + Send + Unpin + 'static,
    is_stderr: bool,
    line_tx: async_channel::Sender<(bool, String)>,
) -> smol::Task<()> {
    smol::spawn(async move {
        let mut reader = BufReader::new(stream);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer).await {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) => {
                    log::error!("failed to read test output: {error}");
                    break;
                }
            }
            let line = String::from_utf8_lossy(&buffer);
            let line = line.trim_end_matches(['\r', '\n']).to_string();
            if line_tx.send((is_stderr, line)).await.is_err() {
                break;
            }
        }
    })
}

fn spawn_with_separate_output(
    command: std::process::Command,
    line_tx: async_channel::Sender<(bool, String)>,
) -> Result<(Child, OutputReaders)> {
    let mut child = Child::spawn(command, Stdio::null(), Stdio::piped(), Stdio::piped())?;
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(read_lines(stdout, false, line_tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(read_lines(stderr, true, line_tx));
    }
    Ok((child, readers))
}

/// Jest and Vitest print a run's results partly to stdout and partly to stderr, and a line means
/// something only after the ones before it: one pipe keeps their order.
fn spawn_with_joined_output(
    command: std::process::Command,
    line_tx: async_channel::Sender<(bool, String)>,
) -> Result<(Child, OutputReaders)> {
    let (reader, writer) = std::io::pipe()?;
    let stdout = Stdio::from(writer.try_clone()?);
    let child = Child::spawn(command, Stdio::null(), stdout, Stdio::from(writer))?;
    let readers = vec![read_lines(smol::Unblock::new(reader), false, line_tx)];
    Ok((child, readers))
}

pub fn spawn_test_process(
    task: SpawnInTerminal,
    framework: TestFramework,
    extra_env: HashMap<String, String>,
    tx: async_channel::Sender<RunnerMessage>,
) -> (ProcessHandle, smol::Task<Option<Result<ExitStatus>>>) {
    let (cancel_tx, mut cancel_rx) = oneshot::channel();
    let handle = ProcessHandle {
        cancel_tx: Some(cancel_tx),
    };

    let runner_task = smol::spawn(async move {
        let Some(command_name) = task.command.clone() else {
            tx.send(RunnerMessage::SpawnError("Missing command".to_string()))
                .await
                .ok();
            return None;
        };
        let args = prepare_test_args(framework, &command_name, &task.args);
        let builder = ShellBuilder::new(&task.shell, cfg!(windows)).non_interactive();
        let builder = match &task.input_file {
            Some(input_file) => builder.redirect_stdin_from_file(&input_file.to_string_lossy()),
            None => builder.redirect_stdin_to_dev_null(),
        };
        let (program, built_args) = builder.build_no_quote(Some(command_name), &args);

        let mut command = util::command::new_std_command(program);
        command.args(built_args);
        if let Some(cwd) = &task.cwd {
            command.current_dir(cwd);
        }
        command.envs(extra_env);
        if framework == TestFramework::JavaScript {
            // Without a terminal to ask in, npm downloads a missing test runner right away.
            command.env("npm_config_yes", "false");
        }
        command.envs(&task.env);

        let (line_tx, line_rx) = async_channel::unbounded::<(bool, String)>();
        let spawned = if framework == TestFramework::JavaScript {
            spawn_with_joined_output(command, line_tx)
        } else {
            spawn_with_separate_output(command, line_tx)
        };
        let (mut child, readers) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                let message = format!("Failed to spawn test command: {error:#}");
                tx.send(RunnerMessage::SpawnError(message)).await.ok();
                return Some(Err(error));
            }
        };

        let mut parser = create_parser(framework);
        let mut cancelled = false;
        loop {
            futures::select! {
                _ = cancel_rx => {
                    cancelled = true;
                    child.kill().log_err();
                    break;
                }
                maybe_line = line_rx.recv().fuse() => {
                    let Ok((is_stderr, raw_line)) = maybe_line else {
                        break;
                    };
                    let cleaned = strip_ansi(&raw_line);
                    let events = parser.feed(&cleaned);
                    let show_in_fallback =
                        events.is_empty() && (is_stderr || framework != TestFramework::Go);
                    if !events.is_empty() {
                        tx.send(RunnerMessage::Events(events)).await.ok();
                    }
                    tx.send(RunnerMessage::RawLine {
                        line: cleaned,
                        show_in_fallback,
                    })
                    .await
                    .ok();
                }
            }
        }

        // A process that left the group may keep the output open after a stop.
        if !cancelled {
            for reader in readers {
                reader.await;
            }
        }

        let remaining = parser.end();
        if !remaining.is_empty() {
            tx.send(RunnerMessage::Events(remaining)).await.ok();
        }

        if cancelled {
            tx.send(RunnerMessage::Finished { exit_code: None })
                .await
                .ok();
            return None;
        }

        let status = child.status().await;
        match status {
            Ok(exit_status) => {
                tx.send(RunnerMessage::Finished {
                    exit_code: exit_status.code(),
                })
                .await
                .ok();
                Some(Ok(exit_status))
            }
            Err(error) => {
                tx.send(RunnerMessage::SpawnError(format!(
                    "Failed waiting for test process: {error}"
                )))
                .await
                .ok();
                Some(Err(error.into()))
            }
        }
    });

    (handle, runner_task)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(command: &str, args: &[&str]) -> SpawnInTerminal {
        SpawnInTerminal {
            command: Some(command.to_string()),
            args: args.iter().map(|s| s.to_string()).collect(),
            label: format!("{command} {}", args.join(" ")),
            ..Default::default()
        }
    }

    #[test]
    fn classifies_go_and_cargo_test_tasks_only() {
        assert_eq!(
            classify_test_task(&task("go", &["test", "./..."])),
            Some(TestFramework::Go)
        );
        assert_eq!(classify_test_task(&task("go", &["run", "."])), None);
        assert_eq!(
            classify_test_task(&task("cargo", &["test", "-p", "demo"])),
            Some(TestFramework::Cargo)
        );
        assert_eq!(
            classify_test_task(&task("cargo", &["--target-dir", "/tmp/t", "test"])),
            Some(TestFramework::Cargo)
        );
        assert_eq!(classify_test_task(&task("cargo", &["check"])), None);
        assert_eq!(classify_test_task(&task("npm", &["test"])), None);
        assert_eq!(
            classify_test_task(&task("npm", &["exec", "--", "jest"])),
            Some(TestFramework::JavaScript)
        );
    }

    #[test]
    fn injects_go_json_flag_without_duplicating() {
        let with_flag = with_go_json_flag(&["test".into(), "-v".into(), "./...".into()]);
        assert_eq!(with_flag, vec!["test", "-json", "-v", "./..."]);

        let already = with_go_json_flag(&["test".into(), "-json".into(), "./...".into()]);
        assert_eq!(already, vec!["test", "-json", "./..."]);
    }

    #[test]
    fn builds_rerun_failed_commands() {
        let go_base = task("go", &["test", "-v", "-run", "^TestAll$", "./pkg"]);
        let go_top = build_rerun_failed_task(
            &go_base,
            TestFramework::Go,
            &[
                vec!["example.com/pkg".into(), "TestA".into()],
                vec!["example.com/pkg".into(), "TestB".into()],
            ],
        )
        .expect("go top rerun");
        assert_eq!(
            go_top.args,
            vec!["test", "-json", "-v", "-run", "'^(TestA|TestB)$'", "./pkg"]
        );

        let go_sub = build_rerun_failed_task(
            &go_base,
            TestFramework::Go,
            &[
                vec!["example.com/pkg".into(), "TestA".into()],
                vec!["example.com/pkg".into(), "TestMath".into(), "sub".into()],
            ],
        )
        .expect("go sub rerun");
        assert_eq!(
            go_sub.args,
            vec!["test", "-json", "-v", "-run", "'^TestA$|^TestMath$/^sub$'", "./pkg"]
        );

        let cargo_base = task("cargo", &["test", "-p", "demo", "--", "--nocapture"]);
        let cargo_rerun = build_rerun_failed_task(
            &cargo_base,
            TestFramework::Cargo,
            &[vec![
                "src/lib.rs (-p demo --lib)".into(),
                "math".into(),
                "fails".into(),
            ]],
        )
        .expect("cargo rerun");
        assert_eq!(
            cargo_rerun.args,
            vec!["test", "-p", "demo", "--", "math::fails", "--nocapture", "--exact"]
        );
    }

    #[test]
    fn parses_file_line_links() {
        let links = parse_output_links("    main_test.go:18: failure at src/lib.rs:42:9 (https://example.com:80)");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].path, "main_test.go");
        assert_eq!(links[0].line, 18);
        assert_eq!(links[1].path, "src/lib.rs");
        assert_eq!(links[1].line, 42);
        assert_eq!(links[1].col, Some(9));
    }

    #[cfg(unix)]
    #[test]
    fn spawn_test_process_captures_full_go_json_raw_log_and_respects_env_order() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("go");
        std::fs::write(
            &script_path,
            r#"#!/bin/sh
echo '{"Action":"output","Package":"example.com/pkg","Test":"TestEnv","Output":"PROJECT='"$PROJECT_ONLY"' OVERRIDE='"$OVERRIDE_VAR"'\n"}'
echo '{"Action":"pass","Package":"example.com/pkg","Test":"TestEnv","Elapsed":0.01}'
echo 'diagnostic on stderr' >&2
"#,
        )
        .expect("write script");
        let mut perms = std::fs::metadata(&script_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).expect("chmod");

        let mut task_env = HashMap::default();
        task_env.insert("OVERRIDE_VAR".to_string(), "from_task".to_string());

        let mut extra_env = HashMap::default();
        extra_env.insert("PROJECT_ONLY".to_string(), "from_project".to_string());
        extra_env.insert("OVERRIDE_VAR".to_string(), "from_project".to_string());

        let spawn_task = SpawnInTerminal {
            label: "go test ./...".to_string(),
            full_label: "go test ./...".to_string(),
            command: Some(script_path.to_string_lossy().into_owned()),
            args: vec!["test".to_string(), "./...".to_string()],
            env: task_env,
            cwd: Some(dir.path().to_path_buf()),
            ..Default::default()
        };

        let (tx, rx) = async_channel::unbounded();
        let (_handle, process_task) =
            spawn_test_process(spawn_task, TestFramework::Go, extra_env, tx);

        let (status, messages) = smol::block_on(async {
            let status = process_task.await;
            let mut messages = Vec::new();
            while let Ok(message) = rx.try_recv() {
                messages.push(message);
            }
            (status, messages)
        });

        assert!(status.expect("exit result").expect("exit ok").success());

        let mut raw_lines = Vec::new();
        let mut fallback_lines = Vec::new();
        for message in messages {
            if let RunnerMessage::RawLine {
                line,
                show_in_fallback,
            } = message
            {
                raw_lines.push(line.clone());
                if show_in_fallback {
                    fallback_lines.push(line);
                }
            }
        }

        assert!(
            raw_lines
                .iter()
                .any(|line| line.contains("PROJECT=from_project OVERRIDE=from_task")),
            "expected merged env in raw_log, got: {raw_lines:?}"
        );
        assert!(raw_lines.iter().any(|line| line.contains(r#""Action":"pass""#)));
        assert!(raw_lines.iter().any(|line| line == "diagnostic on stderr"));
        assert_eq!(fallback_lines, vec!["diagnostic on stderr"]);
    }

    #[cfg(unix)]
    fn fake_executable(directory: &Path, name: &str, script: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;

        let path = directory.join(name);
        std::fs::write(&path, script).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn a_test_process_reads_the_redirected_input() {
        let directory = tempfile::tempdir().expect("tempdir");
        let input_file = directory.path().join("the input.txt");
        std::fs::write(&input_file, "from the file\n").expect("write input");
        let task = SpawnInTerminal {
            command: Some(fake_executable(
                directory.path(),
                "go",
                "#!/bin/sh\ncat >&2\n",
            )),
            cwd: Some(directory.path().to_path_buf()),
            input_file: Some(input_file),
            ..Default::default()
        };
        let (sender, receiver) = async_channel::unbounded();
        let (_handle, process) =
            spawn_test_process(task, TestFramework::Go, HashMap::default(), sender);
        smol::block_on(process).expect("exit result").expect("exit");
        let mut lines = Vec::new();
        while let Ok(message) = receiver.try_recv() {
            if let RunnerMessage::RawLine { line, .. } = message {
                lines.push(line);
            }
        }
        assert_eq!(lines, ["from the file"]);
    }

    #[cfg(unix)]
    #[test]
    fn reads_a_vitest_run_from_both_streams_in_order() {
        let directory = tempfile::tempdir().expect("tempdir");
        let command = fake_executable(
            directory.path(),
            "vitest",
            r#"#!/bin/sh
echo "args: $*"
echo "npm may install: $npm_config_yes"
echo ' RUN  v5.0.5 /p'
echo ' × a.test.ts > cart > adds 3ms'
echo ' FAIL  a.test.ts > cart > adds' >&2
echo 'AssertionError: expected 1 to be 2' >&2
echo '      Tests  1 failed (1)'
exit 1
"#,
        );
        let task = SpawnInTerminal {
            command: Some(command),
            args: vec!["run".into(), "-t".into(), "'^(?:cart adds)$'".into()],
            cwd: Some(directory.path().to_path_buf()),
            ..Default::default()
        };
        assert_eq!(classify_test_task(&task), Some(TestFramework::JavaScript));

        let (tx, rx) = async_channel::unbounded();
        let (_handle, process) =
            spawn_test_process(task, TestFramework::JavaScript, HashMap::default(), tx);
        let status = smol::block_on(process).expect("finished").expect("status");
        assert_eq!(status.code(), Some(1));

        let mut results = crate::TestResults::new();
        let mut lines = Vec::new();
        while let Ok(message) = rx.try_recv() {
            match message {
                RunnerMessage::Events(events) => results.apply(&events),
                RunnerMessage::RawLine { line, .. } => lines.push(line),
                _ => {}
            }
        }
        assert_eq!(lines[0], "args: run -t ^(?:cart adds)$ --reporter=verbose");
        assert_eq!(lines[1], "npm may install: false");
        assert_eq!(results.failed_test_paths(), [["a.test.ts", "cart", "adds"]]);
        assert_eq!(
            results.node_output("a.test.ts"),
            ["AssertionError: expected 1 to be 2"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn stops_the_processes_that_a_package_manager_started() {
        let directory = tempfile::tempdir().expect("tempdir");
        let command = fake_executable(
            directory.path(),
            "npm",
            "#!/bin/sh\nsleep 60 &\necho started $!\nwait\n",
        );
        let task = SpawnInTerminal {
            command: Some(command),
            args: vec!["exec".into(), "--".into(), "jest".into()],
            ..Default::default()
        };
        let (tx, rx) = async_channel::unbounded();
        let (mut handle, process) =
            spawn_test_process(task, TestFramework::JavaScript, HashMap::default(), tx);
        smol::block_on(async {
            let mut child = None;
            while child.is_none() {
                if let RunnerMessage::RawLine { line, .. } = rx.recv().await.expect("a message") {
                    child = line.strip_prefix("started ").map(str::to_string);
                }
            }
            handle.stop();
            assert!(process.await.is_none());
            let child = child.expect("the process id");
            let mut alive = true;
            for _ in 0..50 {
                alive = util::command::new_command("sh")
                    .args([
                        "-c",
                        "kill -0 $0 2>/dev/null; code=$?; sleep 0.1; exit $code",
                    ])
                    .arg(&child)
                    .status()
                    .await
                    .expect("kill")
                    .success();
                if !alive {
                    break;
                }
            }
            assert!(!alive, "the test runner outlived the stop");
        });
    }
}
