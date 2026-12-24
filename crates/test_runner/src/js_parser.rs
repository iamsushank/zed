//! Reads the default and verbose reporters of Jest and Vitest.

use collections::HashMap;
use regex::{Captures, Regex};
use std::sync::LazyLock;

use crate::types::{
    LocationResolve, TestEvent, TestLocation, TestOutputParser, TestStatus, parse_duration_ms,
};

const EXTENSION: &str = r"\.(?:[cm]?[jt]sx?|vue|svelte|astro)";
const MAX_CONSOLE_LINES: usize = 400;

struct Patterns {
    run: Regex,
    jest_file: Regex,
    vitest_fail_header: Regex,
    vitest_fail_file: Regex,
    vitest_file: Regex,
    vitest_bare_file: Regex,
    vitest_flat: Regex,
    jest_fail_header: Regex,
    vitest_console: Regex,
    location: Regex,
    jest_location: Regex,
    jest_summary: Regex,
    vitest_summary: Regex,
    duration_summary: Regex,
    trailing_duration: Regex,
    jest_snapshots: Regex,
    vitest_snapshots: Regex,
    snapshot_notes: Regex,
    suite_with_count: Regex,
    counts: Regex,
    loose_separator: Regex,
    word_at: Regex,
}

impl Patterns {
    fn new() -> Result<Self, regex::Error> {
        // A path in text that ends it may hold spaces and parentheses: `app/(auth)/a.test.ts`.
        let file = format!(r"[^\s>](?:[^>]*?[^\s>])?{EXTENSION}");
        let bare_file = format!(r"[^\s>(][^\s>]*?{EXTENSION}");
        // Vitest labels the files of a project: `|unit| src/a.test.ts`.
        let project = r"(?:\|([^|]+)\| )?";
        Ok(Self {
            run: Regex::new(r"^\s*(?:RUN|DEV)\s+v(\d+)\.")?,
            jest_file: Regex::new(&format!(
                r"^\s*(PASS|FAIL)\s+([^>]*\S{EXTENSION})(?:\s+\([^()]*\))?\s*$"
            ))?,
            vitest_fail_header: Regex::new(&format!(
                r"^\s*FAIL\s+{project}({file})\s+>\s+(.+?)\s*$"
            ))?,
            vitest_fail_file: Regex::new(&format!(r"^\s*FAIL\s+{project}({file})\s+\[ .+ \]\s*$"))?,
            vitest_file: Regex::new(&format!(
                r"^{project}({file}) \(\d+ tests?(?:\s*\|[^)]*)?\)"
            ))?,
            vitest_bare_file: Regex::new(&format!(r"^{project}({bare_file})(?:\s[^>]|\s?$)"))?,
            vitest_flat: Regex::new(&format!(r"^{project}({file})\s+>\s+(.+)$"))?,
            jest_fail_header: Regex::new(r"^\s*● (.+)$")?,
            vitest_console: Regex::new(&format!(
                r"^(?:stdout|stderr) \| {project}({file})(?:\s+>\s+(.+?))?\s*$"
            ))?,
            location: Regex::new(&format!(
                r"(?:\(|\s|^)(?:file://)?({bare_file}):(\d+):(\d+)"
            ))?,
            jest_location: Regex::new(&format!(
                r"\((?:file://)?([^()].*{EXTENSION}):(\d+):(\d+)\)$"
            ))?,
            jest_summary: Regex::new(r"^Tests:\s+(.+?)\s*$")?,
            vitest_summary: Regex::new(r"^\s*Tests\s+(.+?)\s+\((\d+)\)\s*$")?,
            duration_summary: Regex::new(r"^\s*(?:Time:|Duration)\s+([\d.]+\s*m?s)")?,
            trailing_duration: Regex::new(r"\s+\(?(\d+(?:\.\d+)?\s?m?s)\)?\s*$")?,
            jest_snapshots: Regex::new(r"^Snapshots:\s+(.+)$")?,
            vitest_snapshots: Regex::new(r"^\s+Snapshots\s+(.+)$")?,
            snapshot_notes: Regex::new(r"^(?:Snapshot Summary| › \d+ snapshots? )")?,
            suite_with_count: Regex::new(r"^(.+?) \(\d+\)$")?,
            counts: Regex::new(r"(\d+) (passed|failed|skipped|todo|pending)")?,
            loose_separator: Regex::new(r"\s+(?:>|›)\s+")?,
            word_at: Regex::new(r"\bat\b")?,
        })
    }
}

