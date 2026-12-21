use collections::{HashMap, HashSet};
use regex::Regex;
use serde::Deserialize;
use std::sync::LazyLock;

use crate::types::{
    LocationResolve, TestEvent, TestLocation, TestOutputParser, TestStatus, parse_duration_ms,
};

#[derive(Debug, Deserialize)]
struct RawGoEvent {
    #[serde(rename = "Action")]
    action: String,
    #[serde(rename = "Package")]
    package: Option<String>,
    #[serde(rename = "ImportPath")]
    import_path: Option<String>,
    #[serde(rename = "Test")]
    test: Option<String>,
    #[serde(rename = "Output")]
    output: Option<String>,
    #[serde(rename = "Elapsed")]
    elapsed: Option<f64>,
}

#[derive(Debug)]
pub struct GoEvent {
    pub action: String,
    pub package: String,
    pub test: Option<String>,
    pub output: Option<String>,
    pub elapsed: Option<f64>,
}

pub fn parse_go_json_event(line: &str) -> Option<GoEvent> {
    if !line.starts_with('{') {
        return None;
    }
    let raw: RawGoEvent = serde_json::from_str(line).ok()?;
    let package = raw.package.or(raw.import_path)?;
    if package.is_empty() {
        return None;
    }
    match raw.action.as_str() {
        "start" | "run" | "pause" | "cont" | "output" | "pass" | "bench" | "fail" | "skip"
        | "build-output" | "build-fail" => Some(GoEvent {
            action: raw.action,
            package,
            test: raw.test,
            output: raw.output,
            elapsed: raw.elapsed,
        }),
        _ => None,
    }
}

#[derive(Default)]
struct GoPackageState {
    has_tests: bool,
    failed: bool,
    benchmarks: HashMap<String, bool>,
}

impl GoPackageState {
    fn benchmark_name(&self, name: &str) -> String {
        if self.benchmarks.contains_key(name) {
            return name.to_string();
        }
        static CPU_SUFFIX_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"-\d+$").ok());
        if let Some(regex) = CPU_SUFFIX_RE.as_ref() {
            let without_cpu = regex.replace(name, "");
            if self.benchmarks.contains_key(without_cpu.as_ref()) {
                return without_cpu.into_owned();
            }
        }
        name.to_string()
    }
}

struct PlainGoParser {
    buffer: Vec<TestEvent>,
    current: Option<Vec<String>>,
    passed: usize,
    failed: usize,
    skipped: usize,
    located: HashSet<String>,
}

impl PlainGoParser {
    fn new() -> Self {
        Self {
            buffer: Vec::new(),
            current: None,
            passed: 0,
            failed: 0,
            skipped: 0,
            located: HashSet::default(),
        }
    }

    fn flush(&mut self, package: Option<&str>) -> Vec<TestEvent> {
        let out = self
            .buffer
            .drain(..)
            .map(|event| {
                let Some(package) = package else {
                    return event;
                };
                match event {
                    TestEvent::Start { mut path } => {
                        path.insert(0, package.to_string());
                        TestEvent::Start { path }
                    }
                    TestEvent::Result {
                        mut path,
                        status,
                        duration_ms,
                    } => {
                        path.insert(0, package.to_string());
                        TestEvent::Result {
                            path,
                            status,
                            duration_ms,
                        }
                    }
                    TestEvent::Location { mut path, location } => {
                        path.insert(0, package.to_string());
                        TestEvent::Location { path, location }
                    }
                    TestEvent::Output {
                        mut path,
                        line,
                        failure,
                    } => {
                        path.insert(0, package.to_string());
                        TestEvent::Output {
                            path,
                            line,
                            failure,
                        }
                    }
                    other => other,
                }
            })
            .collect();
        self.current = None;
        self.located.clear();
        out
    }

