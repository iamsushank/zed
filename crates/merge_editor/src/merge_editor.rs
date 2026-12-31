use std::{ops::Range, path::Path};

use gpui::{App, Entity, TaskExt as _, actions};
use language::{Buffer, Point};
use multi_buffer::MultiBuffer;
use project::Project;
use util::ResultExt as _;
use workspace::Workspace;

pub mod conflicts_dialog;
pub mod connector_band;
pub mod diff3;
pub mod diff_model;
pub mod diff_window;
pub mod git_ops;
pub mod merge_model;
pub mod merge_view;

pub use conflicts_dialog::ConflictsDialog;
pub use diff_window::{DiffRequest, SideBySideDiffView};
pub use git_ops::{ConflictBlobs, ConflictSide};
pub use merge_view::MergeEditorView;

actions!(
    merge_editor,
    [
        /// Moves to the next difference or conflict chunk.
        NextDifference,
        /// Moves to the previous difference or conflict chunk.
        PreviousDifference,
        /// Opens the Conflicts dialog for the active repository.
        ResolveConflicts,
    ]
);

// The comparison panes hold detached buffers, which have no file for the project to detect a
// language from.
pub(crate) fn assign_language(
    buffer: &Entity<Buffer>,
    path: &Path,
    project: &Entity<Project>,
    cx: &mut App,
) {
    let registry = project.read(cx).languages().clone();
    buffer.update(cx, |buffer, _| {
        buffer.set_language_registry(registry.clone())
    });
    let Some(language_id) = registry.language_for_file_path(path) else {
        return;
    };
    let language = registry.load_language(language_id);
    let buffer = buffer.clone();
    cx.spawn(async move |cx| {
        if let Some(language) = language.await?.log_err() {
            buffer.update(cx, |buffer, cx| buffer.set_language(Some(language), cx));
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

/// Anchors from the start of the first of `rows` to the start of the row after the last one.
pub(crate) fn anchor_range_for_rows(
    multibuffer: &MultiBuffer,
    buffer: &Entity<Buffer>,
    rows: &Range<u32>,
    cx: &App,
) -> Option<Range<multi_buffer::Anchor>> {
    let max_row = buffer.read(cx).max_point().row;
    let start = Point::new(rows.start.min(max_row), 0);
    let end = Point::new(rows.end.min(max_row), 0);
    Some(
        multibuffer.buffer_point_to_anchor(buffer, start, cx)?
            ..multibuffer.buffer_point_to_anchor(buffer, end, cx)?,
    )
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _cx| {
        workspace.register_action(|workspace, _: &ResolveConflicts, window, cx| {
            ConflictsDialog::show(workspace, window, cx);
        });
    })
    .detach();
}
