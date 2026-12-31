//! Editor › General › Code Folding › Fold by default: Imports.

use std::ops::Range;

use language::{BufferSnapshot, Node, PLAIN_TEXT, ParseStatus};
use multi_buffer::{MultiBufferOffset, ToPoint as _};
use settings::Settings as _;
use text::{Point, ToOffset as _};
use ui::{Context, Window};

use crate::{
    Editor, EditorSettings, InlayHintRefreshReason,
    display_map::{Crease, ToDisplayPoint as _},
};

/// Node kinds of the import statements of the grammars, built in or from extensions.
const IMPORT_NODE_KINDS: &[&str] = &[
    // Rust
    "use_declaration",
    "extern_crate_declaration",
    // JavaScript, TypeScript, Python, CSS
    "import_statement",
    "import_from_statement",
    "future_import_statement",
    // Go, Java, Swift, Scala
    "import_declaration",
    // Kotlin, Haskell, Protocol Buffers
    "import_header",
    "import",
    // C, C++
    "preproc_include",
    "using_declaration",
    // C#
    "using_directive",
    // PHP
    "namespace_use_declaration",
    // Dart
    "import_or_export",
    "library_name",
    "part_directive",
    "part_of_directive",
];

#[derive(Default)]
pub(crate) struct DefaultFolding {
    considered: bool,
    pending: Option<PendingFolding>,
    /// Whether an empty set of folds is a state to remember for the file, so that
    /// reopening it does not fold what the user has unfolded.
    pub(crate) keep_unfolded: bool,
}

struct PendingFolding {
    version: clock::Global,
    selections: Vec<Range<MultiBufferOffset>>,
}

impl DefaultFolding {
    pub(crate) fn copied() -> Self {
        Self {
            considered: true,
            ..Self::default()
        }
    }
}

impl Editor {
    /// Called once an editor is shown as an item of the workspace, which leaves
    /// out the editors embedded in other views.
    pub(crate) fn fold_imports_on_open(
        &mut self,
        has_remembered_folds: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.default_folding.considered, true) {
            return;
        }
        if has_remembered_folds {
            self.default_folding.keep_unfolded = true;
            return;
        }
        if !EditorSettings::get_global(cx).folding.imports || !self.mode.is_full() {
            return;
        }
        let multi_buffer = self.buffer.read(cx);
        if multi_buffer.all_diff_hunks_expanded() {
            return;
        }
        let Some(buffer) = multi_buffer.as_singleton() else {
            return;
        };
        let buffer = buffer.read(cx);
        if buffer.file().is_none() {
            return;
        }
        let version = buffer.version();
        let selections = self.selection_offsets(cx);
        self.default_folding.pending = Some(PendingFolding {
            version,
            selections,
        });
        self.fold_pending_imports(window, cx);
    }

    /// Folds the imports of a newly opened file as soon as its syntax tree exists.
    pub(crate) fn fold_pending_imports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.default_folding.pending.is_none() {
            return;
        }
        let Some(buffer) = self.buffer.read(cx).as_singleton() else {
            return;
        };
        let buffer = buffer.read(cx);
        // A buffer is plain text until its language has been loaded.
        if *buffer.parse_status().borrow() != ParseStatus::Idle
            || buffer
                .language()
                .is_none_or(|language| language == &*PLAIN_TEXT)
        {
            return;
        }
        let snapshot = buffer.snapshot();
        let Some(pending) = self.default_folding.pending.take() else {
            return;
        };
        if snapshot.version != pending.version {
            return;
        }
        let ranges = import_fold_ranges(&snapshot);
        if ranges.is_empty() {
            return;
        }

        let display_snapshot = self.display_snapshot(cx);
        let buffer_snapshot = display_snapshot.buffer_snapshot();
        let selections = self.selection_offsets(cx);
        // Before the first paint nothing can move under the user's eyes. Afterwards
        // only fold what the user has not touched, or what is scrolled out of view.
        let painted = self.last_position_map.is_some();
        let scroll_top = self.scroll_position(cx).y;
        let untouched = scroll_top == 0. && selections == pending.selections;
        let creases = ranges
            .into_iter()
            .filter(|range| {
                !selections
                    .iter()
                    .any(|selection| selection.start.0 < range.end && selection.end.0 > range.start)
            })
            .filter(|range| {
                !painted
                    || untouched
                    || (MultiBufferOffset(range.end)
                        .to_point(buffer_snapshot)
                        .to_display_point(&display_snapshot)
                        .row()
                        .0 as f64)
                        < scroll_top.floor()
            })
            .map(|range| {
                Crease::simple(
                    MultiBufferOffset(range.start)..MultiBufferOffset(range.end),
                    display_snapshot.fold_placeholder.clone(),
                )
            })
            .collect::<Vec<_>>();
        if creases.is_empty() {
            return;
        }

        self.display_map
            .update(cx, |display_map, cx| display_map.fold(creases, cx));
        // Not `folds_did_change`: a default is not a state of the user's to store.
        let folds = self
            .display_snapshot(cx)
            .folds_in_range(MultiBufferOffset(0)..buffer_snapshot.len())
            .map(|fold| {
                fold.range.start.to_point(buffer_snapshot)..fold.range.end.to_point(buffer_snapshot)
            })
            .collect::<Vec<_>>();
        self.update_restoration_data(cx, |data| data.folds = folds);
        self.scrollbar_marker_state.dirty = true;
        self.active_indent_guides_state.dirty = true;
        self.update_data_on_scroll(false, window, cx);
        self.refresh_inlay_hints(InlayHintRefreshReason::NewLinesShown, cx);
        cx.notify();
    }

    fn selection_offsets(&mut self, cx: &mut Context<Self>) -> Vec<Range<MultiBufferOffset>> {
        let display_snapshot = self.display_snapshot(cx);
        self.selections
            .all::<MultiBufferOffset>(&display_snapshot)
            .into_iter()
            .map(|selection| selection.start..selection.end)
            .collect()
    }
}