    fn feed(&mut self, line: &str) -> Vec<TestEvent> {
        static RUN_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^=== (?:RUN|CONT|PAUSE)\s+(\S+)").ok());
        static RESULT_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^\s*--- (PASS|FAIL|SKIP): (\S+) \(([\d.]+s)\)").ok());
        static PKG_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(r"^(ok|FAIL)\s+(\S+)\s+(?:\(cached\)|([\d.]+s)|\[[^\]]+\])").ok()
        });
        static LOCATION_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^\s+([^\s:]+\.go):(\d+)(?::(\d+))?:").ok());

        if let Some(captures) = RUN_RE.as_ref().and_then(|re| re.captures(line))
            && let Some(test_name) = captures.get(1).map(|m| m.as_str())
        {
            let path: Vec<String> = test_name.split('/').map(str::to_string).collect();
            self.buffer.push(TestEvent::Start { path: path.clone() });
            self.current = Some(path);
            return Vec::new();
        }
        if let Some(captures) = RESULT_RE.as_ref().and_then(|re| re.captures(line))
            && let (Some(kind), Some(test_name), Some(duration)) =
                (captures.get(1), captures.get(2), captures.get(3))
        {
            let status = match kind.as_str() {
                "PASS" => TestStatus::Passed,
                "FAIL" => TestStatus::Failed,
                _ => TestStatus::Skipped,
            };
            let path: Vec<String> = test_name.as_str().split('/').map(str::to_string).collect();
            if path.len() == 1 {
                match status {
                    TestStatus::Passed => self.passed += 1,
                    TestStatus::Failed => self.failed += 1,
                    TestStatus::Skipped => self.skipped += 1,
                    TestStatus::Running => {}
                }
            }
            self.buffer.push(TestEvent::Result {
                path: path.clone(),
                status,
                duration_ms: parse_duration_ms(duration.as_str()),
            });
            self.current = Some(path);
            return Vec::new();
        }
        if let Some(captures) = PKG_RE.as_ref().and_then(|re| re.captures(line))
            && let (Some(kind), Some(package)) = (captures.get(1), captures.get(2))
        {
            let package = package.as_str();
            let mut events = self.flush(Some(package));
            if !events
                .iter()
                .any(|event| matches!(event, TestEvent::Result { .. }))
            {
                let status = if kind.as_str() == "ok" {
                    TestStatus::Passed
                } else {
                    TestStatus::Failed
                };
                events.push(TestEvent::Result {
                    path: vec![package.to_string()],
                    status,
                    duration_ms: captures
                        .get(3)
                        .and_then(|duration| parse_duration_ms(duration.as_str())),
                });
            }
            events.push(TestEvent::Summary {
                passed: Some(self.passed),
                failed: Some(self.failed),
                skipped: Some(self.skipped),
                duration_ms: None,
            });
            return events;
        }
        if let Some(current) = self.current.clone()
            && line.starts_with(|ch: char| ch.is_whitespace())
        {
            self.buffer.push(TestEvent::Output {
                path: current.clone(),
                line: line.to_string(),
                failure: false,
            });
            let key = current.join("/");
            if !self.located.contains(&key)
                && let Some(captures) = LOCATION_RE.as_ref().and_then(|re| re.captures(line))
                && let (Some(file), Some(line_num)) = (captures.get(1), captures.get(2))
                && let Ok(parsed_line) = line_num.as_str().parse::<u32>()
            {
                self.located.insert(key);
                let path_str = file.as_str().to_string();
                let resolve = if path_str.starts_with('/') {
                    LocationResolve::Path
                } else {
                    LocationResolve::Name
                };
                let col = captures
                    .get(3)
                    .and_then(|match_col| match_col.as_str().parse::<u32>().ok());
                self.buffer.push(TestEvent::Location {
                    path: current,
                    location: TestLocation {
                        path: path_str,
                        line: Some(parsed_line),
                        col,
                        resolve,
                    },
                });
            }
        }
        Vec::new()
    }

    fn end(&mut self) -> Vec<TestEvent> {
        self.flush(None)
    }
}

