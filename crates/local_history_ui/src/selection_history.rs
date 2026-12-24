use anyhow::Result;
use language::line_diff;
use local_history::HistoryEntry;
use std::ops::RangeInclusive;

/// A revision in which the selected lines were different from the next newer revision.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlockRevision {
    pub entry: HistoryEntry,
    /// The selected lines as they were then, or nothing if they did not exist yet.
    pub block: String,
}

/// The revisions, given newest first, that changed `lines` of `current`. Stops where the lines
/// did not exist yet or a revision cannot be read, and only fails if that is the newest one.
pub(crate) fn block_history(
    current: &str,
    lines: RangeInclusive<usize>,
    entries: Vec<HistoryEntry>,
    mut read: impl FnMut(&HistoryEntry) -> Result<String>,
) -> Result<Vec<BlockRevision>> {
    let mut revisions = Vec::new();
    let mut newer = current.replace("\r\n", "\n");
    let mut newer_block = block_of(&newer, &lines);
    let mut lines = lines;
    for entry in entries {
        let older = match read(&entry) {
            Ok(text) => text.replace("\r\n", "\n"),
            Err(error) if revisions.is_empty() => return Err(error),
            Err(_) => break,
        };
        let lines_before = lines_before(&older, &newer, &lines);
        let block = lines_before
            .as_ref()
            .map(|lines| block_of(&older, lines))
            .unwrap_or_default();
        if block != newer_block {
            revisions.push(BlockRevision {
                entry,
                block: block.clone(),
            });
        }
        let Some(lines_before) = lines_before else {
            break;
        };
        lines = lines_before;
        newer = older;
        newer_block = block;
    }
    Ok(revisions)
}

/// Where `lines` of `newer` were in `older`, or `None` if they were all added later. A change at
/// either end counts as a whole.
pub(crate) fn lines_before(
    older: &str,
    newer: &str,
    lines: &RangeInclusive<usize>,
) -> Option<RangeInclusive<usize>> {
    let edits = line_diff(older, newer);
    // One past the line in `older`, which may be before the first one.
    let position = |line: usize, is_end: bool| {
        let mut position = line as i64;
        for (old, new) in &edits {
            if new.contains(&(line as u32)) {
                return i64::from(if is_end { old.end } else { old.start + 1 });
            }
            if new.end as usize > line {
                break;
            }
            position += i64::from(old.end) - i64::from(old.start);
            position -= i64::from(new.end) - i64::from(new.start);
        }
        position + 1
    };
    let start = position(*lines.start(), false);
    let end = position(*lines.end(), true);
    (end >= start && start > 0).then(|| start as usize - 1..=end as usize - 1)
}

