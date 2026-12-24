//! How Jest and Vitest runs are recognized, started, narrowed to some tests and matched to source.

use regex::Regex;
use serde_json::Value;
use std::path::Path;
use std::sync::LazyLock;
use task::SpawnInTerminal;

use crate::js_parser::vitest_project;
use crate::runner::{command_basename, escape_regex_literal, shell_single_quote};
use crate::types::{TestResults, TestStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsRunner {
    Jest,
    Vitest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsLaunch {
    Runner(JsRunner),
    /// A script of the working directory's `package.json`: its text tells the runner.
    PackageScript(String),
}

const PACKAGE_MANAGERS: &[&str] = &["npm", "pnpm", "yarn", "bun"];

pub fn runner_of(word: &str) -> Option<JsRunner> {
    let name = command_basename(word.trim_matches(['"', '\'']));
    let name = [".cmd", ".js", ".mjs", ".cjs"]
        .iter()
        .find_map(|extension| name.strip_suffix(extension))
        .unwrap_or(name);
    match name {
        "jest" => Some(JsRunner::Jest),
        "vitest" => Some(JsRunner::Vitest),
        _ => None,
    }
}

/// Runs that answer to the keyboard or print something else than results belong in the terminal.
fn reports_results_and_ends(runner: JsRunner, args: &[&str]) -> bool {
    let interactive = |arg: &&str| {
        matches!(
            *arg,
            "--watch"
                | "--watchAll"
                | "--ui"
                | "--help"
                | "-h"
                | "--version"
                | "-v"
                | "--init"
                | "--showConfig"
                | "--listTests"
                | "--json"
        )
    };
    if args.iter().any(interactive) {
        return false;
    }
    runner == JsRunner::Jest
        || !matches!(
            args.first(),
            Some(&("watch" | "dev" | "bench" | "list" | "init" | "typecheck"))
        )
}

pub fn js_launch(command: &str, args: &[String]) -> Option<JsLaunch> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let direct = |runner: JsRunner, args: &[&str]| {
        reports_results_and_ends(runner, args).then_some(JsLaunch::Runner(runner))
    };
    if let Some(runner) = runner_of(command) {
        return direct(runner, &args);
    }
    let program = command_basename(command);
    let is_package_manager = PACKAGE_MANAGERS.contains(&program);
    if !is_package_manager && !matches!(program, "npx" | "pnpx" | "bunx" | "node") {
        return None;
    }
    let mut words = args.iter().enumerate();
    while let Some((index, word)) = words.next() {
        if matches!(
            *word,
            "--filter" | "-F" | "-C" | "--dir" | "--prefix" | "--cwd" | "-w"
        ) {
            words.next();
            continue;
        }
        if word.starts_with('-') || matches!(*word, "exec" | "x" | "dlx") {
            continue;
        }
        if let Some(runner) = runner_of(word) {
            return direct(runner, args.get(index + 1..).unwrap_or_default());
        }
        if !is_package_manager || index > 0 {
            return None;
        }
        return match *word {
            "run" | "run-script" => args
                .get(1)
                .map(|script| JsLaunch::PackageScript(script.to_string())),
            // `bun test` is Bun's own runner.
            "test" | "t" if program != "bun" => Some(JsLaunch::PackageScript("test".to_string())),
            _ => None,
        };
    }
    None
}

/// The runner that a script starts, and whether arguments added to the script reach it.
pub fn script_runner(script: &str) -> Option<(JsRunner, bool)> {
    let words: Vec<&str> = script.split_whitespace().collect();
    let is_chain = |word: &str| matches!(word, "&&" | "||" | ";" | "|" | "&");
    let starts_command = |index: usize| {
        let Some(previous) = index.checked_sub(1).and_then(|index| words.get(index)) else {
            return true;
        };
        is_chain(previous)
            || previous.contains('=')
            || previous.starts_with('-')
            || matches!(
                *previous,
                "npx"
                    | "pnpx"
                    | "bunx"
                    | "npm"
                    | "pnpm"
                    | "yarn"
                    | "bun"
                    | "exec"
                    | "x"
                    | "dlx"
                    | "cross-env"
                    | "dotenv"
                    | "node"
                    | "c8"
                    | "nyc"
            )
    };
    let (index, runner) = words.iter().enumerate().find_map(|(index, word)| {
        Some((index, runner_of(word).filter(|_| starts_command(index))?))
    })?;
    let rest = words.get(index + 1..).unwrap_or_default();
    let end = rest.iter().position(|word| is_chain(word));
    let own_args = rest.get(..end.unwrap_or(rest.len())).unwrap_or_default();
    reports_results_and_ends(runner, own_args).then_some((runner, end.is_none()))
}

pub fn package_script_text(package_json: &str, script: &str) -> Option<String> {
    let package: Value = serde_json::from_str(package_json).ok()?;
    Some(package.get("scripts")?.get(script)?.as_str()?.to_string())
}

/// Makes the runner print every test, also when it runs several files.
fn verbose_args(runner: JsRunner, args: &[String]) -> Vec<String> {
    let chosen = args.iter().any(|arg| {
        arg == "--verbose"
            || ["--verbose=", "--reporter", "--silent"]
                .iter()
                .any(|flag| arg.starts_with(flag))
    });
    match runner {
        _ if chosen => Vec::new(),
        JsRunner::Jest => vec!["--verbose".to_string()],
        JsRunner::Vitest => vec!["--reporter=verbose".to_string()],
    }
}

pub fn with_verbose_reporter(command: &str, args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    if let Some(JsLaunch::Runner(runner)) = js_launch(command, args) {
        out.extend(verbose_args(runner, args));
    }
    out
}

/// The task that runs a script of `package.json`, once its text is known to start a runner.
pub fn script_task(task: &SpawnInTerminal, script: &str) -> Option<SpawnInTerminal> {
    let (runner, takes_args) = script_runner(script)?;
    let mut task = task.clone();
    if takes_args {
        let words: Vec<String> = script
            .split_whitespace()
            .map(str::to_string)
            .chain(task.args.iter().cloned())
            .collect();
        let verbose = verbose_args(runner, &words);
        if !verbose.is_empty() {
            let command = task.command.clone().unwrap_or_default();
            task.args = append_runner_args(&command, &task.args, verbose);
        }
    }
    Some(task)
}

/// npm, Yarn and Bun take a script's arguments after `--`. pnpm forwards the `--` to the script,
/// where it ends the test runner's options.
pub fn append_runner_args(command: &str, args: &[String], extra: Vec<String>) -> Vec<String> {
    let mut out = args.to_vec();
    if matches!(js_launch(command, args), Some(JsLaunch::PackageScript(_)))
        && command_basename(command) != "pnpm"
        && !args.iter().any(|arg| arg == "--")
    {
        out.push("--".to_string());
    }
    out.extend(extra);
    out
}

fn quoted(argument: &str) -> String {
    let plain = argument.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '/' | '.' | '-' | '_' | '=' | ':')
    });
    if plain && !argument.is_empty() {
        argument.to_string()
    } else {
        shell_single_quote(argument)
    }
}