pub struct GoTestParser {
    plain: PlainGoParser,
    located: HashSet<String>,
    finished: HashSet<String>,
    packages: HashMap<String, GoPackageState>,
    passed: usize,
    failed: usize,
    skipped: usize,
}

impl Default for GoTestParser {
    fn default() -> Self {
        Self::new()
    }
}

impl GoTestParser {
    pub fn new() -> Self {
        Self {
            plain: PlainGoParser::new(),
            located: HashSet::default(),
            finished: HashSet::default(),
            packages: HashMap::default(),
            passed: 0,
            failed: 0,
            skipped: 0,
        }
    }

    fn finish_path(
        &mut self,
        package_name: &str,
        path: Vec<String>,
        status: TestStatus,
        duration_ms: Option<f64>,
    ) -> Vec<TestEvent> {
        let key = path.join("\0");
        if !self.finished.insert(key) {
            return Vec::new();
        }
        let package = self.packages.entry(package_name.to_string()).or_default();
        if path.len() == 2 {
            match status {
                TestStatus::Passed => self.passed += 1,
                TestStatus::Failed => {
                    self.failed += 1;
                    package.failed = true;
                }
                TestStatus::Skipped => self.skipped += 1,
                TestStatus::Running => {}
            }
        } else if path.len() == 1
            && (!package.has_tests || (status == TestStatus::Failed && !package.failed))
        {
            match status {
                TestStatus::Passed => self.passed += 1,
                TestStatus::Failed => self.failed += 1,
                TestStatus::Skipped => self.skipped += 1,
                TestStatus::Running => {}
            }
        }
        vec![TestEvent::Result {
            path,
            status,
            duration_ms,
        }]
    }
}