fn patterns() -> Option<&'static Patterns> {
    static PATTERNS: LazyLock<Option<Patterns>> = LazyLock::new(|| {
        Patterns::new()
            .inspect_err(|error| log::error!("invalid test output pattern: {error}"))
            .ok()
    });
    PATTERNS.as_ref()
}

fn mark_status(mark: char) -> Option<TestStatus> {
    match mark {
        '✓' | '✔' | '√' => Some(TestStatus::Passed),
        '✕' | '×' | '✗' | '✖' => Some(TestStatus::Failed),
        '○' | '↓' | '⊘' | '✎' => Some(TestStatus::Skipped),
        _ => None,
    }
}

fn group<'a>(captures: &Captures<'a>, index: usize) -> Option<&'a str> {
    captures.get(index).map(|found| found.as_str())
}

/// The node of a test file: its path, then the project when the run names projects.
fn file_node(file: &str, project: Option<&str>) -> Vec<String> {
    let mut node = vec![file.to_string()];
    node.extend(project.map(|project| format!("|{project}|")));
    node
}

/// The Vitest project of a result's path, if the run named one.
pub fn vitest_project(path: &[String]) -> Option<&str> {
    let project = path.get(1)?.strip_prefix('|')?.strip_suffix('|')?;
    (!project.is_empty() && !project.contains('|')).then_some(project)
}

/// Jest prints a project's display name before the path: what precedes the path's first folder.
fn jest_file(text: &str) -> &str {
    let before_folder = text.find('/').map_or(text, |folder| &text[..folder]);
    match before_folder.rfind(' ') {
        Some(space) => &text[space + 1..],
        None => text,
    }
}

/// Console output of a Vitest test, printed before the line that tells the file's project.
struct ConsoleBlock {
    file: String,
    title: Option<String>,
    lines: Vec<String>,
    node: Option<Vec<String>>,
}

/// Titles of one file. Reporters join suites and test by a separator that a title may hold
/// itself: the tree of a file's tests tells where each name ends.
struct Titles {
    node: Vec<String>,
    separator: &'static str,
    paths: HashMap<String, Vec<String>>,
    /// Tests whose suites weren't printed.
    lone: Vec<String>,
}

impl Titles {
    /// The path of a test whose names are known, or the one its title was given before.
    fn named(&mut self, names: Vec<String>) -> Vec<String> {
        let title = names.join(self.separator);
        let node = &self.node;
        self.paths
            .entry(title)
            .or_insert_with(|| node.iter().cloned().chain(names).collect())
            .clone()
    }

    fn titled(&mut self, title: &str) -> Vec<String> {
        if let Some(known) = self.paths.get(title) {
            return known.clone();
        }
        let suites_and_test = self.lone.iter().find_map(|name| {
            let suites = title.strip_suffix(name.as_str())?;
            Some((suites.strip_suffix(self.separator)?, name.clone()))
        });
        let names = match suites_and_test {
            Some((suites, name)) => suites
                .split(self.separator)
                .map(str::to_string)
                .chain([name])
                .collect(),
            None => title.split(self.separator).map(str::to_string).collect(),
        };
        self.named(names)
    }
}

struct Describe {
    indent: usize,
    name: String,
}

#[derive(Default)]
pub struct JsTestParser {
    /// Vitest's major version, 0 for Jest. From 4 on a file's tests are printed as a tree.
    vitest: u32,
    jest: bool,
    /// The node of the file whose tests the next lines are.
    file: Option<Vec<String>>,
    describes: Vec<Describe>,
    in_verbose_block: bool,
    failure: Option<Vec<String>>,
    location_found: bool,
    in_console: bool,
    /// The Vitest `stdout | …` blocks that are not reported yet, the open one last.
    consoles: Vec<ConsoleBlock>,
    titles: HashMap<Vec<String>, Titles>,
}

impl JsTestParser {
    pub fn new() -> Self {
        Self::default()
    }

    fn titles_of(&mut self, node: &[String]) -> &mut Titles {
        let separator = if self.jest { " › " } else { " > " };
        self.titles.entry(node.to_vec()).or_insert_with(|| Titles {
            node: node.to_vec(),
            separator,
            paths: HashMap::default(),
            lone: Vec::new(),
        })
    }

    fn start_failure(&mut self, path: Vec<String>) {
        self.failure = Some(path);
        self.location_found = false;
    }

