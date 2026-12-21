use gpui::{App, actions};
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

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _cx| {
        workspace.register_action(|workspace, _: &ResolveConflicts, window, cx| {
            ConflictsDialog::show(workspace, window, cx);
        });
    })
    .detach();
}
