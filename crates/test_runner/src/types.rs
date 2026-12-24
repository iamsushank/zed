use collections::HashMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

pub const MAX_RECENT_RUNS: usize = 5;
const OUTPUT_HEAD_LINES: usize = 100;
const OUTPUT_TAIL_LINES: usize = 300;
const PATH_SEP: &str = "\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Running,
    Passed,
    Failed,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestFramework {
    Go,
    Cargo,
    /// Jest or Vitest, started directly or by a script of `package.json`.
    JavaScript,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationResolve {
    Path,
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestLocation {
    pub path: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
    pub resolve: LocationResolve,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestEvent {
    Start {
        path: Vec<String>,
    },
    Result {
        path: Vec<String>,
        status: TestStatus,
        duration_ms: Option<f64>,
    },
    Location {
        path: Vec<String>,
        location: TestLocation,
    },
    Output {
        path: Vec<String>,
        line: String,
        failure: bool,
    },
    Move {
        from: Vec<String>,
        into: Vec<String>,
    },
    Summary {
        passed: Option<usize>,
        failed: Option<usize>,
        skipped: Option<usize>,
        duration_ms: Option<f64>,
    },
    /// The runner's own summary of the snapshots it compared.
    Snapshots {
        text: String,
    },
}

pub trait TestOutputParser: Send {
    fn feed(&mut self, line: &str) -> Vec<TestEvent>;
    fn end(&mut self) -> Vec<TestEvent> {
        Vec::new()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestCounts {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub running: usize,
    pub total: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestSummary {
    pub passed: Option<usize>,
    pub failed: Option<usize>,
    pub skipped: Option<usize>,
    pub duration_ms: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct TestNode {
    pub id: String,
    pub name: String,
    pub path: Vec<String>,
    pub children: Vec<String>,
    pub own: Option<TestStatus>,
    pub duration_ms: Option<f64>,
    pub location: Option<TestLocation>,
    pub output: Vec<String>,
    pub failure_lines: usize,
    pub omitted_lines: usize,
}

impl TestNode {
    fn new(id: String, path: Vec<String>) -> Self {
        let name = path.last().cloned().unwrap_or_default();
        Self {
            id,
            name,
            path,
            children: Vec::new(),
            own: None,
            duration_ms: None,
            location: None,
            output: Vec::new(),
            failure_lines: 0,
            omitted_lines: 0,
        }
    }

    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    fn trim_output(&mut self) {
        let has_marker = self.omitted_lines > 0;
        let marker_slot = usize::from(has_marker);
        let available = self
            .output
            .len()
            .saturating_sub(self.failure_lines)
            .saturating_sub(OUTPUT_HEAD_LINES)
            .saturating_sub(marker_slot);
        if available <= 2 * OUTPUT_TAIL_LINES {
            return;
        }
        let drop_count = available - OUTPUT_TAIL_LINES;
        self.omitted_lines += drop_count;
        let marker = format!("… {} lines not shown …", self.omitted_lines);
        let remove_end = OUTPUT_HEAD_LINES + drop_count + marker_slot;
        self.output
            .splice(OUTPUT_HEAD_LINES..remove_end, std::iter::once(marker));
    }
}

#[derive(Clone, Debug, Default)]
pub struct TestResults {
    pub roots: Vec<String>,
    nodes: HashMap<String, TestNode>,
    pub summary: TestSummary,
    pub snapshots: Option<String>,
    pub version: u64,
    pub finished: bool,
}

impl TestResults {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&TestNode> {
        self.nodes.get(id)
    }

    pub fn all_nodes(&self) -> impl Iterator<Item = &TestNode> {
        self.nodes.values()
    }

    pub fn node_id(path: &[String]) -> String {
        path.join(PATH_SEP)
    }

    pub fn ensure_node(&mut self, path: &[String]) -> String {
        let id = Self::node_id(path);
        if self.nodes.contains_key(&id) {
            return id;
        }
        let node = TestNode::new(id.clone(), path.to_vec());
        self.nodes.insert(id.clone(), node);
        if path.len() == 1 {
            self.roots.push(id.clone());
        } else if let Some(parent_path) = path.get(..path.len() - 1) {
            let parent_id = self.ensure_node(parent_path);
            if let Some(parent) = self.nodes.get_mut(&parent_id)
                && !parent.children.contains(&id)
            {
                parent.children.push(id.clone());
            }
        }
        id
    }

    pub fn node_status(&self, id: &str) -> Option<TestStatus> {
        let node = self.nodes.get(id)?;
        if node.children.is_empty() {
            return node.own;
        }
        let mut any = false;
        let mut running = false;
        let mut failed = false;
        let mut passed = false;
        for child_id in &node.children {
            let Some(status) = self.node_status(child_id) else {
                continue;
            };
            any = true;
            match status {
                TestStatus::Failed => failed = true,
                TestStatus::Running => running = true,
                TestStatus::Passed => passed = true,
                TestStatus::Skipped => {}
            }
        }
        if failed || node.own == Some(TestStatus::Failed) {
            Some(TestStatus::Failed)
        } else if running {
            Some(TestStatus::Running)
        } else if !any {
            node.own
        } else if passed {
            Some(TestStatus::Passed)
        } else {
            Some(TestStatus::Skipped)
        }
    }

    pub fn node_duration_ms(&self, id: &str) -> Option<f64> {
        let node = self.nodes.get(id)?;
        if node.duration_ms.is_some() {
            return node.duration_ms;
        }
        let mut sum = 0.0;
        let mut any = false;
        for child_id in &node.children {
            if let Some(duration) = self.node_duration_ms(child_id) {
                sum += duration;
                any = true;
            }
        }
        any.then_some(sum)
    }

    pub fn node_leaf_counts(&self, id: &str) -> TestCounts {
        let mut counts = TestCounts::default();
        self.collect_leaf_counts(id, &mut counts);
        counts
    }

    fn collect_leaf_counts(&self, id: &str, counts: &mut TestCounts) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if !node.children.is_empty() {
            for child_id in &node.children {
                self.collect_leaf_counts(child_id, counts);
            }
            return;
        }
        let Some(status) = node.own else {
            return;
        };
        counts.total += 1;
        match status {
            TestStatus::Passed => counts.passed += 1,
            TestStatus::Failed => counts.failed += 1,
            TestStatus::Skipped => counts.skipped += 1,
            TestStatus::Running => counts.running += 1,
        }
    }

    pub fn node_output(&self, id: &str) -> Vec<String> {
        let mut lines = Vec::new();
        self.collect_output(id, &mut lines);
        lines
    }

    fn collect_output(&self, id: &str, out: &mut Vec<String>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        out.extend(node.output.iter().cloned());
        for child_id in &node.children {
            self.collect_output(child_id, out);
        }
    }

    pub fn total_duration_ms(&self) -> Option<f64> {
        if self.summary.duration_ms.is_some() {
            return self.summary.duration_ms;
        }
        let mut sum: Option<f64> = None;
        for root_id in &self.roots {
            if let Some(duration) = self.node_duration_ms(root_id) {
                sum = Some(sum.unwrap_or(0.0) + duration);
            }
        }
        sum
    }

    pub fn counts(&self) -> TestCounts {
        let mut counts = TestCounts::default();
        for root_id in &self.roots {
            self.collect_leaf_counts(root_id, &mut counts);
        }
        if let Some(passed) = self.summary.passed
            && passed > counts.passed
        {
            counts.passed = passed;
        }
        if let Some(failed) = self.summary.failed
            && failed > counts.failed
        {
            counts.failed = failed;
        }
        if let Some(skipped) = self.summary.skipped
            && skipped > counts.skipped
        {
            counts.skipped = skipped;
        }
        counts.total = counts
            .total
            .max(counts.passed + counts.failed + counts.skipped + counts.running);
        counts
    }

    pub fn failed_test_paths(&self) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        for root_id in &self.roots {
            self.collect_failed_paths(root_id, &mut paths);
        }
        paths
    }

    fn collect_failed_paths(&self, id: &str, out: &mut Vec<Vec<String>>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if node.children.is_empty() {
            if node.own == Some(TestStatus::Failed) {
                out.push(node.path.clone());
            }
            return;
        }
        let failed_children: Vec<String> = node
            .children
            .iter()
            .filter(|child_id| self.node_status(child_id) == Some(TestStatus::Failed))
            .cloned()
            .collect();
        if failed_children.is_empty() {
            if node.own == Some(TestStatus::Failed) {
                out.push(node.path.clone());
            }
            return;
        }
        for child_id in failed_children {
            self.collect_failed_paths(&child_id, out);
        }
    }

    pub fn first_failure_id(&self) -> Option<String> {
        for root_id in &self.roots {
            if let Some(found) = self.find_first_failure(root_id) {
                return Some(found);
            }
        }
        None
    }

    fn find_first_failure(&self, id: &str) -> Option<String> {
        if self.node_status(id) != Some(TestStatus::Failed) {
            return None;
        }
        let node = self.nodes.get(id)?;
        if node.children.is_empty() {
            return Some(id.to_string());
        }
        for child_id in &node.children {
            if let Some(found) = self.find_first_failure(child_id) {
                return Some(found);
            }
        }
        Some(id.to_string())
    }

    pub fn apply(&mut self, events: &[TestEvent]) {
        if events.is_empty() {
            return;
        }
        self.version += 1;
        for event in events {
            match event {
                TestEvent::Start { path } => {
                    if path.is_empty() {
                        continue;
                    }
                    let id = self.ensure_node(path);
                    if let Some(node) = self.nodes.get_mut(&id)
                        && node.own.is_none()
                    {
                        node.own = Some(TestStatus::Running);
                    }
                }
                TestEvent::Result {
                    path,
                    status,
                    duration_ms,
                } => {
                    if path.is_empty() {
                        continue;
                    }
                    let id = self.ensure_node(path);
                    if let Some(node) = self.nodes.get_mut(&id) {
                        if node.own != Some(TestStatus::Failed) || *status == TestStatus::Failed {
                            node.own = Some(*status);
                        }
                        if let Some(duration) = duration_ms {
                            node.duration_ms = Some(*duration);
                        }
                    }
                }
                TestEvent::Location { path, location } => {
                    if path.is_empty() {
                        continue;
                    }
                    let id = self.ensure_node(path);
                    if let Some(node) = self.nodes.get_mut(&id)
                        && node.location.is_none()
                    {
                        node.location = Some(location.clone());
                    }
                }
                TestEvent::Output {
                    path,
                    line,
                    failure,
                } => {
                    if path.is_empty() {
                        continue;
                    }
                    let id = self.ensure_node(path);
                    if let Some(node) = self.nodes.get_mut(&id) {
                        if *failure {
                            node.output.push(line.clone());
                            node.failure_lines += 1;
                        } else {
                            let insert_at = node.output.len().saturating_sub(node.failure_lines);
                            node.output.insert(insert_at, line.clone());
                            node.trim_output();
                        }
                    }
                }
                TestEvent::Move { from, into } => {
                    self.move_subtree(from, into);
                }
                TestEvent::Snapshots { text } => {
                    self.snapshots = Some(text.clone());
                }
                TestEvent::Summary {
                    passed,
                    failed,
                    skipped,
                    duration_ms,
                } => {
                    if let Some(value) = passed {
                        self.summary.passed = Some(*value);
                    }
                    if let Some(value) = failed {
                        self.summary.failed = Some(*value);
                    }
                    if let Some(value) = skipped {
                        self.summary.skipped = Some(*value);
                    }
                    if let Some(value) = duration_ms {
                        self.summary.duration_ms = Some(*value);
                    }
                }
            }
        }
    }

    fn move_subtree(&mut self, from: &[String], into: &[String]) {
        let from_id = Self::node_id(from);
        let into_id = Self::node_id(into);
        if from_id == into_id {
            return;
        }
        let Some(source) = self.nodes.remove(&from_id) else {
            return;
        };
        if from.len() == 1 {
            self.roots.retain(|id| id != &from_id);
        } else if let Some(parent_path) = from.get(..from.len() - 1) {
            let parent_id = Self::node_id(parent_path);
            if let Some(parent) = self.nodes.get_mut(&parent_id) {
                parent.children.retain(|id| id != &from_id);
            }
        }
        self.merge_into(source, into);
    }

    fn merge_into(&mut self, source: TestNode, into: &[String]) {
        let target_id = self.ensure_node(into);
        if let Some(target) = self.nodes.get_mut(&target_id) {
            if let Some(source_status) = source.own
                && (target.own.is_none() || source_status == TestStatus::Failed)
            {
                target.own = Some(source_status);
            }
            if target.duration_ms.is_none() {
                target.duration_ms = source.duration_ms;
            }
            if target.location.is_none() {
                target.location = source.location;
            }
            if target.output.is_empty() {
                target.output = source.output;
                target.failure_lines = source.failure_lines;
                target.omitted_lines = source.omitted_lines;
            }
        }
        for child_id in source.children {
            if let Some(child) = self.nodes.remove(&child_id) {
                let mut child_path = into.to_vec();
                child_path.push(child.name.clone());
                self.merge_into(child, &child_path);
            }
        }
    }

    pub fn finish(&mut self, exit_code: Option<i32>) {
        self.finished = true;
        self.version += 1;
        let ids_with_children: Vec<String> = self
            .nodes
            .iter()
            .filter_map(|(id, node)| (!node.children.is_empty()).then_some(id.clone()))
            .collect();
        for node in self.nodes.values_mut() {
            if node.own == Some(TestStatus::Running) {
                node.own = if ids_with_children.contains(&node.id) {
                    None
                } else if exit_code == Some(0) {
                    Some(TestStatus::Passed)
                } else {
                    Some(TestStatus::Skipped)
                };
            }
        }
    }
}

pub fn parse_duration_ms(text: &str) -> Option<f64> {
    static DURATION_RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)\s*(ms|s|sec|m|min)\b").ok());
    let regex = DURATION_RE.as_ref()?;
    let cleaned = text.replace(['(', ')'], "");
    let mut total = 0.0;
    let mut matched = false;
    for captures in regex.captures_iter(&cleaned) {
        let Some(value_str) = captures.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let Some(unit) = captures.get(2).map(|m| m.as_str()) else {
            continue;
        };
        let Ok(value) = value_str.parse::<f64>() else {
            continue;
        };
        matched = true;
        total += match unit {
            "ms" => value,
            "m" | "min" => value * 60_000.0,
            _ => value * 1000.0,
        };
    }
    matched.then(|| (total * 1000.0).round() / 1000.0)
}

pub fn format_duration(ms: f64) -> String {
    if !ms.is_finite() || ms < 0.0 {
        return String::new();
    }
    if ms < 1000.0 {
        return format!("{} ms", ms.round() as u64);
    }
    if ms < 60_000.0 {
        let seconds = ms / 1000.0;
        let formatted = if ms < 10_000.0 {
            format!("{seconds:.2}")
        } else {
            format!("{seconds:.1}")
        };
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} s");
    }
    let total_seconds = (ms / 1000.0).round() as u64;
    format!("{} m {} s", total_seconds / 60, total_seconds % 60)
}

pub fn strip_ansi(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_string();
    }
    static ANSI_RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").ok());
    match ANSI_RE.as_ref() {
        Some(regex) => regex.replace_all(input, "").into_owned(),
        None => input.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_durations() {
        assert_eq!(parse_duration_ms("3 ms"), Some(3.0));
        assert_eq!(parse_duration_ms("(1.25s)"), Some(1250.0));
        assert_eq!(parse_duration_ms("1m 3s"), Some(63_000.0));
        assert_eq!(format_duration(42.4), "42 ms");
        assert_eq!(format_duration(1250.0), "1.25 s");
        assert_eq!(format_duration(12_340.0), "12.3 s");
        assert_eq!(format_duration(125_000.0), "2 m 5 s");
    }

    #[test]
    fn strips_ansi_sequences() {
        assert_eq!(
            strip_ansi("\x1b[32mPASS\x1b[0m TestOk"),
            "PASS TestOk"
        );
    }

    #[test]
    fn bounds_output_while_preserving_failure_lines() {
        let mut results = TestResults::new();
        let path = vec!["pkg".to_string(), "TestLoud".to_string()];
        for index in 0..900 {
            results.apply(&[TestEvent::Output {
                path: path.clone(),
                line: format!("log line {index}"),
                failure: false,
            }]);
        }
        results.apply(&[TestEvent::Output {
            path: path.clone(),
            line: "FAIL: important assertion".to_string(),
            failure: true,
        }]);
        let node = results
            .get(&TestResults::node_id(&path))
            .expect("node exists");
        assert!(node.omitted_lines > 0);
        assert_eq!(node.output[0], "log line 0");
        assert_eq!(node.output.last().map(String::as_str), Some("FAIL: important assertion"));
    }
}