fn without_flags(args: &[String], flags_with_value: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if flags_with_value.contains(&arg.as_str()) {
            args.next();
            continue;
        }
        let holds_value = arg
            .split_once('=')
            .is_some_and(|(flag, _)| flags_with_value.contains(&flag));
        // The files that a rerun names are patterns.
        if holds_value || arg == "--runTestsByPath" {
            continue;
        }
        out.push(arg.clone());
    }
    out
}

/// A file as the runner's argument: Vitest looks for the text, Jest takes a pattern. A script may
/// run either.
fn file_args(runner: Option<JsRunner>, file: &str) -> Vec<String> {
    let escaped = escape_regex_literal(file);
    let has_special_characters =
        file.contains(['(', ')', '[', ']', '{', '}', '+', '*', '?', '^', '$', '|']);
    match runner {
        _ if !has_special_characters => vec![quoted(file)],
        Some(JsRunner::Vitest) => vec![quoted(file)],
        Some(JsRunner::Jest) => vec![quoted(&escaped)],
        None => vec![quoted(file), quoted(&escaped)],
    }
}

/// Arguments that run only the tests at `paths` of the results.
pub fn selected_tests_args(
    command: &str,
    base_args: &[String],
    paths: &[Vec<String>],
) -> Option<Vec<String>> {
    let runner = match js_launch(command, base_args)? {
        JsLaunch::Runner(runner) => Some(runner),
        JsLaunch::PackageScript(_) => None,
    };
    let mut files: Vec<&str> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut projects: Vec<&str> = Vec::new();
    for path in paths {
        let Some(file) = path.first().filter(|file| !file.is_empty()) else {
            continue;
        };
        if !files.contains(&file.as_str()) {
            files.push(file);
        }
        let project = vitest_project(path);
        if let Some(project) = project
            && !projects.contains(&project)
        {
            projects.push(project);
        }
        // The runners match suites and test joined by a space. A title that holds the reporters'
        // own separator may have been split at it, so the separator is optional between names.
        let name = path
            .iter()
            .skip(if project.is_some() { 2 } else { 1 })
            .map(|name| escape_regex_literal(name))
            .collect::<Vec<_>>()
            .join(r" (?:[>\u203a] )?");
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if files.is_empty() {
        return None;
    }
    let mut flags = vec!["-t", "--testNamePattern"];
    if !projects.is_empty() {
        flags.push("--project");
    }
    let args = without_flags(base_args, &flags);
    let mut extra: Vec<String> = files
        .into_iter()
        .flat_map(|file| file_args(runner, file))
        .collect();
    // A file that failed as a whole has no name to filter by, and a filter would leave it out.
    if !names.iter().any(String::is_empty) {
        extra.push("-t".to_string());
        extra.push(shell_single_quote(&format!("^(?:{})$", names.join("|"))));
    }
    for project in projects {
        extra.push("--project".to_string());
        extra.push(quoted(project));
    }
    Some(append_runner_args(command, &args, extra))
}

/// The runner whose snapshot mismatch failed this test.
pub fn snapshot_runner(results: &TestResults, id: &str) -> Option<JsRunner> {
    static JEST_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"^\s*expect\(.*\)(?:\.(?:resolves|rejects))?\.(?:toMatch(?:Inline)?Snapshot|toThrowErrorMatching(?:Inline)?Snapshot)\(",
        )
        .ok()
    });
    static VITEST_RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^\s*(?:\w*Error: )?Snapshot `.*` mismatched\s*$").ok());
    let node = results.get(id)?;
    if !node.is_leaf() || node.own != Some(TestStatus::Failed) {
        return None;
    }
    node.output.iter().find_map(|line| {
        if JEST_RE.as_ref().is_some_and(|regex| regex.is_match(line)) {
            Some(JsRunner::Jest)
        } else if VITEST_RE.as_ref().is_some_and(|regex| regex.is_match(line)) {
            Some(JsRunner::Vitest)
        } else {
            None
        }
    })
}

