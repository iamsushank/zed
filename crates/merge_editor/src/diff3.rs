//! Three-way merge algorithm ported from OpenIDEA's `mergeDiff3.ts` / IntelliJ's `MergeRangeUtil`.

use std::ops::Range;

use imara_diff::{Algorithm, Diff, InternedInput};

/// Which sides changed a stretch, and whether the changes agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Left,
    Right,
    Both,
    Conflict,
}

/// A cluster of token ranges where at least one side differs from the base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cluster {
    pub left: Range<usize>,
    pub base: Range<usize>,
    pub right: Range<usize>,
}

/// One stretch that at least one side changed, with byte offsets and text from each version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChange {
    pub base_range: Range<usize>,
    pub left_range: Range<usize>,
    pub right_range: Range<usize>,
    pub left: String,
    pub base: String,
    pub right: String,
    pub kind: ChangeKind,
    /// Word-level merge of a conflict when both sides edited disjoint words.
    pub auto: Option<String>,
}

/// Computes diff hunks between `base` and `side` token sequences as `(from_base, to_base, from_side, to_side)`.
fn token_deltas(base: &[&str], side: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    let mut input: InternedInput<&str> = InternedInput::default();
    input.update_before(base.iter().copied());
    input.update_after(side.iter().copied());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    diff.hunks()
        .map(|hunk| {
            (
                hunk.before.start as usize..hunk.before.end as usize,
                hunk.after.start as usize..hunk.after.end as usize,
            )
        })
        .collect()
}

/// Finds the stretches of `base` that either `left` or `right` changed.
/// Overlapping or adjacent changes from the two sides merge into a single cluster (as in IntelliJ).
pub fn diff3(left: &[&str], base: &[&str], right: &[&str]) -> Vec<Cluster> {
    let left_changes = token_deltas(base, left);
    let right_changes = token_deltas(base, right);

    let mut clusters = Vec::new();
    let mut left_idx = 0usize;
    let mut right_idx = 0usize;
    let mut shift_left = 0isize;
    let mut shift_right = 0isize;

    while left_idx < left_changes.len() || right_idx < right_changes.len() {
        let take_left = left_idx < left_changes.len()
            && (right_idx >= right_changes.len()
                || left_changes[left_idx].0.start <= right_changes[right_idx].0.start);

        let first = if take_left {
            let item = &left_changes[left_idx];
            left_idx += 1;
            item
        } else {
            let item = &right_changes[right_idx];
            right_idx += 1;
            item
        };

        let start = first.0.start;
        let mut end = first.0.end;
        let mut grow_left = 0isize;
        let mut grow_right = 0isize;

        let delta = (first.1.end as isize - first.1.start as isize)
            - (first.0.end as isize - first.0.start as isize);
        if take_left {
            grow_left += delta;
        } else {
            grow_right += delta;
        }

        let mut progressed = true;
        while progressed {
            progressed = false;
            while left_idx < left_changes.len() && left_changes[left_idx].0.start <= end {
                let change = &left_changes[left_idx];
                left_idx += 1;
                end = end.max(change.0.end);
                grow_left += (change.1.end as isize - change.1.start as isize)
                    - (change.0.end as isize - change.0.start as isize);
                progressed = true;
            }
            while right_idx < right_changes.len() && right_changes[right_idx].0.start <= end {
                let change = &right_changes[right_idx];
                right_idx += 1;
                end = end.max(change.0.end);
                grow_right += (change.1.end as isize - change.1.start as isize)
                    - (change.0.end as isize - change.0.start as isize);
                progressed = true;
            }
        }

        let left_start = (start as isize + shift_left).max(0) as usize;
        let left_end = (end as isize + shift_left + grow_left).max(left_start as isize) as usize;
        let right_start = (start as isize + shift_right).max(0) as usize;
        let right_end = (end as isize + shift_right + grow_right).max(right_start as isize) as usize;

        clusters.push(Cluster {
            base: start..end,
            left: left_start..left_end,
            right: right_start..right_end,
        });

        shift_left += grow_left;
        shift_right += grow_right;
    }

    clusters
}