    fn locate(&mut self, patterns: &Patterns, line: &str, events: &mut Vec<TestEvent>) -> bool {
        if self.location_found {
            return false;
        }
        let Some(failure) = &self.failure else {
            return false;
        };
        let Some(location) = failure
            .first()
            .and_then(|file| location_in(patterns, line, file))
        else {
            return false;
        };
        self.location_found = true;
        events.push(TestEvent::Location {
            path: failure.clone(),
            location,
        });
        true
    }

    /// The console output of `node`'s file is its tests'.
    fn claim_consoles(&mut self, node: &[String]) {
        for console in &mut self.consoles {
            if console.node.is_none() && node.first() == Some(&console.file) {
                console.node = Some(node.to_vec());
            }
        }
    }

    /// Reports the claimed console output: the file's tests have all been printed.
    fn flush_consoles(&mut self, events: &mut Vec<TestEvent>) {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.consoles)
            .into_iter()
            .partition(|console| console.node.is_some());
        self.consoles = waiting;
        for console in ready {
            let Some(node) = console.node else {
                continue;
            };
            let path = match &console.title {
                Some(title) => self.titles_of(&node).titled(title),
                None => node,
            };
            events.extend(console.lines.into_iter().map(|line| TestEvent::Output {
                path: path.clone(),
                line,
                failure: false,
            }));
        }
    }

    fn flush_all_consoles(&mut self, events: &mut Vec<TestEvent>) {
        for console in &mut self.consoles {
            if console.node.is_none() {
                console.node = Some(vec![console.file.clone()]);
            }
        }
        self.flush_consoles(events);
    }

    fn start_file(&mut self, node: Vec<String>, events: &mut Vec<TestEvent>) {
        self.flush_consoles(events);
        self.claim_consoles(&node);
        self.file = Some(node);
        self.describes.clear();
        self.failure = None;
    }

    fn close_describes(&mut self, indent: usize) {
        while self
            .describes
            .last()
            .is_some_and(|describe| describe.indent >= indent)
        {
            self.describes.pop();
        }
    }

    fn open_describe(&mut self, indent: usize, name: &str) {
        self.close_describes(indent);
        self.describes.push(Describe {
            indent,
            name: name.to_string(),
        });
    }

    fn feed_marked(
        &mut self,
        patterns: &Patterns,
        status: TestStatus,
        indent: usize,
        text: &str,
        events: &mut Vec<TestEvent>,
    ) {
        let duration_ms = trailing_duration(patterns, text);
        let body = patterns.trailing_duration.replace(text, "").into_owned();
        // A test's title may look like a file's line: tests are indented more.
        if indent <= 1 {
            let file_line = patterns
                .vitest_file
                .captures(&body)
                .or_else(|| patterns.vitest_bare_file.captures(&body));
            if let Some(captures) = file_line
                && let Some(file) = group(&captures, 2)
            {
                let node = file_node(file, group(&captures, 1));
                self.start_file(node.clone(), events);
                events.push(TestEvent::Result {
                    path: node,
                    status,
                    duration_ms,
                });
                return;
            }
            if let Some(captures) = patterns.vitest_flat.captures(&body)
                && let (Some(file), Some(title)) = (group(&captures, 2), group(&captures, 3))
            {
                let node = file_node(file, group(&captures, 1));
                self.claim_consoles(&node);
                self.flush_consoles(events);
                let path = self.titles_of(&node).titled(title);
                events.push(TestEvent::Result {
                    path,
                    status,
                    duration_ms,
                });
                return;
            }
        }
        self.close_describes(indent);
        let file = self.file.clone();
        if let Some(file) = &file
            && self.vitest >= 4
        {
            // The tree reporter prints `✓ suite (2)`. A test that ran ends with its duration.
            if duration_ms.is_none()
                && let Some(captures) = patterns.suite_with_count.captures(&body)
                && let Some(name) = group(&captures, 1)
            {
                self.open_describe(indent, name);
                return;
            }
            // Vitest 4's default reporter leaves suites out: a failed test's details name them.
            if indent > 3 && self.describes.is_empty() {
                self.titles_of(file).lone.push(body.clone());
                if status == TestStatus::Failed {
                    return;
                }
            }
        }
        let mut names: Vec<String> = self
            .describes
            .iter()
            .map(|describe| describe.name.clone())
            .collect();
        if self.jest || self.vitest >= 4 || !self.describes.is_empty() {
            let name = if self.jest && status == TestStatus::Skipped {
                body.strip_prefix("skipped ")
                    .or_else(|| body.strip_prefix("todo "))
                    .unwrap_or(&body)
            } else {
                &body
            };
            names.push(name.to_string());
        } else if self.vitest > 0 {
            names.extend(body.split(" > ").map(str::to_string));
        } else {
            names.extend(patterns.loose_separator.split(&body).map(str::to_string));
        }
        let path = match &file {
            Some(file) => self.titles_of(file).named(names),
            None => names,
        };
        events.push(TestEvent::Result {
            path,
            status,
            duration_ms,
        });
    }

    fn feed_line(&mut self, patterns: &Patterns, raw: &str, events: &mut Vec<TestEvent>) {
        let line = raw.trim_end();

        if self.in_console {
            if line.is_empty() {
                self.in_console = false;
            } else if let Some(console) = self.consoles.last_mut()
                && console.lines.len() < MAX_CONSOLE_LINES
            {
                console.lines.push(raw.to_string());
            }
            return;
        }
        if let Some(captures) = patterns.vitest_console.captures(line)
            && let Some(file) = group(&captures, 2)
        {
            self.consoles.push(ConsoleBlock {
                file: file.to_string(),
                title: group(&captures, 3).map(str::to_string),
                lines: Vec::new(),
                node: group(&captures, 1).map(|project| file_node(file, Some(project))),
            });
            self.in_console = true;
            return;
        }
        if let Some(captures) = patterns.run.captures(line) {
            self.vitest = group(&captures, 1)
                .and_then(|version| version.parse().ok())
                .unwrap_or(0);
            return;
        }
        if let Some(captures) = patterns.jest_file.captures(line)
            && let (Some(outcome), Some(file)) = (group(&captures, 1), group(&captures, 2))
        {
            self.jest = true;
            let node = vec![jest_file(file).to_string()];
            self.start_file(node.clone(), events);
            self.in_verbose_block = true;
            events.push(TestEvent::Result {
                path: node,
                status: if outcome == "PASS" {
                    TestStatus::Passed
                } else {
                    TestStatus::Failed
                },
                duration_ms: None,
            });
            return;
        }
        // Vitest's separators (`⎯⎯ Failed Tests 1 ⎯⎯`, `⎯⎯[1/2]⎯`) end a failure's details.
        if line.trim_start().starts_with('⎯') {
            self.failure = None;
            self.flush_consoles(events);
            return;
        }
        if let Some(captures) = patterns.vitest_fail_header.captures(line)
            && let (Some(file), Some(title)) = (group(&captures, 2), group(&captures, 3))
        {
            self.flush_consoles(events);
            let path = self
                .titles_of(&file_node(file, group(&captures, 1)))
                .titled(title);
            events.push(TestEvent::Result {
                path: path.clone(),
                status: TestStatus::Failed,
                duration_ms: None,
            });
            self.start_failure(path);
            return;
        }
        if let Some(captures) = patterns.vitest_fail_file.captures(line)
            && let Some(file) = group(&captures, 2)
        {
            self.flush_consoles(events);
            let node = file_node(file, group(&captures, 1));
            events.push(TestEvent::Result {
                path: node.clone(),
                status: TestStatus::Failed,
                duration_ms: None,
            });
            self.start_failure(node);
            return;
        }
        if let Some(captures) = patterns.jest_summary.captures(line) {
            events.push(summary(patterns, group(&captures, 1).unwrap_or_default()));
            self.failure = None;
            return;
        }
        if let Some(captures) = patterns.vitest_summary.captures(line) {
            self.flush_all_consoles(events);
            events.push(summary(patterns, group(&captures, 1).unwrap_or_default()));
            self.failure = None;
            return;
        }
        if let Some(captures) = patterns
            .jest_snapshots
            .captures(line)
            .or_else(|| patterns.vitest_snapshots.captures(line))
        {
            self.failure = None;
            events.push(TestEvent::Snapshots {
                text: group(&captures, 1).unwrap_or_default().to_string(),
            });
            return;
        }
        if self.jest && patterns.snapshot_notes.is_match(line) {
            self.failure = None;
            self.in_verbose_block = false;
            return;
        }
        if let Some(captures) = patterns.duration_summary.captures(line) {
            events.push(TestEvent::Summary {
                passed: None,
                failed: None,
                skipped: None,
                duration_ms: group(&captures, 1).and_then(parse_duration_ms),
            });
            return;
        }

        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let marked = trimmed
            .chars()
            .next()
            .and_then(|mark| Some((mark, trimmed[mark.len_utf8()..].strip_prefix(' ')?)));

        if let Some(('❯' | '→', body)) = marked {
            // Either ` ❯ src/a.test.ts:5:13`, a failure's place, or a file or suite with failures.
            if self.locate(patterns, body, events) {
                return;
            }
            if let Some(captures) = patterns.vitest_file.captures(body)
                && let Some(file) = group(&captures, 2)
            {
                let node = file_node(file, group(&captures, 1));
                self.start_file(node.clone(), events);
                events.push(TestEvent::Result {
                    path: node,
                    status: TestStatus::Failed,
                    duration_ms: trailing_duration(patterns, body),
                });
                return;
            }
            if let Some(failure) = &self.failure {
                events.push(failure_output(failure, raw));
            } else if self.file.is_some()
                && let Some(captures) = patterns.suite_with_count.captures(body)
                && let Some(name) = group(&captures, 1)
            {
                self.open_describe(indent, name);
            }
            return;
        }
        if let Some((mark, body)) = marked
            && let Some(status) = mark_status(mark)
        {
            self.feed_marked(patterns, status, indent, body, events);
            return;
        }
        if let Some(captures) = patterns.jest_fail_header.captures(line)
            && let Some(title) = group(&captures, 1)
        {
            let file = self.file.clone();
            if title == "Console" || title.starts_with("Test suite failed to run") {
                if let Some(file) = file {
                    self.start_failure(file);
                }
            } else {
                let path = match &file {
                    Some(file) => self.titles_of(file).titled(title),
                    None => title.split(" › ").map(str::to_string).collect(),
                };
                events.push(TestEvent::Result {
                    path: path.clone(),
                    status: TestStatus::Failed,
                    duration_ms: None,
                });
                self.start_failure(path);
            }
            self.in_verbose_block = false;
            return;
        }
        if self.in_verbose_block
            && self.file.is_some()
            && !trimmed.is_empty()
            && indent > 0
            && self.failure.is_none()
        {
            self.open_describe(indent, trimmed);
            return;
        }
        if trimmed.is_empty() {
            self.in_verbose_block = false;
        }
        if let Some(failure) = &self.failure {
            events.push(failure_output(failure, raw));
            if !line.contains("node_modules") && patterns.word_at.is_match(line) {
                self.locate(patterns, line, events);
            }
        }
    }
}