impl TestOutputParser for GoTestParser {
    fn feed(&mut self, line: &str) -> Vec<TestEvent> {
        static LOCATION_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^\s*(.+\.go):(\d+)(?::(\d+))?:").ok());
        static BENCHMARK_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^(Benchmark\S*) *\t[ \t]*\d+ *(?:\t|$)").ok());

        let Some(event) = parse_go_json_event(line) else {
            return self.plain.feed(line);
        };

        let package_state = self.packages.entry(event.package.clone()).or_default();
        let benchmark = event
            .test
            .as_deref()
            .filter(|name| name.starts_with("Benchmark"));
        let test_name = if let Some(bench_name) = benchmark
            && event.action != "run"
        {
            Some(package_state.benchmark_name(bench_name))
        } else {
            event.test.clone()
        };

        let mut path = vec![event.package.clone()];
        if let Some(name) = &test_name {
            package_state.has_tests = true;
            path.extend(name.split('/').map(str::to_string));
        }

        match event.action.as_str() {
            "run" => {
                self.finished.remove(&path.join("\0"));
                if let Some(bench_name) = benchmark {
                    package_state
                        .benchmarks
                        .insert(bench_name.to_string(), false);
                }
                vec![TestEvent::Start { path }]
            }
            "bench" => {
                if let Some(name) = test_name {
                    package_state.benchmarks.insert(name, true);
                }
                Vec::new()
            }
            "output" | "build-output" => {
                let Some(output) = event.output.filter(|text| !text.is_empty()) else {
                    return Vec::new();
                };
                if event.action == "output"
                    && (test_name.is_none() || benchmark.is_some())
                    && let Some(measurement) = BENCHMARK_RE
                        .as_ref()
                        .and_then(|re| re.captures(&output))
                        .and_then(|captures| captures.get(1))
                        .map(|m| m.as_str())
                {
                    let measured = package_state.benchmark_name(measurement);
                    if package_state.benchmarks.contains_key(&measured)
                        && (test_name.is_none() || test_name.as_deref() == Some(measured.as_str()))
                    {
                        package_state.benchmarks.insert(measured, true);
                    }
                }

                let trimmed = output.strip_suffix('\n').unwrap_or(&output);
                let mut events = Vec::new();
                let key = path.join("\0");
                let mut found_location = None;
                for output_line in trimmed.split('\n') {
                    if found_location.is_none()
                        && !self.located.contains(&key)
                        && let Some(captures) =
                            LOCATION_RE.as_ref().and_then(|re| re.captures(output_line))
                        && let (Some(file), Some(line_num)) = (captures.get(1), captures.get(2))
                        && let Ok(parsed_line) = line_num.as_str().parse::<u32>()
                    {
                        let file_path = file.as_str().to_string();
                        let resolve = if file_path.starts_with('/') {
                            LocationResolve::Path
                        } else {
                            LocationResolve::Name
                        };
                        let col = captures
                            .get(3)
                            .and_then(|match_col| match_col.as_str().parse::<u32>().ok());
                        found_location = Some(TestLocation {
                            path: file_path,
                            line: Some(parsed_line),
                            col,
                            resolve,
                        });
                    }
                    events.push(TestEvent::Output {
                        path: path.clone(),
                        line: output_line.to_string(),
                        failure: false,
                    });
                }
                if let Some(location) = found_location {
                    self.located.insert(key);
                    events.push(TestEvent::Location { path, location });
                }
                events
            }
            "pass" | "fail" | "skip" | "build-fail" => {
                let status = match event.action.as_str() {
                    "pass" => TestStatus::Passed,
                    "skip" => TestStatus::Skipped,
                    _ => TestStatus::Failed,
                };
                let duration_ms = event
                    .elapsed
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .map(|seconds| seconds * 1000.0);
                let mut events = Vec::new();
                if test_name.is_none() {
                    let measured: Vec<String> = self
                        .packages
                        .get_mut(&event.package)
                        .map(|pkg| {
                            let names = pkg
                                .benchmarks
                                .iter()
                                .filter_map(|(name, did_measure)| {
                                    did_measure.then_some(name.clone())
                                })
                                .collect();
                            pkg.benchmarks.clear();
                            names
                        })
                        .unwrap_or_default();
                    for bench_name in measured {
                        let mut bench_path = vec![event.package.clone()];
                        bench_path.extend(bench_name.split('/').map(str::to_string));
                        events.extend(self.finish_path(
                            &event.package,
                            bench_path,
                            TestStatus::Passed,
                            None,
                        ));
                    }
                }
                events.extend(self.finish_path(&event.package, path, status, duration_ms));
                if !events.is_empty() {
                    events.push(TestEvent::Summary {
                        passed: Some(self.passed),
                        failed: Some(self.failed),
                        skipped: Some(self.skipped),
                        duration_ms: None,
                    });
                }
                events
            }
            _ => Vec::new(),
        }
    }

