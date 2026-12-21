//! Pure merge state model ported from OpenIDEA's `mergeModel.ts`.

use std::ops::Range;

use crate::diff3::{ChangeKind, merge_changes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeSide {
    Left,
    Right,
}

impl MergeSide {
    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeChange {
    /// Byte range in the current result document.
    pub result_range: Range<usize>,
    pub kind: ChangeKind,
    pub left: String,
    pub base: String,
    pub right: String,
    /// Byte range in the left (yours) document.
    pub left_range: Range<usize>,
    /// Byte range in the right (theirs) document.
    pub right_range: Range<usize>,
    /// Auto-resolved word-level merge text for simple conflicts.
    pub auto: Option<String>,
    pub done_left: bool,
    pub done_right: bool,
    /// True after one side of a conflict has been applied and the other side is still pending.
    pub oneside: bool,
}

impl MergeChange {
    pub fn is_resolved(&self) -> bool {
        self.done_left && self.done_right
    }

    pub fn is_conflict(&self) -> bool {
        self.kind == ChangeKind::Conflict
    }

    pub fn is_done(&self, side: MergeSide) -> bool {
        match side {
            MergeSide::Left => self.done_left,
            MergeSide::Right => self.done_right,
        }
    }

    pub fn set_done(&mut self, side: MergeSide, value: bool) {
        match side {
            MergeSide::Left => self.done_left = value,
            MergeSide::Right => self.done_right = value,
        }
    }

    pub fn changes_side(&self, side: MergeSide) -> bool {
        match self.kind {
            ChangeKind::Both | ChangeKind::Conflict => true,
            ChangeKind::Left => side == MergeSide::Left,
            ChangeKind::Right => side == MergeSide::Right,
        }
    }

    pub fn text_of(&self, side: MergeSide) -> &str {
        match side {
            MergeSide::Left => &self.left,
            MergeSide::Right => &self.right,
        }
    }

    pub fn settle(&mut self) {
        self.done_left = true;
        self.done_right = true;
    }

    pub fn was_edited_in_result(&self, result_text: &str) -> bool {
        let slice = result_text
            .get(self.result_range.clone())
            .unwrap_or_default();
        slice != self.base
    }

    pub fn can_resolve_automatically(&self, result_text: &str, side: Option<MergeSide>) -> bool {
        if self.was_edited_in_result(result_text) {
            return false;
        }
        if self.is_conflict() {
            return side.is_none()
                && self.auto.is_some()
                && !self.done_left
                && !self.done_right;
        }
        if self.is_resolved() {
            return false;
        }
        match side {
            None => true,
            Some(s) => self.changes_side(s),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeSummary {
    pub pending: usize,
    pub conflicts: usize,
    pub can_apply_left: bool,
    pub can_apply_all: bool,
    pub can_apply_right: bool,
    pub can_resolve_simple: bool,
    pub can_revert: bool,
}

impl MergeSummary {
    pub fn status_text(&self) -> String {
        if self.pending == 0 {
            return "All changes processed".to_string();
        }
        let changes_part = if self.pending == 1 {
            "1 change left".to_string()
        } else {
            format!("{} changes left", self.pending)
        };
        if self.conflicts == 0 {
            changes_part
        } else if self.conflicts == 1 {
            format!("{changes_part}, 1 conflict")
        } else {
            format!("{changes_part}, {} conflicts", self.conflicts)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeEdit {
    pub range: Range<usize>,
    pub replacement: String,
}

#[derive(Clone, Debug)]
pub struct MergeModel {
    pub left_text: String,
    pub base_text: String,
    pub right_text: String,
    pub result_text: String,
    pub changes: Vec<MergeChange>,
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl MergeModel {
    /// Initializes a merge model where `result_text` starts at `base`.
    pub fn start(left: &str, base: &str, right: &str) -> Self {
        let left_text = normalize_newlines(left);
        let base_text = normalize_newlines(base);
        let right_text = normalize_newlines(right);

        let found = merge_changes(&left_text, &base_text, &right_text);
        let changes = found
            .into_iter()
            .map(|c| MergeChange {
                result_range: c.base_range,
                kind: c.kind,
                left: c.left,
                base: c.base,
                right: c.right,
                left_range: c.left_range,
                right_range: c.right_range,
                auto: c.auto,
                done_left: false,
                done_right: false,
                oneside: false,
            })
            .collect();

        Self {
            left_text,
            base_text: base_text.clone(),
            right_text,
            result_text: base_text,
            changes,
        }
    }

    pub fn summarize(&self) -> MergeSummary {
        let pending = self.changes.iter().filter(|c| !c.is_resolved()).count();
        let conflicts = self
            .changes
            .iter()
            .filter(|c| !c.is_resolved() && c.is_conflict())
            .count();
        let can_apply_left = self.changes.iter().any(|c| {
            !c.is_conflict() && c.can_resolve_automatically(&self.result_text, Some(MergeSide::Left))
        });
        let can_apply_all = self.changes.iter().any(|c| {
            !c.is_conflict() && c.can_resolve_automatically(&self.result_text, None)
        });
        let can_apply_right = self.changes.iter().any(|c| {
            !c.is_conflict()
                && c.can_resolve_automatically(&self.result_text, Some(MergeSide::Right))
        });
        let can_resolve_simple = self
            .changes
            .iter()
            .any(|c| c.can_resolve_automatically(&self.result_text, None));
        let can_revert = self.changes.iter().any(|c| c.is_resolved());

        MergeSummary {
            pending,
            conflicts,
            can_apply_left,
            can_apply_all,
            can_apply_right,
            can_resolve_simple,
            can_revert,
        }
    }

    /// Updates `result_text` and shifts all change byte ranges after an external text edit.
    pub fn apply_external_edit(&mut self, range: Range<usize>, new_text_len: usize, updated_full_text: String) {
        let old_len = range.end.saturating_sub(range.start);
        let delta = new_text_len as isize - old_len as isize;
        for change in &mut self.changes {
            if change.result_range.end <= range.start {
                continue;
            }
            if change.result_range.start >= range.end {
                change.result_range.start =
                    (change.result_range.start as isize + delta).max(0) as usize;
                change.result_range.end =
                    (change.result_range.end as isize + delta).max(0) as usize;
            } else {
                // Edit overlaps this change range: expand/contract the end while clamping start.
                if range.start < change.result_range.start {
                    change.result_range.start = range.start;
                }
                change.result_range.end = (change.result_range.end as isize + delta)
                    .max(change.result_range.start as isize)
                    as usize;
            }
        }
        self.result_text = updated_full_text;
    }

    /// Syncs `result_text` directly with an edited buffer snapshot by finding the common prefix/suffix.
    pub fn sync_result_text(&mut self, new_text: String) {
        if new_text == self.result_text {
            return;
        }
        let old_bytes = self.result_text.as_bytes();
        let new_bytes = new_text.as_bytes();
        let mut prefix = 0usize;
        let max_prefix = old_bytes.len().min(new_bytes.len());
        while prefix < max_prefix && old_bytes[prefix] == new_bytes[prefix] {
            prefix += 1;
        }
        while !self.result_text.is_char_boundary(prefix) || !new_text.is_char_boundary(prefix) {
            prefix = prefix.saturating_sub(1);
        }

        let mut old_end = old_bytes.len();
        let mut new_end = new_bytes.len();
        while old_end > prefix && new_end > prefix && old_bytes[old_end - 1] == new_bytes[new_end - 1]
        {
            old_end -= 1;
            new_end -= 1;
        }
        while !self.result_text.is_char_boundary(old_end) || !new_text.is_char_boundary(new_end) {
            old_end = (old_end + 1).min(old_bytes.len());
            new_end = (new_end + 1).min(new_bytes.len());
        }

        self.apply_external_edit(prefix..old_end, new_end - prefix, new_text);
    }

    fn apply_edits(&mut self, mut edits: Vec<(usize, MergeEdit)>) -> Vec<MergeEdit> {
        // Apply from the end backwards so earlier byte offsets remain valid.
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.1.range.start));
        let applied: Vec<MergeEdit> = edits.iter().map(|(_, e)| e.clone()).collect();
        for (index, edit) in edits {
            let old_len = edit.range.end.saturating_sub(edit.range.start);
            let new_len = edit.replacement.len();
            let delta = new_len as isize - old_len as isize;
            if edit.range.start <= self.result_text.len()
                && edit.range.end <= self.result_text.len()
            {
                self.result_text
                    .replace_range(edit.range.clone(), &edit.replacement);
            }
            for (i, change) in self.changes.iter_mut().enumerate() {
                if i == index {
                    change.result_range.end = change.result_range.start + new_len;
                } else if change.result_range.start >= edit.range.end {
                    change.result_range.start =
                        (change.result_range.start as isize + delta).max(0) as usize;
                    change.result_range.end =
                        (change.result_range.end as isize + delta).max(0) as usize;
                }
            }
        }
        applied
    }

    /// Accepts `side` for chunk `index`. If `resolve` is false on a conflict, the other side remains
    /// pending and can still be appended afterwards (matching IntelliJ).
    pub fn accept_chunk(&mut self, index: usize, side: MergeSide, resolve: bool) -> Option<MergeEdit> {
        let change = self.changes.get(index)?;
        if change.is_done(side) {
            return None;
        }
        if !change.changes_side(side) {
            let change = &mut self.changes[index];
            change.settle();
            return None;
        }
        let text = change.text_of(side).to_string();
        if !change.is_conflict() {
            let range = change.result_range.clone();
            self.changes[index].settle();
            let edits = self.apply_edits(vec![(
                index,
                MergeEdit {
                    range,
                    replacement: text,
                },
            )]);
            return edits.into_iter().next();
        }

        if !change.oneside {
            let partial = !resolve && !change.text_of(side.opposite()).is_empty();
            let range = change.result_range.clone();
            let change = &mut self.changes[index];
            if partial {
                change.oneside = true;
                change.set_done(side, true);
            } else {
                change.settle();
            }
            let edits = self.apply_edits(vec![(
                index,
                MergeEdit {
                    range,
                    replacement: text,
                },
            )]);
            return edits.into_iter().next();
        }

        // Second side of a conflict: append after the already-applied first side.
        let existing = self
            .result_text
            .get(change.result_range.clone())
            .unwrap_or_default();
        let insert = if !existing.is_empty() && !existing.ends_with('\n') {
            format!("\n{text}")
        } else {
            text
        };
        let combined = format!("{existing}{insert}");
        let range = change.result_range.clone();
        let change = &mut self.changes[index];
        if resolve {
            change.settle();
        } else {
            change.set_done(side, true);
        }
        let edits = self.apply_edits(vec![(
            index,
            MergeEdit {
                range,
                replacement: combined,
            },
        )]);
        edits.into_iter().next()
    }

    /// Ignores the change of `side` (or both sides if `side` is `None`).
    pub fn ignore_chunk(&mut self, index: usize, side: Option<MergeSide>) -> bool {
        let Some(change) = self.changes.get_mut(index) else {
            return false;
        };
        let changed = match (change.is_conflict(), side) {
            (true, Some(s)) if !change.is_done(s) => {
                change.set_done(s, true);
                true
            }
            (_, _) if !change.is_resolved() => {
                change.settle();
                true
            }
            _ => false,
        };
        changed
    }

    /// Applies all non-conflicting changes from `side` (or either side when `side` is `None`).
    pub fn apply_non_conflicting(&mut self, side: Option<MergeSide>) -> Vec<MergeEdit> {
        let mut edits = Vec::new();
        for index in 0..self.changes.len() {
            let change = &self.changes[index];
            if change.is_conflict() || !change.can_resolve_automatically(&self.result_text, side) {
                continue;
            }
            let chosen = side.unwrap_or_else(|| {
                if change.changes_side(MergeSide::Left) {
                    MergeSide::Left
                } else {
                    MergeSide::Right
                }
            });
            let replacement = change.text_of(chosen).to_string();
            let range = change.result_range.clone();
            edits.push((
                index,
                MergeEdit { range, replacement },
            ));
        }
        for (index, _) in &edits {
            self.changes[*index].settle();
        }
        self.apply_edits(edits)
    }

    /// Resolves all non-conflicting changes and simple word-level conflicts.
    pub fn resolve_simple(&mut self) -> Vec<MergeEdit> {
        let mut edits = Vec::new();
        for index in 0..self.changes.len() {
            let change = &self.changes[index];
            if !change.can_resolve_automatically(&self.result_text, None) {
                continue;
            }
            let replacement = if change.is_conflict() {
                match &change.auto {
                    Some(auto) => auto.clone(),
                    None => continue,
                }
            } else {
                let side = if change.changes_side(MergeSide::Left) {
                    MergeSide::Left
                } else {
                    MergeSide::Right
                };
                change.text_of(side).to_string()
            };
            let range = change.result_range.clone();
            edits.push((index, MergeEdit { range, replacement }));
        }
        for (index, _) in &edits {
            self.changes[*index].settle();
        }
        self.apply_edits(edits)
    }

    /// Reverts all resolved changes back to the merge base.
    pub fn revert_resolved(&mut self) -> Vec<MergeEdit> {
        let mut edits = Vec::new();
        for index in 0..self.changes.len() {
            if !self.changes[index].is_resolved() {
                continue;
            }
            let range = self.changes[index].result_range.clone();
            let replacement = self.changes[index].base.clone();
            edits.push((index, MergeEdit { range, replacement }));
        }
        for (index, _) in &edits {
            let change = &mut self.changes[*index];
            change.oneside = false;
            change.done_left = false;
            change.done_right = false;
        }
        self.apply_edits(edits)
    }

    /// Returns the index of the next or previous unresolved change wrapping around.
    pub fn step_unresolved(&self, current: Option<usize>, forward: bool) -> Option<usize> {
        let unresolved: Vec<usize> = self
            .changes
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| (!c.is_resolved()).then_some(idx))
            .collect();
        if unresolved.is_empty() {
            return None;
        }
        let pos = current.and_then(|c| unresolved.iter().position(|&idx| idx == c));
        match (pos, forward) {
            (None, true) => Some(unresolved[0]),
            (None, false) => Some(unresolved[unresolved.len() - 1]),
            (Some(p), true) => Some(unresolved[(p + 1) % unresolved.len()]),
            (Some(p), false) => {
                let prev = if p == 0 { unresolved.len() - 1 } else { p - 1 };
                Some(unresolved[prev])
            }
        }
    }

    /// Converts a byte range in `text` to a 0-based inclusive-exclusive line range.
    pub fn byte_range_to_rows(text: &str, range: &Range<usize>) -> Range<u32> {
        let start = range.start.min(text.len());
        let end = range.end.min(text.len());
        let start_row = text[..start].bytes().filter(|b| *b == b'\n').count() as u32;
        if start == end {
            return start_row..start_row;
        }
        let mut end_row = text[..end].bytes().filter(|b| *b == b'\n').count() as u32;
        if !text[start..end].ends_with('\n') {
            end_row += 1;
        }
        start_row..end_row.max(start_row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_model_apply_non_conflicting() {
        let base = "a\nb\nc\nd\n";
        let left = "A\nb\nc\nd\n";
        let right = "a\nb\nc\nD\n";

        let mut model = MergeModel::start(left, base, right);
        assert_eq!(model.result_text, base);
        let summary = model.summarize();
        assert_eq!(summary.pending, 2);
        assert_eq!(summary.conflicts, 0);
        assert!(summary.can_apply_left);
        assert!(summary.can_apply_right);
        assert!(summary.can_apply_all);
        assert_eq!(summary.status_text(), "2 changes left");

        model.apply_non_conflicting(None);
        assert_eq!(model.result_text, "A\nb\nc\nD\n");
        let after = model.summarize();
        assert_eq!(after.pending, 0);
        assert_eq!(after.status_text(), "All changes processed");
        assert!(after.can_revert);
    }

    #[test]
    fn test_merge_model_conflict_accept_left_then_right() {
        let base = "head\nbody\ntail\n";
        let left = "head\nours\ntail\n";
        let right = "head\ntheirs\ntail\n";

        let mut model = MergeModel::start(left, base, right);
        let summary = model.summarize();
        assert_eq!(summary.pending, 1);
        assert_eq!(summary.conflicts, 1);
        assert_eq!(summary.status_text(), "1 change left, 1 conflict");

        model.accept_chunk(0, MergeSide::Left, false);
        assert_eq!(model.result_text, "head\nours\ntail\n");
        assert!(!model.changes[0].is_resolved());
        assert!(model.changes[0].oneside);

        model.accept_chunk(0, MergeSide::Right, false);
        assert_eq!(model.result_text, "head\nours\ntheirs\ntail\n");
        assert!(model.changes[0].is_resolved());
    }

    #[test]
    fn test_merge_model_ignore_chunk() {
        let base = "a\nb\nc\n";
        let left = "a\nL\nc\n";
        let right = "a\nR\nc\n";
        let mut model = MergeModel::start(left, base, right);
        assert!(model.ignore_chunk(0, Some(MergeSide::Left)));
        assert!(!model.changes[0].is_resolved());
        assert!(model.ignore_chunk(0, Some(MergeSide::Right)));
        assert!(model.changes[0].is_resolved());
        assert_eq!(model.result_text, base);
    }

    #[test]
    fn test_merge_model_resolve_simple_and_revert() {
        let base = "fn f(a: i32) { a }\n";
        let left = "fn g(a: i32) { a }\n";
        let right = "fn f(b: i32) { b }\n";

        let mut model = MergeModel::start(left, base, right);
        assert!(model.summarize().can_resolve_simple);
        model.resolve_simple();
        assert_eq!(model.result_text, "fn g(b: i32) { b }\n");
        assert_eq!(model.summarize().pending, 0);

        model.revert_resolved();
        assert_eq!(model.result_text, base);
        assert_eq!(model.summarize().pending, 1);
        assert_eq!(model.summarize().conflicts, 1);
    }

    #[test]
    fn test_merge_model_apply_left_only() {
        let base = "1\n2\n3\n4\n";
        let left = "ONE\n2\n3\n4\n";
        let right = "1\n2\n3\nFOUR\n";
        let mut model = MergeModel::start(left, base, right);
        model.apply_non_conflicting(Some(MergeSide::Left));
        assert_eq!(model.result_text, "ONE\n2\n3\nFOUR\n".replace("FOUR", "4"));
        assert_eq!(model.summarize().pending, 1);
        assert!(!model.summarize().can_apply_left);
        assert!(model.summarize().can_apply_right);
    }

    #[test]
    fn test_merge_model_crlf_normalization() {
        let base = "a\r\nb\r\n";
        let left = "a\r\nB\r\n";
        let right = "a\r\nb\r\n";
        let model = MergeModel::start(left, base, right);
        assert_eq!(model.result_text, "a\nb\n");
        assert_eq!(model.changes.len(), 1);
        assert_eq!(model.changes[0].kind, ChangeKind::Left);
    }
}