/// The tests at or under `id` that failed because of a snapshot, and their runner.
pub fn snapshot_failures(results: &TestResults, id: &str) -> Option<(JsRunner, Vec<Vec<String>>)> {
    let mut runner = None;
    let mut paths = Vec::new();
    let mut pending = vec![id.to_string()];
    while let Some(id) = pending.pop() {
        let Some(node) = results.get(&id) else {
            continue;
        };
        if let Some(found) = snapshot_runner(results, &id) {
            runner = Some(found);
            paths.push(node.path.clone());
        }
        pending.extend(node.children.iter().rev().cloned());
    }
    Some((runner?, paths))
}

/// Arguments that rewrite the snapshots of the tests at `paths` only.
pub fn update_snapshots_args(
    command: &str,
    base_args: &[String],
    runner: JsRunner,
    paths: &[Vec<String>],
) -> Option<Vec<String>> {
    let mut args = selected_tests_args(command, base_args, paths)?;
    args.push("-u".to_string());
    if runner == JsRunner::Jest {
        // Jest's `-u` also deletes the snapshot files of tests that are gone, whatever the
        // filters, except under ignored test paths.
        let mut files: Vec<String> = Vec::new();
        for file in paths.iter().filter_map(|path| path.first()) {
            let file = file
                .trim_start_matches("./")
                .split(['/', '\\'])
                .map(escape_regex_literal)
                .collect::<Vec<_>>()
                .join(r"[\\/]");
            if !files.contains(&file) {
                files.push(file);
            }
        }
        args.push("--testPathIgnorePatterns".to_string());
        args.push(shell_single_quote(&format!(
            r"^(?!.*(?:^|[\\/])(?:{})$)",
            files.join("|")
        )));
    }
    Some(args)
}

/// Whether `file`, as the runner printed it, is the file at `path`.
pub fn is_result_file(cwd: Option<&Path>, file: &str, path: &Path) -> bool {
    let file = Path::new(file.strip_prefix("./").unwrap_or(file));
    match cwd {
        Some(cwd) => cwd.join(file) == path,
        None => path.ends_with(file),
    }
}