/// Classifies a stretch from its texts in each version. Returns `None` when neither side changed.
pub fn classify<F>(left: &str, base: &str, right: &str, same: F) -> Option<ChangeKind>
where
    F: Fn(&str, &str) -> bool,
{
    if base.is_empty() {
        if left.is_empty() && right.is_empty() {
            return None;
        }
        if left.is_empty() {
            return Some(ChangeKind::Right);
        }
        if right.is_empty() {
            return Some(ChangeKind::Left);
        }
        return Some(if same(left, right) {
            ChangeKind::Both
        } else {
            ChangeKind::Conflict
        });
    }
    if left.is_empty() && right.is_empty() {
        return Some(ChangeKind::Both);
    }
    let unchanged_left = same(base, left);
    let unchanged_right = same(base, right);
    if unchanged_left && unchanged_right {
        return None;
    }
    if unchanged_left {
        return Some(ChangeKind::Right);
    }
    if unchanged_right {
        return Some(ChangeKind::Left);
    }
    Some(if same(left, right) {
        ChangeKind::Both
    } else {
        ChangeKind::Conflict
    })
}

/// Splits text into lines keeping terminators so joining them reproduces `text` exactly.
pub fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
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

/// Splits text into words, punctuation, line breaks, and horizontal whitespace runs.
pub fn split_words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch.is_alphanumeric() || ch == '_' {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if next_ch.is_alphanumeric() || next_ch == '_' {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(&text[start..end]);
        } else if ch == '\r' {
            let mut end = start + 1;
            if let Some(&(next_idx, '\n')) = chars.peek() {
                end = next_idx + 1;
                chars.next();
            }
            out.push(&text[start..end]);
        } else if ch == '\n' {
            out.push(&text[start..start + 1]);
        } else if ch.is_whitespace() {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if next_ch.is_whitespace() && next_ch != '\n' && next_ch != '\r' {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(&text[start..end]);
        } else {
            out.push(&text[start..start + ch.len_utf8()]);
        }
    }
    out
}

fn line_offsets(lines: &[&str]) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(lines.len() + 1);
    let mut cursor = 0usize;
    offsets.push(0);
    for line in lines {
        cursor += line.len();
        offsets.push(cursor);
    }
    offsets
}

/// Computes the line-level three-way merge changes between `left`, `base`, and `right`.
pub fn merge_changes(left: &str, base: &str, right: &str) -> Vec<TextChange> {
    let left_lines = split_lines(left);
    let base_lines = split_lines(base);
    let right_lines = split_lines(right);

    let clusters = diff3(&left_lines, &base_lines, &right_lines);
    let left_offsets = line_offsets(&left_lines);
    let base_offsets = line_offsets(&base_lines);
    let right_offsets = line_offsets(&right_lines);

    let mut out = Vec::new();
    for cluster in clusters {
        let base_from = base_offsets[cluster.base.start.min(base_lines.len())];
        let base_to = base_offsets[cluster.base.end.min(base_lines.len())];
        let left_from = left_offsets[cluster.left.start.min(left_lines.len())];
        let left_to = left_offsets[cluster.left.end.min(left_lines.len())];
        let right_from = right_offsets[cluster.right.start.min(right_lines.len())];
        let right_to = right_offsets[cluster.right.end.min(right_lines.len())];

        let left_text = &left[left_from..left_to];
        let base_text = &base[base_from..base_to];
        let right_text = &right[right_from..right_to];

        let Some(kind) = classify(left_text, base_text, right_text, |a, b| a == b) else {
            continue;
        };

        let auto = if kind == ChangeKind::Conflict
            && !base_text.is_empty()
            && !left_text.is_empty()
            && !right_text.is_empty()
        {
            try_resolve(left_text, base_text, right_text)
        } else {
            None
        };

        out.push(TextChange {
            base_range: base_from..base_to,
            left_range: left_from..left_to,
            right_range: right_from..right_to,
            left: left_text.to_string(),
            base: base_text.to_string(),
            right: right_text.to_string(),
            kind,
            auto,
        });
    }

    out
}

/// Attempts a word-level three-way merge when both sides modified different words.
pub fn try_resolve(left: &str, base: &str, right: &str) -> Option<String> {
    merge_words(left, base, right, false).or_else(|| merge_words(left, base, right, true))
}

fn squash_horizontal_space(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut in_space = false;
    for ch in token.chars() {
        if ch.is_whitespace() && ch != '\n' && ch != '\r' {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(ch);
            in_space = false;
        }
    }
    out
}