/// The ranges to fold, as buffer offsets: one for every run of consecutive import
/// statements that spans more than one line.
fn import_fold_ranges(snapshot: &BufferSnapshot) -> Vec<Range<usize>> {
    // The code blocks of a document are examples, not its imports.
    if snapshot
        .language()
        .is_none_or(|language| language.name().as_ref() == "Markdown")
    {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    for layer in snapshot.syntax_layers() {
        let mut cursor = layer.node().walk();
        'nodes: loop {
            let node = cursor.node();
            let multiline = node.start_position().row != node.end_position().row;
            if multiline && node.named_child_count() > 1 {
                import_runs(snapshot, node, &mut ranges);
            }
            if multiline && cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'nodes;
                }
            }
        }
    }
    ranges.sort_by_key(|range| (range.start, range.end));
    ranges.dedup();
    ranges
}

fn import_runs(snapshot: &BufferSnapshot, parent: Node, ranges: &mut Vec<Range<usize>>) {
    let mut run: Option<(u32, u32)> = None;
    let mut cursor = parent.walk();
    for child in parent.named_children(&mut cursor) {
        if IMPORT_NODE_KINDS.contains(&child.kind()) {
            let start_row = child.start_position().row as u32;
            let end_row = last_content_row(snapshot, child);
            run = Some((run.map_or(start_row, |(start, _)| start), end_row));
        } else if !child.kind().contains("comment")
            && let Some((start_row, end_row)) = run.take()
        {
            ranges.extend(fold_range(snapshot, start_row, end_row));
        }
    }
    if let Some((start_row, end_row)) = run {
        ranges.extend(fold_range(snapshot, start_row, end_row));
    }
}

/// Some statements, such as C's `#include`, contain the line break after them.
fn last_content_row(snapshot: &BufferSnapshot, node: Node) -> u32 {
    let end = node.end_byte();
    let trailing_whitespace: usize = snapshot
        .reversed_chars_at(end)
        .take_while(|character| character.is_whitespace())
        .map(char::len_utf8)
        .sum();
    let content_end = end
        .saturating_sub(trailing_whitespace)
        .max(node.start_byte());
    snapshot.offset_to_point(content_end).row
}