    fn end(&mut self) -> Vec<TestEvent> {
        self.plain.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TestResults;

    #[test]
    fn parses_go_test2json_with_subtests_and_failures() {
        let fixture = [
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"start","Package":"example.com/app"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"run","Package":"example.com/app","Test":"TestMath"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"output","Package":"example.com/app","Test":"TestMath","Output":"=== RUN   TestMath\n"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"run","Package":"example.com/app","Test":"TestMath/add"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"output","Package":"example.com/app","Test":"TestMath/add","Output":"=== RUN   TestMath/add\n"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"pass","Package":"example.com/app","Test":"TestMath/add","Elapsed":0.01}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"run","Package":"example.com/app","Test":"TestMath/sub"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"output","Package":"example.com/app","Test":"TestMath/sub","Output":"    main_test.go:18: got 2, want 1\n"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"fail","Package":"example.com/app","Test":"TestMath/sub","Elapsed":0.02}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"fail","Package":"example.com/app","Test":"TestMath","Elapsed":0.03}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"run","Package":"example.com/app","Test":"TestSkipped"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"output","Package":"example.com/app","Test":"TestSkipped","Output":"    main_test.go:25: not ready\n"}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"skip","Package":"example.com/app","Test":"TestSkipped","Elapsed":0}"#,
            r#"{"Time":"2026-12-21T10:00:00Z","Action":"fail","Package":"example.com/app","Elapsed":0.05}"#,
        ];

        let mut parser = GoTestParser::new();
        let mut results = TestResults::new();
        for line in fixture {
            let events = parser.feed(line);
            results.apply(&events);
        }
        results.apply(&parser.end());
        results.finish(Some(1));

        assert_eq!(results.roots.len(), 1);
        let pkg_id = &results.roots[0];
        assert_eq!(pkg_id, "example.com/app");
        assert_eq!(results.node_status(pkg_id), Some(TestStatus::Failed));
        assert_eq!(results.node_duration_ms(pkg_id), Some(50.0));

        let add_id = TestResults::node_id(&[
            "example.com/app".into(),
            "TestMath".into(),
            "add".into(),
        ]);
        assert_eq!(results.node_status(&add_id), Some(TestStatus::Passed));
        assert_eq!(results.node_duration_ms(&add_id), Some(10.0));

        let sub_id = TestResults::node_id(&[
            "example.com/app".into(),
            "TestMath".into(),
            "sub".into(),
        ]);
        assert_eq!(results.node_status(&sub_id), Some(TestStatus::Failed));
        let sub_node = results.get(&sub_id).expect("sub node");
        assert_eq!(
            sub_node.location,
            Some(TestLocation {
                path: "main_test.go".into(),
                line: Some(18),
                col: None,
                resolve: LocationResolve::Name,
            })
        );
        assert!(sub_node.output.iter().any(|l| l.contains("got 2, want 1")));

        let skip_id = TestResults::node_id(&["example.com/app".into(), "TestSkipped".into()]);
        assert_eq!(results.node_status(&skip_id), Some(TestStatus::Skipped));

        let counts = results.counts();
        assert_eq!(counts.passed, 1);
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.skipped, 1);
        assert_eq!(counts.total, 3);

        assert_eq!(
            results.failed_test_paths(),
            vec![vec![
                "example.com/app".to_string(),
                "TestMath".to_string(),
                "sub".to_string(),
            ]]
        );
    }

    #[test]
    fn parses_plain_go_test_verbose_output() {
        let lines = [
            "=== RUN   TestOk",
            "--- PASS: TestOk (0.01s)",
            "=== RUN   TestFail",
            "    calc_test.go:12: boom",
            "--- FAIL: TestFail (0.02s)",
            "FAIL",
            "FAIL\texample.com/calc\t0.03s",
        ];
        let mut parser = GoTestParser::new();
        let mut results = TestResults::new();
        for line in lines {
            results.apply(&parser.feed(line));
        }
        results.finish(Some(1));

        let counts = results.counts();
        assert_eq!(counts.passed, 1);
        assert_eq!(counts.failed, 1);
        let fail_id = TestResults::node_id(&["example.com/calc".into(), "TestFail".into()]);
        assert_eq!(results.node_status(&fail_id), Some(TestStatus::Failed));
        assert_eq!(
            results.get(&fail_id).and_then(|n| n.location.clone()),
            Some(TestLocation {
                path: "calc_test.go".into(),
                line: Some(12),
                col: None,
                resolve: LocationResolve::Name,
            })
        );
    }

    #[test]
    fn parses_go_build_failure() {
        let lines = [
            r#"{"ImportPath":"example.com/broken","Action":"build-output","Output":"./main_test.go:9:2: undefined: missing\n"}"#,
            r#"{"ImportPath":"example.com/broken","Action":"build-fail"}"#,
        ];
        let mut parser = GoTestParser::new();
        let mut results = TestResults::new();
        for line in lines {
            results.apply(&parser.feed(line));
        }
        results.finish(Some(1));
        assert_eq!(
            results.node_status("example.com/broken"),
            Some(TestStatus::Failed)
        );
        assert!(
            results
                .node_output("example.com/broken")
                .iter()
                .any(|l| l.contains("undefined: missing"))
        );
    }
}