fn merge_words(left: &str, base: &str, right: &str, ignore_blanks: bool) -> Option<String> {
    let left_tokens = split_words(left);
    let base_tokens = split_words(base);
    let right_tokens = split_words(right);

    let left_keys: Vec<String>;
    let base_keys: Vec<String>;
    let right_keys: Vec<String>;
    let (l_slice, b_slice, r_slice): (Vec<&str>, Vec<&str>, Vec<&str>) = if ignore_blanks {
        left_keys = left_tokens
            .iter()
            .map(|t| squash_horizontal_space(t))
            .collect();
        base_keys = base_tokens
            .iter()
            .map(|t| squash_horizontal_space(t))
            .collect();
        right_keys = right_tokens
            .iter()
            .map(|t| squash_horizontal_space(t))
            .collect();
        (
            left_keys.iter().map(String::as_str).collect(),
            base_keys.iter().map(String::as_str).collect(),
            right_keys.iter().map(String::as_str).collect(),
        )
    } else {
        (left_tokens.clone(), base_tokens.clone(), right_tokens.clone())
    };

    let clusters = diff3(&l_slice, &b_slice, &r_slice);
    let same = |a: &str, b: &str| {
        if a == b {
            true
        } else if ignore_blanks {
            squash_horizontal_space(a) == squash_horizontal_space(b)
        } else {
            false
        }
    };

    let mut out = String::new();
    let mut left_cursor = 0usize;
    let mut base_cursor = 0usize;
    let mut right_cursor = 0usize;

    for cluster in clusters {
        let gl: String = left_tokens[left_cursor..cluster.left.start.min(left_tokens.len())].concat();
        let gb: String = base_tokens[base_cursor..cluster.base.start.min(base_tokens.len())].concat();
        let gr: String = right_tokens[right_cursor..cluster.right.start.min(right_tokens.len())].concat();
        if gl != gb {
            out.push_str(&gl);
        } else if gr != gb {
            out.push_str(&gr);
        } else {
            out.push_str(&gb);
        }

        let tl: String = left_tokens[cluster.left.start.min(left_tokens.len())
            ..cluster.left.end.min(left_tokens.len())]
            .concat();
        let tb: String = base_tokens[cluster.base.start.min(base_tokens.len())
            ..cluster.base.end.min(base_tokens.len())]
            .concat();
        let tr: String = right_tokens[cluster.right.start.min(right_tokens.len())
            ..cluster.right.end.min(right_tokens.len())]
            .concat();

        let kind = classify(&tl, &tb, &tr, same);
        match kind {
            Some(ChangeKind::Conflict) => return None,
            Some(ChangeKind::Right) => out.push_str(&tr),
            Some(ChangeKind::Left) | Some(ChangeKind::Both) | None => out.push_str(&tl),
        }

        left_cursor = cluster.left.end.min(left_tokens.len());
        base_cursor = cluster.base.end.min(base_tokens.len());
        right_cursor = cluster.right.end.min(right_tokens.len());
    }

    let gl: String = left_tokens[left_cursor..left_tokens.len()].concat();
    let gb: String = base_tokens[base_cursor..base_tokens.len()].concat();
    let gr: String = right_tokens[right_cursor..right_tokens.len()].concat();
    if gl != gb {
        out.push_str(&gl);
    } else if gr != gb {
        out.push_str(&gr);
    } else {
        out.push_str(&gb);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diff3_non_conflicting_left_and_right() {
        let base = "line1\nline2\nline3\nline4\n";
        let left = "LINE1\nline2\nline3\nline4\n";
        let right = "line1\nline2\nline3\nLINE4\n";
        let changes = merge_changes(left, base, right);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].kind, ChangeKind::Left);
        assert_eq!(changes[0].left, "LINE1\n");
        assert_eq!(changes[1].kind, ChangeKind::Right);
        assert_eq!(changes[1].right, "LINE4\n");
    }

    #[test]
    fn test_diff3_identical_changes_classified_as_both() {
        let base = "a\nb\nc\n";
        let left = "a\nB\nc\n";
        let right = "a\nB\nc\n";
        let changes = merge_changes(left, base, right);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, ChangeKind::Both);
    }

    #[test]
    fn test_diff3_conflict_detection() {
        let base = "a\nb\nc\n";
        let left = "a\nleft\nc\n";
        let right = "a\nright\nc\n";
        let changes = merge_changes(left, base, right);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, ChangeKind::Conflict);
        assert!(changes[0].auto.is_none());
    }

    #[test]
    fn test_diff3_word_level_auto_resolve() {
        let base = "fn greet(name: &str) { println!(\"{}\", name); }\n";
        let left = "fn welcome(name: &str) { println!(\"{}\", name); }\n";
        let right = "fn greet(user: &str) { println!(\"{}\", user); }\n";
        let changes = merge_changes(left, base, right);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, ChangeKind::Conflict);
        assert_eq!(
            changes[0].auto.as_deref(),
            Some("fn welcome(user: &str) { println!(\"{}\", user); }\n")
        );
    }

    #[test]
    fn test_diff3_both_insert_same_spot_conflicts() {
        let base = "a\nc\n";
        let left = "a\nL\nc\n";
        let right = "a\nR\nc\n";
        let changes = merge_changes(left, base, right);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, ChangeKind::Conflict);
    }
}
