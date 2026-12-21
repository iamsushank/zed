use collections::HashMap;
use regex::Regex;
use std::sync::LazyLock;

use crate::types::{
    LocationResolve, TestEvent, TestLocation, TestOutputParser, TestStatus, parse_duration_ms,
};

pub struct CargoTestParser {
    suite: Option<String>,
    failure_path: Option<Vec<String>>,
    passed: usize,
    failed: usize,
    skipped: usize,
    duration_ms: f64,
    has_duration: bool,
    binary: Option<(String, String)>,
    roots: HashMap<String, String>,
}

impl Default for CargoTestParser {
    fn default() -> Self {
        Self::new()
    }
}

impl CargoTestParser {
    pub fn new() -> Self {
        Self {
            suite: None,
            failure_path: None,
            passed: 0,
            failed: 0,
            skipped: 0,
            duration_ms: 0.0,
            has_duration: false,
            binary: None,
            roots: HashMap::default(),
        }
    }

    fn path_of(&self, name: &str) -> Vec<String> {
        static MODE_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r" - (?:should panic|compile fail|compile)$").ok());
        let cleaned = match MODE_RE.as_ref() {
            Some(regex) => regex.replace(name, ""),
            None => name.into(),
        };
        let mut parts: Vec<String> = cleaned.split("::").map(str::to_string).collect();
        if let Some(suite) = &self.suite {
            parts.insert(0, suite.clone());
        }
        parts
    }

    fn root_of(&self, file: &str, executable: &str) -> String {
        static EXECUTABLE_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"([^\\/]+)-([0-9a-f]+)(?:\.\w+)?$").ok());
        let Some(captures) = EXECUTABLE_RE.as_ref().and_then(|re| re.captures(executable)) else {
            return file.to_string();
        };
        let (Some(name), Some(hash)) = (captures.get(1), captures.get(2)) else {
            return file.to_string();
        };
        let candidate = format!("{file} ({})", name.as_str());
        if self.roots.values().any(|existing| existing == &candidate) {
            format!("{file} ({}-{})", name.as_str(), hash.as_str())
        } else {
            candidate
        }
    }
}