pub(crate) fn block_of(text: &str, lines: &RangeInclusive<usize>) -> String {
    text.split('\n')
        .skip(*lines.start())
        .take((lines.end() + 1).saturating_sub(*lines.start()))
        .flat_map(|line| [line.strip_suffix('\r').unwrap_or(line), "\n"])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use local_history::{EntryKind, LABEL_SAVED};

    fn before(
        older: &[&str],
        newer: &[&str],
        lines: RangeInclusive<usize>,
    ) -> Option<(usize, usize)> {
        let text = |lines: &[&str]| {
            lines
                .iter()
                .flat_map(|line| [*line, "\n"])
                .collect::<String>()
        };
        lines_before(&text(older), &text(newer), &lines).map(|lines| (*lines.start(), *lines.end()))
    }

    #[test]
    fn shifts_lines_by_what_changed_above_them() {
        assert_eq!(
            before(&["a", "b", "c"], &["x", "y", "a", "b", "c"], 3..=4),
            Some((1, 2))
        );
        assert_eq!(
            before(&["x", "y", "a", "b", "c"], &["a", "b", "c"], 1..=2),
            Some((3, 4))
        );
    }

    #[test]
    fn ignores_changes_below_the_lines() {
        assert_eq!(
            before(&["a", "b", "c", "d"], &["a", "b", "z"], 0..=1),
            Some((0, 1))
        );
    }

    #[test]
    fn takes_a_whole_change_at_either_end() {
        let older = ["a", "b1", "b2", "c"];
        let newer = ["a", "B", "c"];
        assert_eq!(before(&older, &newer, 1..=2), Some((1, 3)));
        assert_eq!(before(&older, &newer, 0..=1), Some((0, 2)));
    }

    #[test]
    fn keeps_lines_removed_inside_and_leaves_out_those_around() {
        assert_eq!(
            before(&["a", "gone", "b", "c"], &["a", "b", "c"], 0..=1),
            Some((0, 2))
        );
        assert_eq!(
            before(&["gone", "a", "b", "gone", "c"], &["a", "b", "c"], 0..=1),
            Some((1, 2))
        );
    }

    #[test]
    fn notices_lines_that_were_all_added_later() {
        assert_eq!(
            before(&["a", "c"], &["a", "new1", "new2", "c"], 1..=2),
            None
        );
        assert_eq!(before(&["c"], &["new", "c"], 0..=0), None);
        assert_eq!(before(&[], &["new"], 0..=0), None);
    }

    const CURRENT: &str = "header\nfunction f() {\n  return 3;\n}\nfooter\n";

    fn blocks(
        lines: RangeInclusive<usize>,
        revisions: &[Option<&str>],
    ) -> (Result<Vec<(i64, String)>>, usize) {
        let count = revisions.len() as i64;
        let entries = (0..count)
            .map(|index| HistoryEntry {
                kind: EntryKind::Label,
                path: "a.ts".into(),
                label: LABEL_SAVED.into(),
                timestamp_ms: count - index,
                size: 1,
            })
            .collect();
        let mut reads = 0;
        let result = block_history(CURRENT, lines, entries, |entry| {
            reads += 1;
            revisions[(count - entry.timestamp_ms) as usize]
                .map(ToOwned::to_owned)
                .ok_or_else(|| anyhow!("unreadable"))
        });
        let result = result.map(|revisions| {
            revisions
                .into_iter()
                .map(|revision| (count - revision.entry.timestamp_ms, revision.block))
                .collect()
        });
        (result, reads)
    }

    #[test]
    fn follows_the_lines_through_the_revisions() {
        let (found, reads) = blocks(
            1..=3,
            &[
                Some("header\nfunction f() {\n  return 3;\n}\nold footer\n"),
                Some("x\ny\nheader\nfunction f() {\n  return 3;\n}\n"),
                Some("x\ny\nheader\nfunction f() {\n  return 2;\n}\n"),
                Some("x\nheader\nfunction f() {\n  return 2;\n}\n"),
                Some("header\n"),
                Some("header\nfunction f() {\n}\n"),
            ],
        );
        assert_eq!(
            found.unwrap(),
            [
                (2, "function f() {\n  return 2;\n}\n".to_string()),
                (4, String::new())
            ]
        );
        assert_eq!(reads, 5, "nothing older is read");
    }

    #[test]
    fn finds_nothing_when_no_revision_changed_the_lines() {
        let (found, _) = blocks(1..=3, &[Some("header\nfunction f() {\n  return 3;\n}\n")]);
        assert_eq!(found.unwrap(), []);
    }

    #[test]
    fn compares_windows_line_endings_by_line() {
        let (found, _) = blocks(
            2..=2,
            &[Some(
                "header\r\nfunction f() {\r\n  return 1;\r\n}\r\nfooter\r\n",
            )],
        );
        assert_eq!(found.unwrap(), [(0, "  return 1;\n".to_string())]);
    }

    #[test]
    fn follows_the_lines_past_a_large_change_elsewhere() {
        let mut large: String = (0..3000).map(|index| format!("line {index}\n")).collect();
        large.push_str("header\nfunction f() {\n  return 3;\n}\n");
        let (found, _) = blocks(
            2..=2,
            &[
                Some(&large),
                Some("header\nfunction f() {\n  return 1;\n}\n"),
            ],
        );
        assert_eq!(found.unwrap(), [(1, "  return 1;\n".to_string())]);
    }

    #[test]
    fn keeps_what_it_found_before_an_unreadable_revision() {
        let changed = "header\nfunction f() {\n  return 2;\n}\n";
        let (found, _) = blocks(2..=2, &[Some(changed), None, Some("header\n")]);
        assert_eq!(found.unwrap().len(), 1);
        let (found, _) = blocks(2..=2, &[None]);
        assert!(found.is_err());
    }
}
