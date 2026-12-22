use std::path::Path;

use gpui::{App, Entity, TaskExt as _, actions};
use language::Buffer;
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

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _cx| {
        workspace.register_action(|workspace, _: &ResolveConflicts, window, cx| {
            ConflictsDialog::show(workspace, window, cx);
        });
    })
    .detach();
}