impl TestOutputParser for CargoTestParser {
    fn feed(&mut self, line: &str) -> Vec<TestEvent> {
        static RUNNING_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^\s+Running (?:unittests )?(.+?) \((.+)\)$").ok());
        static DOCTESTS_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^\s*Doc-tests (\S+)").ok());
        static FAILED_TARGET_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(r"^error: test failed, to rerun pass [`'](-p \S+ --[a-z]+(?: \S+)?)[`']")
                .ok()
        });
        static TEST_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(r"^test (.+?) \.\.\. (ok|FAILED|ignored|bench)(?:,.*)?(?:\s+<([\d.]+s)>)?$")
                .ok()
        });
        static FAILURE_HEADER_RE: LazyLock<Option<Regex>> =
            LazyLock::new(|| Regex::new(r"^---- (.+?) (?:stdout|stderr) ----$").ok());
        static PANIC_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(r#"panicked at (?:'.*', |".*", )?([^\s:'"][^:'"]*):(\d+):(\d+)"#).ok()
        });
        static SUMMARY_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(
                r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;.*?(?:finished in ([\d.]+s))?$",
            )
            .ok()
        });
        static NEXTEST_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(
                r"^\s*(PASS|FAIL|SKIP|SIGSEGV|SIGABRT|TIMEOUT|LEAK)\s+\[\s*([\d.]+s)\]\s+(?:\(\s*\d+/\d+\)\s+)?(\S+)\s+(.+)$",
            )
            .ok()
        });
        static NEXTEST_SUMMARY_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(
                r"^\s*Summary \[\s*([\d.]+s)\]\s+(\d+) tests? run: (\d+) passed(?:.*?(\d+) failed)?(?:.*?(\d+) skipped)?",
            )
            .ok()
        });

        let mut events = Vec::new();
        if let Some(captures) = RUNNING_RE.as_ref().and_then(|re| re.captures(line))
            && let (Some(file), Some(executable)) = (captures.get(1), captures.get(2))
        {
            let file_str = file.as_str().to_string();
            let exe_str = executable.as_str().to_string();
            let suite = self
                .roots
                .get(&exe_str)
                .cloned()
                .unwrap_or_else(|| self.root_of(&file_str, &exe_str));
            self.roots.insert(exe_str.clone(), suite.clone());
            self.binary = Some((file_str, exe_str));
            self.suite = Some(suite);
            self.failure_path = None;
            return events;
        }
        if let Some(captures) = FAILED_TARGET_RE.as_ref().and_then(|re| re.captures(line))
            && let Some(target) = captures.get(1)
        {
            self.failure_path = None;
            if let (Some((file, executable)), Some(current_suite)) =
                (self.binary.as_ref(), self.suite.as_ref())
            {
                let into = format!("{file} ({})", target.as_str());
                events.push(TestEvent::Move {
                    from: vec![current_suite.clone()],
                    into: vec![into.clone()],
                });
                self.roots.insert(executable.clone(), into.clone());
                self.suite = Some(into);
            }
            return events;
        }
        if let Some(captures) = DOCTESTS_RE.as_ref().and_then(|re| re.captures(line))
            && let Some(crate_name) = captures.get(1)
        {
            self.suite = Some(format!("Doc-tests {}", crate_name.as_str()));
            self.binary = None;
            self.failure_path = None;
            return events;
        }
        if let Some(captures) = TEST_RE.as_ref().and_then(|re| re.captures(line))
            && let (Some(name), Some(status_str)) = (captures.get(1), captures.get(2))
        {
            let status = match status_str.as_str() {
                "ok" | "bench" => TestStatus::Passed,
                "FAILED" => TestStatus::Failed,
                _ => TestStatus::Skipped,
            };
            let duration_ms = captures
                .get(3)
                .and_then(|duration| parse_duration_ms(duration.as_str()));
            events.push(TestEvent::Result {
                path: self.path_of(name.as_str()),
                status,
                duration_ms,
            });
            return events;
        }
        if let Some(captures) = FAILURE_HEADER_RE.as_ref().and_then(|re| re.captures(line))
            && let Some(name) = captures.get(1)
        {
            self.failure_path = Some(self.path_of(name.as_str()));
            return events;
        }
        if let Some(captures) = SUMMARY_RE.as_ref().and_then(|re| re.captures(line)) {
            self.failure_path = None;
            let passed = captures
                .get(1)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(0);
            let failed = captures
                .get(2)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(0);
            let skipped = captures
                .get(3)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(0);
            self.passed += passed;
            self.failed += failed;
            self.skipped += skipped;
            if let Some(duration) = captures
                .get(4)
                .and_then(|m| parse_duration_ms(m.as_str()))
            {
                self.duration_ms += duration;
                self.has_duration = true;
            }
            events.push(TestEvent::Summary {
                passed: Some(self.passed),
                failed: Some(self.failed),
                skipped: Some(self.skipped),
                duration_ms: self.has_duration.then_some(self.duration_ms),
            });
            return events;
        }
        if let Some(captures) = NEXTEST_RE.as_ref().and_then(|re| re.captures(line))
            && let (Some(status_str), Some(duration), Some(pkg), Some(test)) = (
                captures.get(1),
                captures.get(2),
                captures.get(3),
                captures.get(4),
            )
        {
            let status = match status_str.as_str() {
                "PASS" => TestStatus::Passed,
                "SKIP" => TestStatus::Skipped,
                _ => TestStatus::Failed,
            };
            let mut path = vec![pkg.as_str().to_string()];
            path.extend(test.as_str().split("::").map(str::to_string));
            events.push(TestEvent::Result {
                path,
                status,
                duration_ms: parse_duration_ms(duration.as_str()),
            });
            return events;
        }
        if let Some(captures) = NEXTEST_SUMMARY_RE.as_ref().and_then(|re| re.captures(line)) {
            let duration_ms = captures.get(1).and_then(|m| parse_duration_ms(m.as_str()));
            let passed = captures
                .get(3)
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let failed = captures
                .get(4)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .or(Some(0));
            let skipped = captures
                .get(5)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .or(Some(0));
            events.push(TestEvent::Summary {
                passed,
                failed,
                skipped,
                duration_ms,
            });
            return events;
        }
        if let Some(path) = self.failure_path.clone() {
            if line.starts_with("failures:") {
                self.failure_path = None;
            } else {
                events.push(TestEvent::Output {
                    path: path.clone(),
                    line: line.to_string(),
                    failure: true,
                });
                if let Some(captures) = PANIC_RE.as_ref().and_then(|re| re.captures(line))
                    && let (Some(file), Some(line_num), Some(col_num)) =
                        (captures.get(1), captures.get(2), captures.get(3))
                    && let Ok(parsed_line) = line_num.as_str().parse::<u32>()
                {
                    let parsed_col = col_num.as_str().parse::<u32>().ok();
                    events.push(TestEvent::Location {
                        path,
                        location: TestLocation {
                            path: file.as_str().to_string(),
                            line: Some(parsed_line),
                            col: parsed_col,
                            resolve: LocationResolve::Path,
                        },
                    });
                }
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TestResults;

    #[test]
    fn parses_cargo_libtest_with_panic_and_summary() {
        let fixture = [
            "     Running unittests src/lib.rs (target/debug/deps/demo-1a2b3c4d5e6f7a8b)",
            "",
            "running 4 tests",
            "test math::tests::adds ... ok",
            "test math::tests::slow_ignored ... ignored",
            "test math::tests::panics - should panic ... ok",
            "test math::tests::fails_assertion ... FAILED",
            "",
            "failures:",
            "",
            "---- math::tests::fails_assertion stdout ----",
            "before panic",
            "thread 'math::tests::fails_assertion' panicked at src/math.rs:42:9:",
            "assertion `left == right` failed",
            "  left: 2",
            " right: 3",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
            "",
            "failures:",
            "    math::tests::fails_assertion",
            "",
            "test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.14s",
            "error: test failed, to rerun pass `-p demo --lib`",
        ];

        let mut parser = CargoTestParser::new();
        let mut results = TestResults::new();
        for line in fixture {
            results.apply(&parser.feed(line));
        }
        results.finish(Some(101));

        assert_eq!(results.roots, vec!["src/lib.rs (-p demo --lib)"]);
        let root_id = &results.roots[0];
        assert_eq!(results.node_status(root_id), Some(TestStatus::Failed));
        assert_eq!(results.total_duration_ms(), Some(140.0));

        let counts = results.counts();
        assert_eq!(counts.passed, 2);
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.skipped, 1);
        assert_eq!(counts.total, 4);

        let failed_id = TestResults::node_id(&[
            "src/lib.rs (-p demo --lib)".into(),
            "math".into(),
            "tests".into(),
            "fails_assertion".into(),
        ]);
        let failed_node = results.get(&failed_id).expect("failed node");
        assert_eq!(failed_node.own, Some(TestStatus::Failed));
        assert_eq!(
            failed_node.location,
            Some(TestLocation {
                path: "src/math.rs".into(),
                line: Some(42),
                col: Some(9),
                resolve: LocationResolve::Path,
            })
        );
        assert!(failed_node.output.iter().any(|l| l == "before panic"));
        assert!(failed_node.output.iter().any(|l| l.contains("left: 2")));
        assert_eq!(
            results.failed_test_paths(),
            vec![vec![
                "src/lib.rs (-p demo --lib)".to_string(),
                "math".to_string(),
                "tests".to_string(),
                "fails_assertion".to_string(),
            ]]
        );
    }

    #[test]
    fn parses_cargo_old_panic_format_and_doctests() {
        let fixture = [
            "     Running unittests src/lib.rs (target/debug/deps/app-abcdef01)",
            "test boom ... FAILED",
            "failures:",
            "---- boom stdout ----",
            "thread 'boom' panicked at 'explicit panic', src/lib.rs:10:5",
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s",
            "   Doc-tests app",
            "test src/lib.rs - add (line 3) - compile ... ok",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s",
        ];

        let mut parser = CargoTestParser::new();
        let mut results = TestResults::new();
        for line in fixture {
            results.apply(&parser.feed(line));
        }
        results.finish(Some(101));

        let boom_id = TestResults::node_id(&["src/lib.rs (app)".into(), "boom".into()]);
        assert_eq!(
            results.get(&boom_id).and_then(|n| n.location.clone()),
            Some(TestLocation {
                path: "src/lib.rs".into(),
                line: Some(10),
                col: Some(5),
                resolve: LocationResolve::Path,
            })
        );
        assert_eq!(results.total_duration_ms(), Some(30.0));
        assert_eq!(results.counts().passed, 1);
        assert_eq!(results.counts().failed, 1);
    }
}