impl TestOutputParser for JsTestParser {
    fn feed(&mut self, line: &str) -> Vec<TestEvent> {
        let mut events = Vec::new();
        if let Some(patterns) = patterns() {
            self.feed_line(patterns, line, &mut events);
        }
        events
    }

    fn end(&mut self) -> Vec<TestEvent> {
        let mut events = Vec::new();
        self.flush_all_consoles(&mut events);
        events
    }
}

fn failure_output(path: &[String], line: &str) -> TestEvent {
    TestEvent::Output {
        path: path.to_vec(),
        line: line.to_string(),
        failure: true,
    }
}

fn summary(patterns: &Patterns, text: &str) -> TestEvent {
    let (mut passed, mut failed, mut skipped) = (None, None, None);
    for captures in patterns.counts.captures_iter(text) {
        let Some(count) = group(&captures, 1).and_then(|count| count.parse::<usize>().ok()) else {
            continue;
        };
        match group(&captures, 2) {
            Some("passed") => passed = Some(count),
            Some("failed") => failed = Some(count),
            _ => skipped = Some(skipped.unwrap_or(0) + count),
        }
    }
    TestEvent::Summary {
        passed,
        failed,
        skipped,
        duration_ms: None,
    }
}

fn trailing_duration(patterns: &Patterns, body: &str) -> Option<f64> {
    let captures = patterns.trailing_duration.captures(body)?;
    parse_duration_ms(group(&captures, 1)?)
}

