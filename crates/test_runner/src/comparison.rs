//! Expected and actual values of an assertion failure, read from a test's output.

use anyhow::Result;
use buffer_diff::BufferDiff;
use editor::{EditorSettings, MultiBuffer, SplittableEditor};
use gpui::{AppContext as _, AsyncWindowContext, Entity, WeakEntity};
use language::{Buffer, Capability};
use project::Project;
use settings::Settings as _;
use std::sync::Arc;
use workspace::Workspace;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub expected: String,
    pub actual: String,
}

pub fn parse_comparison(output: &[String]) -> Option<Comparison> {
    labelled_lines(output, "Expected:", "Received:")
        .or_else(|| labelled_lines(output, "Snapshot:", "Received:"))
        .or_else(|| labelled_lines(output, "left:", "right:"))
        .or_else(|| line_diff(output))
}

fn labelled_lines(output: &[String], expected: &str, actual: &str) -> Option<Comparison> {
    let mut lines = output.iter().map(|line| line.trim());
    let expected = lines.find_map(|line| line.strip_prefix(expected))?;
    let actual = lines.find_map(|line| line.strip_prefix(actual))?;
    Some(Comparison {
        expected: expected.trim().to_string(),
        actual: actual.trim().to_string(),
    })
}

/// The diff that Jest and Vitest print under `- Expected` (or `- Snapshot`) and `+ Received`.
fn line_diff(output: &[String]) -> Option<Comparison> {
    let header = output.windows(2).position(|lines| {
        let [first, second] = lines else {
            return false;
        };
        let first = first.trim_start();
        (first.starts_with("- Expected") || first.starts_with("- Snapshot"))
            && second.trim_start().starts_with("+ Received")
    })?;
    let first_line = output.get(header)?;
    let indent = first_line.len() - first_line.trim_start().len();
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    let body = output
        .iter()
        .skip(header + 2)
        .skip_while(|line| line.trim().is_empty());
    for line in body {
        // The block ends at the first empty line: an empty line of the value keeps its margin.
        if line.is_empty() {
            break;
        }
        let line = line.get(indent..).unwrap_or_default();
        let text = line.get(2..).unwrap_or_default();
        match line.chars().next() {
            Some('-') => expected.push(text),
            Some('+') => actual.push(text),
            Some('@') => continue,
            Some(' ') | None => {
                expected.push(text);
                actual.push(text);
            }
            Some(_) => break,
        }
    }
    (!expected.is_empty() || !actual.is_empty()).then(|| Comparison {
        expected: expected.join("\n"),
        actual: actual.join("\n"),
    })
}

/// Opens the two values side by side.
pub async fn open_comparison(
    comparison: Comparison,
    test_name: String,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let read_only = |text: String, cx: &mut AsyncWindowContext| {
        cx.new(|cx| {
            let mut buffer = Buffer::local(format!("{text}\n"), cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        })
    };
    let expected = read_only(comparison.expected, cx);
    let actual = read_only(comparison.actual, cx);
    let expected_snapshot = expected.read_with(cx, |buffer, _| buffer.snapshot());
    let actual_snapshot = actual.read_with(cx, |buffer, _| buffer.snapshot());
    let diff = cx.new(|cx| {
        BufferDiff::new_with_base_text_buffer(&actual_snapshot.text, expected.clone(), cx)
    });
    let base_text = Arc::<str>::from(expected_snapshot.text());
    let update = diff
        .update(cx, |diff, cx| {
            diff.update_diff(
                actual_snapshot.text.clone(),
                &expected_snapshot,
                Some(base_text),
                cx,
            )
        })
        .await;
    diff.update(cx, |diff, cx| diff.set_snapshot(update, cx));

    workspace.update_in(cx, |workspace, window, cx| {
        let multi_buffer = cx.new(|cx| {
            let mut multi_buffer = MultiBuffer::singleton(actual, cx)
                .with_title(format!("Expected ↔ Actual: {test_name}"));
            multi_buffer.add_diff(diff, cx);
            multi_buffer.set_all_diff_hunks_expanded(cx);
            multi_buffer
        });
        let workspace_entity = cx.entity();
        let editor = cx.new(|cx| {
            SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multi_buffer,
                project,
                workspace_entity,
                window,
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js_parser::tests::results;

    fn of(output: &str) -> Option<(String, String)> {
        let output: Vec<String> = output.lines().map(str::to_string).collect();
        parse_comparison(&output).map(|comparison| (comparison.expected, comparison.actual))
    }

    #[test]
    fn reads_labelled_values() {
        assert_eq!(
            of("expect(received).toBe(expected)\n\n    Expected: 3\n    Received: 4"),
            Some(("3".into(), "4".into()))
        );
        assert_eq!(
            of("assertion `left == right` failed\n  left: 3\n right: 4"),
            Some(("3".into(), "4".into()))
        );
        assert_eq!(of("Error: boom\n    at a.js:3:1"), None);
    }

    #[test]
    fn reads_the_diffs_of_both_runners() {
        for (fixture, path) in [
            (
                include_str!("../fixtures/jest-snapshots.txt"),
                "./a.test.js\0cart\0file snap",
            ),
            (
                include_str!("../fixtures/vitest-snapshots.txt"),
                "a.test.js\0cart\0file snap",
            ),
        ] {
            let results = results(fixture);
            assert_eq!(
                parse_comparison(&results.get(path).expect("failed test").output),
                Some(Comparison {
                    expected: "{\n  \"total\": \"one\",\n}".into(),
                    actual: "{\n  \"total\": \"two\",\n}".into(),
                })
            );
        }
        let vitest = results(include_str!("../fixtures/vitest-snapshots.txt"));
        let plain = vitest.get("a.test.js\0cart\0plain fail").expect("test");
        assert_eq!(
            parse_comparison(&plain.output),
            Some(Comparison {
                expected: "2".into(),
                actual: "1".into(),
            })
        );
        let inline = vitest.get("a.test.js\0cart\0inline snap").expect("test");
        assert_eq!(
            parse_comparison(&inline.output),
            Some(Comparison {
                expected: "\"\"one\"\"".into(),
                actual: "\"\"two\"\"".into(),
            })
        );
    }
}