/// Statuses of the file's suites and tests, by their names from the outermost suite in.
pub fn file_statuses(
    results: &TestResults,
    cwd: Option<&Path>,
    path: &Path,
) -> Vec<(Vec<String>, TestStatus)> {
    results
        .all_nodes()
        .filter(|node| {
            node.path
                .first()
                .is_some_and(|file| is_result_file(cwd, file, path))
        })
        .filter_map(|node| {
            let names = node.path.get(
                if vitest_project(&node.path).is_some() {
                    2
                } else {
                    1
                }..,
            )?;
            let status = results.node_status(&node.id)?;
            (!names.is_empty()).then(|| (names.to_vec(), status))
        })
        .collect()
}

/// The last result of the test or suite that the source names `names`: failed when it failed for
/// one of its parameters.
pub fn status_of(statuses: &[(Vec<String>, TestStatus)], names: &[String]) -> Option<TestStatus> {
    let mut passed = None;
    for (result, status) in statuses {
        let matches = result.len() == names.len()
            && names
                .iter()
                .zip(result)
                .all(|(title, name)| title_matches(title, name));
        if !matches {
            continue;
        }
        match status {
            TestStatus::Failed => return Some(TestStatus::Failed),
            TestStatus::Passed => passed = Some(TestStatus::Passed),
            TestStatus::Running | TestStatus::Skipped => {}
        }
    }
    passed
}

/// Whether a title in the source, as in `adds %i to $total`, can be printed as `name`.
pub fn title_matches(title: &str, name: &str) -> bool {
    if title == name {
        return true;
    }
    let parts = title_parts(title);
    let [first, middle @ .., last] = parts.as_slice() else {
        return parts.first().is_some_and(|only| only == name);
    };
    let Some(mut rest) = name.strip_prefix(first.as_str()) else {
        return false;
    };
    for part in middle {
        let Some(at) = rest.find(part.as_str()) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last.as_str())
}

/// The fixed texts of a title around its parameters.
fn title_parts(title: &str) -> Vec<String> {
    static PARAMETER_RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\$\{[^}]*\}|\$[A-Za-z_][\w.]*|\$#|%[psdifjoOc#$]").ok());
    let unescape = |text: &str| {
        let mut out = String::with_capacity(text.len());
        let mut characters = text.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                out.extend(characters.next());
            } else {
                out.push(character);
            }
        }
        out.replace("%%", "%")
    };
    match PARAMETER_RE.as_ref() {
        Some(regex) => regex.split(title).map(unescape).collect(),
        None => vec![unescape(title)],
    }
}