fn fold_range(snapshot: &BufferSnapshot, start_row: u32, end_row: u32) -> Option<Range<usize>> {
    if end_row <= start_row {
        return None;
    }
    let line = |row: u32| {
        snapshot
            .text_for_range(Point::new(row, 0)..Point::new(row, snapshot.line_len(row)))
            .collect::<String>()
    };
    let offset = |row: u32, column: usize| Point::new(row, column as u32).to_offset(snapshot);

    let first_line = line(start_row);
    let mut start = offset(start_row, first_line.len());
    // `import {` of a longer run folds as `import …`, not as `import {…`.
    let indented = first_line.trim_start();
    if let Some(after_keyword) = indented.strip_prefix("import")
        && after_keyword.starts_with(char::is_whitespace)
        && after_keyword.trim_end().ends_with(['{', ','])
    {
        let column = first_line.len() - after_keyword.trim_start().len();
        start = offset(start_row, column);
    }

    let last_line = line(end_row);
    let closing = last_line.trim();
    let delimiters = closing.trim_end_matches([';', ',']);
    // A closing bracket on a line of its own stays visible after the placeholder.
    let ends_with_delimiter = !delimiters.is_empty()
        && closing.len() - delimiters.len() <= 1
        && delimiters
            .chars()
            .all(|character| matches!(character, '}' | ']' | ')'));
    let end_column = if ends_with_delimiter {
        last_line.len() - last_line.trim_start().len()
    } else {
        last_line.len()
    };
    let end = offset(end_row, end_column);
    (end > start).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{Entity, TestAppContext, VisualTestContext};
    use language::Language;
    use pretty_assertions::assert_eq;
    use project::{FakeFs, Project};
    use serde_json::json;
    use util::{path, rel_path::rel_path};
    use workspace::{MultiWorkspace, Workspace};

    use super::*;
    use crate::{
        SERIALIZATION_THROTTLE_TIME,
        editor_tests::{init_test, update_test_editor_settings},
    };

    const GO: &str = "package main\n\nimport (\n    \"fmt\"\n    \"os\"\n)\n\nfunc main() {}\n";
    const GO_FOLDED: &str = "package main\n\nimport (⋯)\n\nfunc main() {}\n";

    fn go() -> Arc<Language> {
        languages::language("go", tree_sitter_go::LANGUAGE.into())
    }

    async fn workspace_with_files(
        files: serde_json::Value,
        languages: Vec<Arc<Language>>,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), files).await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        for language in languages {
            project.read_with(cx, |project, _| project.languages().add(language));
        }
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update(cx, |workspace, _| workspace.set_random_database_id());
        (workspace, cx)
    }

    async fn open(
        file: &str,
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<Editor> {
        let worktree_id = workspace.read_with(cx, |workspace, cx| {
            workspace
                .project()
                .read(cx)
                .worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).id())
        });
        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_path(
                    (worktree_id.expect("a worktree"), rel_path(file)),
                    None,
                    true,
                    window,
                    cx,
                )
            })
            .await
            .expect("the file opens")
            .downcast::<Editor>()
            .expect("an editor");
        cx.run_until_parked();
        editor
    }

    fn text(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
        editor.update(cx, |editor, cx| editor.display_text(cx))
    }

    #[gpui::test]
    async fn folds_the_imports_of_each_language(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let typescript = || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into();
        let tsx = || tree_sitter_typescript::LANGUAGE_TSX.into();
        let cases = [
            ("main.go", GO, GO_FOLDED),
            (
                "main.rs",
                "use std::fs;\nuse std::io;\n\nfn main() {}\n",
                "use std::fs;⋯\n\nfn main() {}\n",
            ),
            (
                "main.ts",
                "import {\n  a,\n  b,\n} from \"a\";\nimport c from \"c\";\n\nc(a, b);\n",
                "import ⋯\n\nc(a, b);\n",
            ),
            (
                "main.tsx",
                "import a from \"a\";\n// b\nimport b from \"b\";\n\n<a />;\n",
                "import a from \"a\";⋯\n\n<a />;\n",
            ),
            (
                "main.js",
                "import a from \"a\";\nimport b from \"b\";\n\nb(a);\n",
                "import a from \"a\";⋯\n\nb(a);\n",
            ),
            (
                "main.py",
                "from a import (\n    b,\n)\nimport c\n\nc(b)\n",
                "from a import (⋯\n\nc(b)\n",
            ),
            (
                "main.c",
                "#include <a.h>\n#include \"b.h\"\n\nint main() {}\n",
                "#include <a.h>⋯\n\nint main() {}\n",
            ),
            (
                "main.cpp",
                "#include <a>\nusing std::a;\n\nint main() {}\n",
                "#include <a>⋯\n\nint main() {}\n",
            ),
        ];
        let files = cases
            .iter()
            .map(|(name, source, _)| (name.to_string(), json!(source)))
            .collect::<serde_json::Map<_, _>>();
        let (workspace, cx) = workspace_with_files(
            files.into(),
            vec![
                go(),
                language::rust_lang(),
                languages::language("typescript", typescript()),
                languages::language("tsx", tsx()),
                languages::language("javascript", tsx()),
                languages::language("python", tree_sitter_python::LANGUAGE.into()),
                languages::language("c", tree_sitter_c::LANGUAGE.into()),
                languages::language("cpp", tree_sitter_cpp::LANGUAGE.into()),
            ],
            cx,
        )
        .await;

        for (name, _, folded) in cases {
            let editor = open(name, &workspace, cx).await;
            assert_eq!(text(&editor, cx), folded, "{name}");
        }
    }

    #[gpui::test]
    async fn leaves_a_single_line_of_imports(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let source = "package main\n\nimport \"fmt\"\n\nfunc main() {}\n";
        let (workspace, cx) =
            workspace_with_files(json!({ "main.go": source }), vec![go()], cx).await;
        let editor = open("main.go", &workspace, cx).await;
        assert_eq!(text(&editor, cx), source);
    }

    #[gpui::test]
    async fn folds_nothing_when_the_setting_is_off(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        update_test_editor_settings(cx, &|settings| {
            settings.folding.get_or_insert_default().imports = Some(false);
        });
        let (workspace, cx) = workspace_with_files(json!({ "main.go": GO }), vec![go()], cx).await;
        let editor = open("main.go", &workspace, cx).await;
        assert_eq!(text(&editor, cx), GO);
    }

    #[gpui::test]
    async fn unfolds_where_navigation_lands(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let (workspace, cx) = workspace_with_files(json!({ "main.go": GO }), vec![go()], cx).await;
        let editor = open("main.go", &workspace, cx).await;

        editor.update_in(cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(7, 0), window, cx);
        });
        assert_eq!(text(&editor, cx), GO_FOLDED);

        editor.update_in(cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(4, 2), window, cx);
        });
        assert_eq!(text(&editor, cx), GO);
    }

    #[gpui::test]
    async fn keeps_imports_the_user_unfolded(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let (workspace, cx) =
            workspace_with_files(json!({ "main.go": GO, "other.go": GO }), vec![go()], cx).await;

        let close = async |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(SERIALIZATION_THROTTLE_TIME);
            cx.run_until_parked();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.active_pane().update(cx, |pane, cx| {
                        pane.close_active_item(&Default::default(), window, cx)
                    })
                })
                .await
                .expect("the tab closes");
            cx.run_until_parked();
        };

        open("main.go", &workspace, cx).await;
        close(cx).await;
        let editor = open("main.go", &workspace, cx).await;
        assert_eq!(text(&editor, cx), GO_FOLDED, "an untouched default");

        editor.update_in(cx, |editor, _, cx| {
            editor.unfold_ranges(&[Point::new(2, 0)..Point::new(2, 8)], true, false, cx);
        });
        assert_eq!(text(&editor, cx), GO);
        close(cx).await;

        for attempt in ["first reopening", "second reopening"] {
            let editor = open("main.go", &workspace, cx).await;
            assert_eq!(text(&editor, cx), GO, "{attempt}");
            // Cursor movement must not forget the state.
            editor.update_in(cx, |editor, window, cx| {
                editor.go_to_singleton_buffer_point(Point::new(7, 0), window, cx);
            });
            close(cx).await;
        }

        let other = open("other.go", &workspace, cx).await;
        assert_eq!(text(&other, cx), GO_FOLDED);
    }

    #[gpui::test]
    async fn folds_after_a_late_parse_only_what_is_untouched(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let (workspace, cx) = workspace_with_files(
            json!({ "untouched.go": GO, "moved.go": GO, "typed.go": GO }),
            Vec::new(),
            cx,
        )
        .await;

        for (file, expected) in [
            ("untouched.go", GO_FOLDED.to_string()),
            ("moved.go", GO.to_string()),
            ("typed.go", format!("x{GO}")),
        ] {
            let editor = open(file, &workspace, cx).await;
            assert_eq!(text(&editor, cx), GO);
            editor.update_in(cx, |editor, window, cx| match file {
                "moved.go" => {
                    editor.go_to_singleton_buffer_point(Point::new(7, 0), window, cx);
                }
                "typed.go" => editor.insert("x", window, cx),
                _ => {}
            });
            cx.run_until_parked();
            let buffer = editor.read_with(cx, |editor, cx| editor.buffer().read(cx).as_singleton());
            buffer
                .expect("one buffer")
                .update(cx, |buffer, cx| buffer.set_language(Some(go()), cx));
            cx.run_until_parked();
            assert_eq!(text(&editor, cx), expected, "{file}");
        }
    }
}
