use std::ops::Range;

use buffer_diff::changed_row_ranges;
use imara_diff::{Algorithm, Diff, InternedInput};
use language::{DiffOptions, word_diff_ranges};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffViewMode {
    #[default]
    SideBySide,
    Unified,
}

impl DiffViewMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::SideBySide => Self::Unified,
            Self::Unified => Self::SideBySide,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IgnoreWhitespace {
    #[default]
    None,
    LeadingAndTrailing,
    All,
}

impl IgnoreWhitespace {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Do not ignore",
            Self::LeadingAndTrailing => "Ignore whitespaces",
            Self::All => "Ignore whitespaces and empty lines",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::None => "Whitespace: None",
            Self::LeadingAndTrailing => "Whitespace: Trim",
            Self::All => "Whitespace: All",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HighlightMode {
    #[default]
    Words,
    Lines,
    None,
}

impl HighlightMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Words => "Highlight words",
            Self::Lines => "Highlight lines",
            Self::None => "Do not highlight",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffHunkKind {
    Added,
    Deleted,
    Modified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHunkInfo {
    /// 0-based line range in the left (base) text.
    pub left_rows: Range<u32>,
    /// 0-based line range in the right (working) text.
    pub right_rows: Range<u32>,
    /// Byte ranges in the left text for word-level highlights.
    pub left_word_ranges: Vec<Range<usize>>,
    /// Byte ranges in the right text for word-level highlights.
    pub right_word_ranges: Vec<Range<usize>>,
    pub kind: DiffHunkKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputedDiff {
    pub hunks: Vec<DiffHunkInfo>,
    pub left_line_count: u32,
    pub right_line_count: u32,
}

impl ComputedDiff {
    pub fn difference_count(&self) -> usize {
        self.hunks.len()
    }

    pub fn summary_label(&self) -> String {
        match self.hunks.len() {
            0 => "No differences".to_string(),
            1 => "1 difference".to_string(),
            count => format!("{count} differences"),
        }
    }
}

pub const DEFAULT_CONTEXT_LINES: u32 = 3;

pub fn line_start_offsets(text: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            offsets.push(idx + 1);
        }
    }
    offsets
}

pub fn line_count(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let newlines = text.bytes().filter(|byte| *byte == b'\n').count();
    let count = if text.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    };
    count as u32
}

pub fn byte_range_for_rows(text: &str, offsets: &[usize], rows: &Range<u32>) -> Range<usize> {
    let start_row = (rows.start as usize).min(offsets.len().saturating_sub(1));
    let end_row = (rows.end as usize).min(offsets.len().saturating_sub(1));
    let start = offsets.get(start_row).copied().unwrap_or(text.len());
    let end = if rows.end as usize >= offsets.len() {
        text.len()
    } else {
        offsets.get(end_row).copied().unwrap_or(text.len())
    };
    start..end.max(start)
}