/// The place a stack line names. `file` is the failing test's: its path may hold spaces.
fn location_in(patterns: &Patterns, line: &str, file: &str) -> Option<TestLocation> {
    let own_place = line.find(&format!("{file}:")).and_then(|start| {
        let preceded = line[..start]
            .chars()
            .next_back()
            .is_none_or(|character| character.is_whitespace() || character == '(');
        let mut numbers = line[start + file.len()..].split(':').skip(1).map(|text| {
            let digits = text
                .find(|character: char| !character.is_ascii_digit())
                .unwrap_or(text.len());
            text[..digits].parse::<u32>().ok()
        });
        let line_number = numbers.next()??;
        let column = numbers.next()??;
        preceded.then_some((line_number, column))
    });
    if let Some((line_number, column)) = own_place {
        return Some(TestLocation {
            path: file.to_string(),
            line: Some(line_number),
            col: Some(column),
            resolve: LocationResolve::Path,
        });
    }
    let captures = patterns
        .jest_location
        .captures(line)
        .or_else(|| patterns.location.captures(line))?;
    let path = group(&captures, 1)?;
    // Jest misprints absolute paths with parentheses: `/p/app/(auth)../../../login.test.js`.
    if path.contains(")../") {
        return None;
    }
    Some(TestLocation {
        path: path.to_string(),
        line: group(&captures, 2)?.parse().ok(),
        col: group(&captures, 3)?.parse().ok(),
        resolve: LocationResolve::Path,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::types::TestResults;
    use pretty_assertions::assert_eq;

    pub(crate) fn results(text: &str) -> TestResults {
        let mut parser = JsTestParser::new();
        let mut results = TestResults::new();
        for line in text.lines() {
            results.apply(&parser.feed(line));
        }
        results.apply(&parser.end());
        results
    }

    fn own(results: &TestResults, path: &[&str]) -> Option<TestStatus> {
        results.get(&path.join("\0")).and_then(|node| node.own)
    }

    fn place(results: &TestResults, path: &[&str]) -> Option<(String, Option<u32>, Option<u32>)> {
        let location = results.get(&path.join("\0"))?.location.clone()?;
        Some((location.path, location.line, location.col))
    }

    const DETAILS: &str = "
⎯⎯⎯⎯⎯⎯⎯ Failed Tests 4 ⎯⎯⎯⎯⎯⎯⎯

 FAIL  my dir/some file.test.ts > a > b > c > spaces
AssertionError: expected 1 to be 4 // Object.is equality
 ❯ my dir/some file.test.ts:2:80

⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[1/4]⎯

 FAIL  my dir/some file.test.ts > a > x › y
AssertionError: expected 1 to be 5 // Object.is equality
 ❯ my dir/some file.test.ts:2:127

⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[2/4]⎯

 FAIL  app/(auth)/login.test.ts > login > rejects x > 0
AssertionError: expected 1 to be 2 // Object.is equality
 ❯ app/(auth)/login.test.ts:2:87

⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[3/4]⎯

 FAIL  app/[id]/page.test.ts > top > level
AssertionError: expected 1 to be 3 // Object.is equality
 ❯ app/[id]/page.test.ts:2:37

⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[4/4]⎯


 Test Files  3 failed | 1 passed (4)
      Tests  4 failed | 5 passed (9)
   Duration  184ms (transform 57ms)
";

    const VITEST_5: &str = " RUN  v5.0.5 /p

 ✓ lib/login.test.ts (2 tests) 1ms
stdout | app/(auth)/login.test.ts > login > rejects x > 0
hello

 ❯ app/[id]/page.test.ts (2 tests | 1 failed) 3ms
   × top > level 3ms
   ✓ plain 0ms
 ❯ app/(auth)/login.test.ts (2 tests | 1 failed) 4ms
   ❯ login (2)
     × rejects x > 0 3ms
     ✓ ok 0ms
 ❯ my dir/some file.test.ts (3 tests | 2 failed) 4ms
   ❯ a (3)
     ❯ b > c (1)
       × spaces 3ms
     × x › y 0ms
     ✓ fine 0ms
";

    #[test]
    fn reads_the_vitest_5_tree() {
        let results = results(&format!("{VITEST_5}{DETAILS}"));
        let mut files = results.roots.clone();
        files.sort();
        assert_eq!(
            files,
            [
                "app/(auth)/login.test.ts",
                "app/[id]/page.test.ts",
                "lib/login.test.ts",
                "my dir/some file.test.ts",
            ]
        );
        let titles: [(&[&str], u32); 4] = [
            (&["app/[id]/page.test.ts", "top > level"], 37),
            (&["app/(auth)/login.test.ts", "login", "rejects x > 0"], 87),
            (&["my dir/some file.test.ts", "a", "b > c", "spaces"], 80),
            (&["my dir/some file.test.ts", "a", "x › y"], 127),
        ];
        assert_eq!(
            results.failed_test_paths(),
            titles.map(|(path, _)| path.to_vec())
        );
        for (path, column) in titles {
            assert_eq!(
                place(&results, path),
                Some((path[0].to_string(), Some(2), Some(column)))
            );
        }
        let output = &results
            .get("app/(auth)/login.test.ts\0login\0rejects x > 0")
            .expect("failed test")
            .output;
        assert_eq!(output[0], "hello");
        assert!(output[1].starts_with("AssertionError: expected 1 to be 2"));
        let counts = results.counts();
        assert_eq!((counts.failed, counts.passed), (4, 5));
        assert_eq!(
            own(&results, &["lib/login.test.ts"]),
            Some(TestStatus::Passed)
        );
        assert_eq!(results.summary.duration_ms, Some(184.0));
    }

    #[test]
    fn details_printed_first_name_the_same_tests() {
        let results = results(&format!(" RUN  v5.0.5 /p\n{DETAILS}{VITEST_5}{DETAILS}"));
        assert_eq!(results.failed_test_paths().len(), 4);
    }

    #[test]
    fn vitest_4_takes_missing_suites_from_the_details() {
        let results = results(
            " RUN  v4.0.8 /p

 ❯ app/(auth)/login.test.ts (2 tests | 1 failed) 3ms
     × rejects x > 0 3ms
     ✓ ok 0ms

 FAIL  app/(auth)/login.test.ts > login > rejects x > 0
AssertionError: expected 1 to be 2
",
        );
        assert_eq!(
            results.failed_test_paths(),
            [["app/(auth)/login.test.ts", "login", "rejects x > 0"]]
        );
    }

    #[test]
    fn reads_passing_suites_verbose_lines_and_vitest_3() {
        let tree = results(
            " RUN  v5.0.5 /p

 ✓ lib/login.test.ts (2 tests) 1ms
   ✓ login (2)
     ✓ rejects x > 0 0ms
     ✓ ok (2) 0ms
",
        );
        assert_eq!(
            own(&tree, &["lib/login.test.ts", "login", "ok (2)"]),
            Some(TestStatus::Passed)
        );
        assert_eq!(tree.counts().passed, 2);

        let verbose = results(
            " RUN  v5.0.5 /p

 × my dir/some file.test.ts > a > fine 1ms
 ✓ app/(auth)/login.test.ts > login > ok 0ms
 ↓ app/(auth)/login.test.ts > login > later
",
        );
        assert_eq!(
            own(&verbose, &["my dir/some file.test.ts", "a", "fine"]),
            Some(TestStatus::Failed)
        );
        assert_eq!(
            own(&verbose, &["app/(auth)/login.test.ts", "login", "ok"]),
            Some(TestStatus::Passed)
        );
        assert_eq!(
            own(&verbose, &["app/(auth)/login.test.ts", "login", "later"]),
            Some(TestStatus::Skipped)
        );

        let vitest_3 = results(
            " RUN  v3.2.4 /p

 ❯ app/(auth)/login.test.ts (2 tests | 1 failed) 4ms
   × login > x › y 3ms
   ✓ login > ok 0ms

 FAIL  app/(auth)/login.test.ts > login > x › y
AssertionError: expected 1 to be 2
",
        );
        assert_eq!(
            vitest_3.failed_test_paths(),
            [["app/(auth)/login.test.ts", "login", "x › y"]]
        );
    }

    #[test]
    fn gives_a_file_that_cannot_be_loaded_its_error() {
        let results = results(
            " RUN  v5.0.5 /p

 ❯ app/(auth)/bad.test.ts (0 test)

⎯⎯⎯⎯⎯⎯ Failed Suites 1 ⎯⎯⎯⎯⎯⎯⎯

 FAIL  app/(auth)/bad.test.ts [ app/(auth)/bad.test.ts ]
Error: Cannot find module './nope'
 ❯ app/(auth)/bad.test.ts:1:1
",
        );
        assert_eq!(results.failed_test_paths(), [["app/(auth)/bad.test.ts"]]);
        assert_eq!(
            results.node_output("app/(auth)/bad.test.ts"),
            ["Error: Cannot find module './nope'"]
        );
    }

    #[test]
    fn keeps_the_runs_of_vitest_projects_apart() {
        let results = results(
            " RUN  v5.0.5 /p

 ✓ |unit| lib/login.test.ts (2 tests) 1ms
 ❯ |web ui| lib/login.test.ts (2 tests | 1 failed) 1ms
   ❯ login (2)
     × ok 3ms
stdout | app/(auth)/login.test.ts > login > rejects x > 0
hello

 ❯ |web ui| app/(auth)/login.test.ts (2 tests | 1 failed) 4ms
   ❯ login (2)
     × rejects x > 0 3ms

 FAIL  |web ui| lib/login.test.ts > login > ok
AssertionError: expected 1 to be 9
 ❯ lib/login.test.ts:2:8
",
        );
        assert_eq!(
            own(&results, &["lib/login.test.ts", "|unit|"]),
            Some(TestStatus::Passed)
        );
        let failed = results.failed_test_paths();
        assert_eq!(
            failed,
            [
                ["lib/login.test.ts", "|web ui|", "login", "ok"],
                [
                    "app/(auth)/login.test.ts",
                    "|web ui|",
                    "login",
                    "rejects x > 0"
                ],
            ]
        );
        assert_eq!(vitest_project(&failed[0]), Some("web ui"));
        assert_eq!(
            results.node_output(&TestResults::node_id(&failed[1])),
            ["hello"]
        );
    }

    #[test]
    fn reads_jest_files_and_titles() {
        let results = results(
            "FAIL app/[id]/page.test.js
  ✕ top > level (1 ms)
  ✓ plain

  ● top > level

    expect(received).toBe(expected) // Object.is equality

      at Object.toBe (app/[id]/page.test.js:2:37)

FAIL app/(auth)/login.test.js (5.2 s)
  login
    ✕ rejects x > 0 (2 ms)
    ✓ ok
    ○ skipped later
    ✎ todo write it

  ● login › rejects x > 0

    expect(received).toBe(expected) // Object.is equality

      at Object.toBe (app/(auth)/login.test.js:2:87)

FAIL src/some file.test.js
  a
    ✕ x › y
    ✓ fine
    b > c
      ✕ spaces

  ● a › x › y

    expect(received).toBe(expected) // Object.is equality

      at Object.toBe (src/some file.test.js:2:127)

  ● a › b > c › spaces

    expect(received).toBe(expected) // Object.is equality

      at Object.toBe (/p/(auth)../../../../../src/some file.test.js:2:80)

PASS lib/login.test.js
  login
    ✓ rejects x > 0
    ✓ ok

Test Suites: 3 failed, 1 passed, 4 total
Tests:       4 failed, 1 skipped, 1 todo, 5 passed, 11 total
Time:        0.149 s, estimated 1 s
",
        );
        let titles: [&[&str]; 4] = [
            &["app/[id]/page.test.js", "top > level"],
            &["app/(auth)/login.test.js", "login", "rejects x > 0"],
            &["src/some file.test.js", "a", "x › y"],
            &["src/some file.test.js", "a", "b > c", "spaces"],
        ];
        assert_eq!(results.failed_test_paths(), titles.map(<[&str]>::to_vec));
        assert_eq!(
            place(&results, titles[1]),
            Some(("app/(auth)/login.test.js".into(), Some(2), Some(87)))
        );
        assert_eq!(
            place(&results, titles[2]).map(|(path, ..)| path).as_deref(),
            Some("src/some file.test.js")
        );
        assert_eq!(place(&results, titles[3]), None);
        for skipped in ["later", "write it"] {
            assert_eq!(
                own(&results, &["app/(auth)/login.test.js", "login", skipped]),
                Some(TestStatus::Skipped)
            );
        }
        let counts = results.counts();
        assert_eq!((counts.failed, counts.passed, counts.skipped), (4, 5, 2));
    }

    #[test]
    fn leaves_out_jest_display_names_and_console_headers() {
        let named = results(
            "PASS unit lib/login.test.js\nFAIL web ui app/(auth)/login.test.js\n  ● login › fails\n",
        );
        assert_eq!(
            named.roots,
            ["lib/login.test.js", "app/(auth)/login.test.js"]
        );
        let console = results(
            "PASS lib/login.test.js
  ● Console

    console.log
      hello

Tests:       2 passed, 2 total
",
        );
        assert!(console.failed_test_paths().is_empty());
        assert_eq!(
            own(&console, &["lib/login.test.js"]),
            Some(TestStatus::Passed)
        );
    }

    #[test]
    fn reads_snapshot_summaries() {
        for (fixture, snapshots, failed) in [
            (
                include_str!("../fixtures/jest-snapshots.txt"),
                "3 failed, 3 total",
                4,
            ),
            (
                include_str!("../fixtures/jest-obsolete-snapshots.txt"),
                "1 obsolete, 3 passed, 3 total",
                1,
            ),
            (
                include_str!("../fixtures/jest-resolves-snapshot.txt"),
                "1 failed, 1 file obsolete, 1 total",
                1,
            ),
            (
                include_str!("../fixtures/vitest-snapshots.txt"),
                "3 failed",
                4,
            ),
            (
                include_str!("../fixtures/vitest-obsolete-snapshots.txt"),
                "1 obsolete",
                1,
            ),
        ] {
            let results = results(fixture);
            assert_eq!(results.snapshots.as_deref(), Some(snapshots));
            assert_eq!(results.counts().failed, failed);
            assert_eq!(results.failed_test_paths().len(), failed);
        }
    }
}