/// The 1-based line of the test or suite called `names`, or of its closest suite.
pub fn find_test_line(source: &str, names: &[String]) -> Option<u32> {
    static TITLE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"\(\s*(?:'((?:[^'\\\n]|\\.)*)'|"((?:[^"\\\n]|\\.)*)"|`((?:[^`\\]|\\.)*)`)"#)
            .ok()
    });
    let regex = TITLE_RE.as_ref()?;
    let mut names = names.iter().peekable();
    let mut found = None;
    for captures in regex.captures_iter(source) {
        let Some(name) = names.peek() else {
            break;
        };
        let Some(title) = captures.iter().skip(1).flatten().next() else {
            continue;
        };
        if title_matches(title.as_str(), name) {
            found = Some(title.start());
            names.next();
        }
    }
    let line_breaks = source.get(..found?)?.matches('\n').count();
    u32::try_from(line_breaks + 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js_parser::tests::results;
    use pretty_assertions::assert_eq;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    fn launch(command_line: &str) -> Option<JsLaunch> {
        let words = strings(&command_line.split(' ').collect::<Vec<_>>());
        let (command, args) = words.split_first()?;
        js_launch(command, args)
    }

    #[test]
    fn recognizes_runs_of_every_package_manager() {
        for (command, runner) in [
            ("npm exec -- jest --runInBand a.test.js", JsRunner::Jest),
            ("npx vitest run", JsRunner::Vitest),
            ("pnpm exec vitest run", JsRunner::Vitest),
            ("pnpm --filter shop exec jest", JsRunner::Jest),
            ("pnpm vitest", JsRunner::Vitest),
            ("yarn jest", JsRunner::Jest),
            ("yarn exec -- vitest run", JsRunner::Vitest),
            ("bun x jest", JsRunner::Jest),
            ("bunx vitest run", JsRunner::Vitest),
            ("node node_modules/jest/bin/jest.js", JsRunner::Jest),
            ("./node_modules/.bin/vitest run", JsRunner::Vitest),
        ] {
            assert_eq!(launch(command), Some(JsLaunch::Runner(runner)), "{command}");
        }
        for (command, script) in [
            ("npm test", "test"),
            ("npm run test:unit", "test:unit"),
            ("pnpm run test", "test"),
            ("yarn test", "test"),
            ("bun run test", "test"),
        ] {
            assert_eq!(
                launch(command),
                Some(JsLaunch::PackageScript(script.into())),
                "{command}"
            );
        }
        for command in [
            "bun test",
            "npm install jest",
            "npx jest --watch",
            "npx vitest watch",
            "npx vitest bench",
            "npx vitest --ui",
            "npx eslint jest",
            "go test",
        ] {
            assert_eq!(launch(command), None, "{command}");
        }
    }

    #[test]
    fn finds_the_runner_of_a_script() {
        for (script, expected) in [
            ("jest", Some((JsRunner::Jest, true))),
            ("NODE_ENV=test jest --ci", Some((JsRunner::Jest, true))),
            ("cross-env CI=1 vitest run", Some((JsRunner::Vitest, true))),
            ("tsc && vitest run", Some((JsRunner::Vitest, true))),
            ("vitest run && eslint .", Some((JsRunner::Vitest, false))),
            (
                "node --experimental-vm-modules node_modules/jest/bin/jest.js",
                Some((JsRunner::Jest, true)),
            ),
            ("jest --watch", None),
            ("eslint jest", None),
            ("mocha", None),
        ] {
            assert_eq!(script_runner(script), expected, "{script}");
        }
        assert_eq!(
            package_script_text(r#"{"scripts":{"test":"jest"}}"#, "test").as_deref(),
            Some("jest")
        );
        assert_eq!(package_script_text("{}", "test"), None);
    }

    #[test]
    fn asks_for_every_test_unless_a_reporter_is_chosen() {
        assert_eq!(
            with_verbose_reporter("npm", &strings(&["exec", "--", "jest"])),
            ["exec", "--", "jest", "--verbose"]
        );
        assert_eq!(
            with_verbose_reporter("npx", &strings(&["vitest", "run"])),
            ["vitest", "run", "--reporter=verbose"]
        );
        for args in [
            ["vitest", "--reporter=dot"],
            ["jest", "--reporters=default"],
        ] {
            assert_eq!(with_verbose_reporter("npx", &strings(&args)), args);
        }
        for (command, args, script, expected) in [
            ("npm", vec!["test"], "jest", vec!["test", "--", "--verbose"]),
            (
                "pnpm",
                vec!["run", "test"],
                "vitest run",
                vec!["run", "test", "--reporter=verbose"],
            ),
            ("npm", vec!["test"], "jest && eslint .", vec!["test"]),
        ] {
            let task = SpawnInTerminal {
                command: Some(command.to_string()),
                args: strings(&args),
                ..Default::default()
            };
            assert_eq!(script_task(&task, script).expect("a runner").args, expected);
        }
    }

    #[test]
    fn runs_selected_tests_with_each_runner() {
        let path = strings(&["app/(auth)/login.test.ts", "login", "rejects x > 0"]);
        let name = r"'^(?:login (?:[>\u203a] )?rejects x > 0)$'";
        let selected = |command: &str, args: &[&str]| {
            selected_tests_args(command, &strings(args), std::slice::from_ref(&path))
                .expect("supported")
        };
        assert_eq!(
            selected("npx", &["vitest", "run", "-t", "\"old name\""]),
            ["vitest", "run", "'app/(auth)/login.test.ts'", "-t", name]
        );
        assert_eq!(
            selected("npx", &["jest", "--runTestsByPath", "\"/p/a.test.ts\""]),
            [
                "jest",
                "\"/p/a.test.ts\"",
                r"'app/\(auth\)/login\.test\.ts'",
                "-t",
                name
            ]
        );
        assert_eq!(
            selected("npm", &["run", "test"]),
            [
                "run",
                "test",
                "--",
                "'app/(auth)/login.test.ts'",
                r"'app/\(auth\)/login\.test\.ts'",
                "-t",
                name
            ]
        );
        assert_eq!(
            selected("pnpm", &["run", "test"])[2],
            "'app/(auth)/login.test.ts'"
        );

        let in_project = strings(&["a.test.ts", "|web ui|", "it's"]);
        assert_eq!(
            selected_tests_args("npx", &strings(&["vitest", "run"]), &[in_project]),
            Some(strings(&[
                "vitest",
                "run",
                "a.test.ts",
                "-t",
                r"'^(?:it'\''s)$'",
                "--project",
                "'web ui'"
            ]))
        );
        let whole_file = [strings(&["bad.test.ts"]), path.clone()];
        let args = selected_tests_args("npx", &strings(&["vitest", "run"]), &whole_file)
            .expect("supported");
        assert!(!args.contains(&"-t".to_string()));
    }

    #[test]
    fn updates_only_the_snapshots_that_failed() {
        for (fixture, expected) in [
            (
                include_str!("../fixtures/jest-snapshots.txt"),
                JsRunner::Jest,
            ),
            (
                include_str!("../fixtures/vitest-snapshots.txt"),
                JsRunner::Vitest,
            ),
        ] {
            let results = results(fixture);
            let file = results.roots.first().expect("a file");
            let (runner, paths) = snapshot_failures(&results, file).expect("snapshot failures");
            assert_eq!(runner, expected);
            let names: Vec<_> = paths.iter().map(|path| path[1..].join(" ")).collect();
            assert_eq!(
                names,
                ["cart file snap", "cart other snap", "cart inline snap"]
            );

            let args = update_snapshots_args("npx", &strings(&["jest"]), runner, &paths[..1])
                .expect("supported");
            assert_eq!(args.contains(&"-u".to_string()), true);
            assert_eq!(
                args.last()
                    .is_some_and(|arg| arg.contains(r"(?:a\.test\.js)$)")),
                runner == JsRunner::Jest
            );
        }
        for fixture in [
            include_str!("../fixtures/jest-obsolete-snapshots.txt"),
            include_str!("../fixtures/vitest-obsolete-snapshots.txt"),
        ] {
            let results = results(fixture);
            assert_eq!(snapshot_failures(&results, &results.roots[0]), None);
        }
        let resolves = results(include_str!("../fixtures/jest-resolves-snapshot.txt"));
        assert!(snapshot_failures(&resolves, &resolves.roots[0]).is_some());
    }

    #[test]
    fn matches_results_to_titles_with_parameters() {
        for (title, name, expected) in [
            ("adds", "adds", true),
            ("adds %i to %i", "adds 1 to 2", true),
            ("has $user.name", "has Ada", true),
            ("has ${count} items", "has 3 items", true),
            (r"can\'t", "can't", true),
            ("100%% of %s", "100% of it", true),
            ("adds %i", "removes 1", false),
            ("adds", "adds more", false),
        ] {
            assert_eq!(title_matches(title, name), expected, "{title} / {name}");
        }

        let results = results(
            "FAIL ./src/a.test.js
  cart
    ✓ adds 1
    ✕ adds 2
    ✓ empties
",
        );
        let cwd = Path::new("/p");
        let statuses = file_statuses(&results, Some(cwd), Path::new("/p/src/a.test.js"));
        let status = |names: &[&str]| status_of(&statuses, &strings(names));
        assert_eq!(status(&["cart"]), Some(TestStatus::Failed));
        assert_eq!(status(&["cart", "adds %i"]), Some(TestStatus::Failed));
        assert_eq!(status(&["cart", "empties"]), Some(TestStatus::Passed));
        assert_eq!(status(&["empties"]), None);
        assert!(file_statuses(&results, Some(cwd), Path::new("/p/b/src/a.test.js")).is_empty());
    }

    #[test]
    fn finds_the_line_of_a_test() {
        let source = r#"import { add } from "./add";
describe('cart', () => {
  it.each([[1], [2]])(
    "adds %i",
    (n) => {},
  );
  test(`empties`, () => {});
});
describe("other", () => { it("empties", () => {}); });
"#;
        let line = |names: &[&str]| find_test_line(source, &strings(names));
        assert_eq!(line(&["cart"]), Some(2));
        assert_eq!(line(&["cart", "adds 2"]), Some(4));
        assert_eq!(line(&["cart", "empties"]), Some(7));
        assert_eq!(line(&["other", "empties"]), Some(9));
        assert_eq!(line(&["other", "gone"]), Some(9));
        assert_eq!(line(&["nothing"]), None);
    }
}