fn split_lines_keeping_ends(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            out.push(&text[start..=idx]);
            start = idx + 1;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn normalize_line_for_diff(line: &str, mode: IgnoreWhitespace) -> String {
    match mode {
        IgnoreWhitespace::None => line.to_string(),
        IgnoreWhitespace::LeadingAndTrailing => {
            let trimmed = line.trim_matches(|ch: char| ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n');
            trimmed.to_string()
        }
        IgnoreWhitespace::All => line
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect(),
    }
}

pub fn compute_diff(
    left_text: &str,
    right_text: &str,
    ignore_whitespace: IgnoreWhitespace,
    compute_words: bool,
) -> ComputedDiff {
    let raw_hunks = match ignore_whitespace {
        IgnoreWhitespace::None => changed_row_ranges(left_text, right_text),
        IgnoreWhitespace::LeadingAndTrailing | IgnoreWhitespace::All => {
            compute_whitespace_insensitive_hunks(left_text, right_text, ignore_whitespace)
        }
    };

    let left_offsets = line_start_offsets(left_text);
    let right_offsets = line_start_offsets(right_text);
    let left_total = line_count(left_text);
    let right_total = line_count(right_text);

    let hunks = raw_hunks
        .into_iter()
        .map(|(left_rows, right_rows)| {
            let kind = match (left_rows.is_empty(), right_rows.is_empty()) {
                (true, false) => DiffHunkKind::Added,
                (false, true) => DiffHunkKind::Deleted,
                _ => DiffHunkKind::Modified,
            };

            let (left_word_ranges, right_word_ranges) =
                if compute_words && kind == DiffHunkKind::Modified {
                    let left_bytes = byte_range_for_rows(left_text, &left_offsets, &left_rows);
                    let right_bytes = byte_range_for_rows(right_text, &right_offsets, &right_rows);
                    let line_span = (left_rows.end - left_rows.start)
                        .max(right_rows.end - right_rows.start);
                    if line_span <= 40 {
                        let (old_words, new_words) = word_diff_ranges(
                            &left_text[left_bytes.clone()],
                            &right_text[right_bytes.clone()],
                            DiffOptions {
                                max_word_diff_len: 1024,
                                ..Default::default()
                            },
                        );
                        (
                            old_words
                                .into_iter()
                                .map(|r| (left_bytes.start + r.start)..(left_bytes.start + r.end))
                                .collect(),
                            new_words
                                .into_iter()
                                .map(|r| (right_bytes.start + r.start)..(right_bytes.start + r.end))
                                .collect(),
                        )
                    } else {
                        (Vec::new(), Vec::new())
                    }
                } else {
                    (Vec::new(), Vec::new())
                };

            DiffHunkInfo {
                left_rows,
                right_rows,
                left_word_ranges,
                right_word_ranges,
                kind,
            }
        })
        .collect();

    ComputedDiff {
        hunks,
        left_line_count: left_total,
        right_line_count: right_total,
    }
}

fn compute_whitespace_insensitive_hunks(
    left_text: &str,
    right_text: &str,
    mode: IgnoreWhitespace,
) -> Vec<(Range<u32>, Range<u32>)> {
    let left_lines = split_lines_keeping_ends(left_text);
    let right_lines = split_lines_keeping_ends(right_text);

    if mode == IgnoreWhitespace::All {
        let mut left_filtered = Vec::new();
        let mut left_orig_rows = Vec::new();
        for (row, line) in left_lines.iter().enumerate() {
            let norm = normalize_line_for_diff(line, mode);
            if !norm.is_empty() {
                left_filtered.push(norm);
                left_orig_rows.push(row as u32);
            }
        }
        let mut right_filtered = Vec::new();
        let mut right_orig_rows = Vec::new();
        for (row, line) in right_lines.iter().enumerate() {
            let norm = normalize_line_for_diff(line, mode);
            if !norm.is_empty() {
                right_filtered.push(norm);
                right_orig_rows.push(row as u32);
            }
        }
        let mut input: InternedInput<&str> = InternedInput::default();
        input.update_before(left_filtered.iter().map(String::as_str));
        input.update_after(right_filtered.iter().map(String::as_str));
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        let left_total = left_lines.len() as u32;
        let right_total = right_lines.len() as u32;
        return diff
            .hunks()
            .map(|hunk| {
                let left_start = left_orig_rows
                    .get(hunk.before.start as usize)
                    .copied()
                    .unwrap_or(left_total);
                let left_end = if hunk.before.is_empty() {
                    left_start
                } else {
                    left_orig_rows
                        .get(hunk.before.end.saturating_sub(1) as usize)
                        .map(|r| r + 1)
                        .unwrap_or(left_total)
                };
                let right_start = right_orig_rows
                    .get(hunk.after.start as usize)
                    .copied()
                    .unwrap_or(right_total);
                let right_end = if hunk.after.is_empty() {
                    right_start
                } else {
                    right_orig_rows
                        .get(hunk.after.end.saturating_sub(1) as usize)
                        .map(|r| r + 1)
                        .unwrap_or(right_total)
                };
                (left_start..left_end, right_start..right_end)
            })
            .collect();
    }

    let left_norm: Vec<String> = left_lines
        .iter()
        .map(|line| normalize_line_for_diff(line, mode))
        .collect();
    let right_norm: Vec<String> = right_lines
        .iter()
        .map(|line| normalize_line_for_diff(line, mode))
        .collect();
    let mut input: InternedInput<&str> = InternedInput::default();
    input.update_before(left_norm.iter().map(String::as_str));
    input.update_after(right_norm.iter().map(String::as_str));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    diff.hunks()
        .map(|hunk| (hunk.before, hunk.after))
        .collect()
}

/// Computes merged visible line ranges for collapsing unchanged fragments around hunks.
/// Returns pairs of `(left_ranges, right_ranges)` representing kept excerpts.
pub fn visible_ranges_for_hunks(
    hunks: &[DiffHunkInfo],
    left_total: u32,
    right_total: u32,
    context_lines: u32,
) -> (Vec<Range<u32>>, Vec<Range<u32>>) {
    if hunks.is_empty() {
        let l_end = left_total.min(context_lines.saturating_mul(2).max(1));
        let r_end = right_total.min(context_lines.saturating_mul(2).max(1));
        let l = if left_total == 0 { Vec::new() } else { vec![0..l_end] };
        let r = if right_total == 0 { Vec::new() } else { vec![0..r_end] };
        return (l, r);
    }

    let mut left_ranges: Vec<Range<u32>> = Vec::new();
    let mut right_ranges: Vec<Range<u32>> = Vec::new();

    for hunk in hunks {
        let l_start = hunk.left_rows.start.saturating_sub(context_lines);
        let l_end = (hunk.left_rows.end.saturating_add(context_lines)).min(left_total);
        let r_start = hunk.right_rows.start.saturating_sub(context_lines);
        let r_end = (hunk.right_rows.end.saturating_add(context_lines)).min(right_total);

        if let Some(prev) = left_ranges.last_mut()
            && l_start <= prev.end
        {
            prev.end = prev.end.max(l_end);
        } else {
            left_ranges.push(l_start..l_end.max(l_start));
        }

        if let Some(prev) = right_ranges.last_mut()
            && r_start <= prev.end
        {
            prev.end = prev.end.max(r_end);
        } else {
            right_ranges.push(r_start..r_end.max(r_start));
        }
    }

    (left_ranges, right_ranges)
}

/// Maps a scroll top row in the source pane to the corresponding aligned row in the target pane
/// using piecewise-linear interpolation between diff hunks (matching IntelliJ's synced scrolling).
pub fn map_scroll_row(
    source_row: f64,
    hunks: &[DiffHunkInfo],
    source_is_left: bool,
    _source_total: u32,
    target_total: u32,
) -> f64 {
    if source_row <= 0.0 || target_total == 0 {
        return 0.0;
    }

    let mut prev_src_end = 0.0_f64;
    let mut prev_tgt_end = 0.0_f64;

    for hunk in hunks {
        let (src, tgt) = if source_is_left {
            (&hunk.left_rows, &hunk.right_rows)
        } else {
            (&hunk.right_rows, &hunk.left_rows)
        };
        let src_start = src.start as f64;
        let src_end = src.end as f64;
        let tgt_start = tgt.start as f64;
        let tgt_end = tgt.end as f64;

        if source_row < src_start {
            let delta = source_row - prev_src_end;
            return (prev_tgt_end + delta).max(0.0).min(target_total as f64);
        }

        if source_row <= src_end {
            let src_len = src_end - src_start;
            let tgt_len = tgt_end - tgt_start;
            if src_len <= f64::EPSILON {
                return tgt_start.max(0.0).min(target_total as f64);
            }
            let ratio = ((source_row - src_start) / src_len).clamp(0.0, 1.0);
            return (tgt_start + ratio * tgt_len)
                .max(0.0)
                .min(target_total as f64);
        }

        prev_src_end = src_end;
        prev_tgt_end = tgt_end;
    }

    let delta = source_row - prev_src_end;
    (prev_tgt_end + delta).max(0.0).min(target_total as f64)
}

/// Returns the next or previous hunk index wrapping around.
pub fn step_hunk_index(current: Option<usize>, count: usize, forward: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match (current, forward) {
        (None, true) => Some(0),
        (None, false) => Some(count - 1),
        (Some(idx), true) => Some((idx + 1) % count),
        (Some(idx), false) => Some(if idx == 0 { count - 1 } else { idx - 1 }),
    }
}

/// Builds a unified view representation (each entry is a line or a collapsed marker).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnifiedLine {
    Context {
        left_line: u32,
        right_line: u32,
        text: String,
    },
    Deleted {
        left_line: u32,
        text: String,
        hunk_index: usize,
        word_ranges: Vec<Range<usize>>,
    },
    Added {
        right_line: u32,
        text: String,
        hunk_index: usize,
        word_ranges: Vec<Range<usize>>,
    },
    Collapsed {
        hidden_lines: u32,
    },
}

pub fn build_unified_lines(
    left_text: &str,
    right_text: &str,
    diff: &ComputedDiff,
    collapse_unchanged: bool,
    context_lines: u32,
) -> Vec<UnifiedLine> {
    let left_lines = split_lines_keeping_ends(left_text);
    let right_lines = split_lines_keeping_ends(right_text);
    let left_offsets = line_start_offsets(left_text);
    let right_offsets = line_start_offsets(right_text);

    let mut out = Vec::new();
    let mut left_cursor = 0u32;
    let mut right_cursor = 0u32;

    let push_context = |out: &mut Vec<UnifiedLine>,
                        l_start: u32,
                        r_start: u32,
                        count: u32,
                        leading_only: bool,
                        trailing_only: bool| {
        if count == 0 {
            return;
        }
        if !collapse_unchanged || count <= context_lines * 2 + 1 {
            for offset in 0..count {
                let l_idx = (l_start + offset) as usize;
                let text = left_lines
                    .get(l_idx)
                    .copied()
                    .unwrap_or("")
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                out.push(UnifiedLine::Context {
                    left_line: l_start + offset + 1,
                    right_line: r_start + offset + 1,
                    text,
                });
            }
            return;
        }

        let head = if leading_only { 0 } else { context_lines.min(count) };
        let tail = if trailing_only {
            0
        } else {
            context_lines.min(count.saturating_sub(head))
        };
        let hidden = count.saturating_sub(head + tail);

        for offset in 0..head {
            let l_idx = (l_start + offset) as usize;
            let text = left_lines
                .get(l_idx)
                .copied()
                .unwrap_or("")
                .trim_end_matches(&['\r', '\n'][..])
                .to_string();
            out.push(UnifiedLine::Context {
                left_line: l_start + offset + 1,
                right_line: r_start + offset + 1,
                text,
            });
        }
        if hidden > 0 {
            out.push(UnifiedLine::Collapsed {
                hidden_lines: hidden,
            });
        }
        for offset in (count - tail)..count {
            let l_idx = (l_start + offset) as usize;
            let text = left_lines
                .get(l_idx)
                .copied()
                .unwrap_or("")
                .trim_end_matches(&['\r', '\n'][..])
                .to_string();
            out.push(UnifiedLine::Context {
                left_line: l_start + offset + 1,
                right_line: r_start + offset + 1,
                text,
            });
        }
    };

    for (hunk_index, hunk) in diff.hunks.iter().enumerate() {
        let unchanged = hunk.left_rows.start.saturating_sub(left_cursor);
        push_context(
            &mut out,
            left_cursor,
            right_cursor,
            unchanged,
            hunk_index == 0,
            false,
        );

        for row in hunk.left_rows.clone() {
            let line_start = left_offsets.get(row as usize).copied().unwrap_or(0);
            let raw = left_lines.get(row as usize).copied().unwrap_or("");
            let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
            let line_end = line_start + trimmed.len();
            let word_ranges = hunk
                .left_word_ranges
                .iter()
                .filter_map(|range| {
                    let start = range.start.max(line_start);
                    let end = range.end.min(line_end);
                    (start < end).then(|| (start - line_start)..(end - line_start))
                })
                .collect();
            out.push(UnifiedLine::Deleted {
                left_line: row + 1,
                text: trimmed.to_string(),
                hunk_index,
                word_ranges,
            });
        }

        for row in hunk.right_rows.clone() {
            let line_start = right_offsets.get(row as usize).copied().unwrap_or(0);
            let raw = right_lines.get(row as usize).copied().unwrap_or("");
            let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
            let line_end = line_start + trimmed.len();
            let word_ranges = hunk
                .right_word_ranges
                .iter()
                .filter_map(|range| {
                    let start = range.start.max(line_start);
                    let end = range.end.min(line_end);
                    (start < end).then(|| (start - line_start)..(end - line_start))
                })
                .collect();
            out.push(UnifiedLine::Added {
                right_line: row + 1,
                text: trimmed.to_string(),
                hunk_index,
                word_ranges,
            });
        }

        left_cursor = hunk.left_rows.end;
        right_cursor = hunk.right_rows.end;
    }

    let remaining = (left_lines.len() as u32).saturating_sub(left_cursor);
    push_context(&mut out, left_cursor, right_cursor, remaining, false, true);

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_diff_add_delete_modify() {
        let left = "a\nb\nc\nd\n";
        let right = "a\nB\nd\ne\n";
        let diff = compute_diff(left, right, IgnoreWhitespace::None, true);
        assert_eq!(diff.difference_count(), 2);
        assert_eq!(diff.summary_label(), "2 differences");
        assert_eq!(diff.hunks[0].kind, DiffHunkKind::Modified);
        assert_eq!(diff.hunks[0].left_rows, 1..3);
        assert_eq!(diff.hunks[0].right_rows, 1..2);
        assert_eq!(diff.hunks[1].kind, DiffHunkKind::Added);
        assert_eq!(diff.hunks[1].left_rows, 4..4);
        assert_eq!(diff.hunks[1].right_rows, 3..4);
    }

    #[test]
    fn test_word_diff_highlights() {
        let left = "let count = 1;\n";
        let right = "let count = 42;\n";
        let diff = compute_diff(left, right, IgnoreWhitespace::None, true);
        assert_eq!(diff.hunks.len(), 1);
        assert!(!diff.hunks[0].left_word_ranges.is_empty());
        assert!(!diff.hunks[0].right_word_ranges.is_empty());
        let l_word = &left[diff.hunks[0].left_word_ranges[0].clone()];
        let r_word = &right[diff.hunks[0].right_word_ranges[0].clone()];
        assert_eq!(l_word, "1");
        assert_eq!(r_word, "42");
    }

    #[test]
    fn test_ignore_whitespace_modes() {
        let left = "fn main() {\n    let x = 1;\n}\n";
        let right = "fn main() {\n  let x = 1;\n\n}\n";

        let strict = compute_diff(left, right, IgnoreWhitespace::None, false);
        assert!(!strict.hunks.is_empty());

        let trim = compute_diff(left, right, IgnoreWhitespace::LeadingAndTrailing, false);
        assert_eq!(trim.hunks.len(), 1);

        let all = compute_diff(left, right, IgnoreWhitespace::All, false);
        assert_eq!(all.hunks.len(), 0);
        assert_eq!(all.summary_label(), "No differences");
    }

    #[test]
    fn test_visible_ranges_collapse_unchanged() {
        let left: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let right: String = (0..30)
            .map(|i| {
                if i == 15 {
                    "CHANGED\n".to_string()
                } else {
                    format!("line {i}\n")
                }
            })
            .collect();
        let diff = compute_diff(&left, &right, IgnoreWhitespace::None, false);
        let (l_ranges, r_ranges) =
            visible_ranges_for_hunks(&diff.hunks, diff.left_line_count, diff.right_line_count, 3);
        assert_eq!(l_ranges, vec![12..19]);
        assert_eq!(r_ranges, vec![12..19]);
    }

    #[test]
    fn test_scroll_row_mapping_across_insertion() {
        let left = "a\nb\nc\nd\n";
        let right = "a\nb\nX\nY\nZ\nc\nd\n";
        let diff = compute_diff(left, right, IgnoreWhitespace::None, false);
        assert_eq!(map_scroll_row(0.0, &diff.hunks, true, 4, 7), 0.0);
        assert_eq!(map_scroll_row(1.0, &diff.hunks, true, 4, 7), 1.0);
        assert_eq!(map_scroll_row(3.0, &diff.hunks, true, 4, 7), 6.0);
        assert_eq!(map_scroll_row(6.0, &diff.hunks, false, 7, 4), 3.0);
    }

    #[test]
    fn test_step_hunk_index_wraps() {
        assert_eq!(step_hunk_index(None, 0, true), None);
        assert_eq!(step_hunk_index(None, 3, true), Some(0));
        assert_eq!(step_hunk_index(None, 3, false), Some(2));
        assert_eq!(step_hunk_index(Some(2), 3, true), Some(0));
        assert_eq!(step_hunk_index(Some(0), 3, false), Some(2));
    }

    #[test]
    fn test_build_unified_lines_collapses() {
        let left: String = (0..20).map(|i| format!("l{i}\n")).collect();
        let right: String = (0..20)
            .map(|i| {
                if i == 10 {
                    "NEW\n".to_string()
                } else {
                    format!("l{i}\n")
                }
            })
            .collect();
        let diff = compute_diff(&left, &right, IgnoreWhitespace::None, false);
        let lines = build_unified_lines(&left, &right, &diff, true, 2);
        assert!(lines.iter().any(|l| matches!(l, UnifiedLine::Collapsed { .. })));
        assert!(lines.iter().any(|l| matches!(l, UnifiedLine::Deleted { .. })));
        assert!(lines.iter().any(|l| matches!(l, UnifiedLine::Added { .. })));
    }
}
