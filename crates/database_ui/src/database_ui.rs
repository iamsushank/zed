//! The Database tool window: data sources and what is in them.
//!
//! Only [`connection::Connection::run`] and [`store::DatabaseStore::test`] connect, and only
//! what the user opens or runs calls them.

mod completion;
pub mod connection;
mod console;
mod dialogs;
mod edits;
mod grid;
mod history;
mod operations;
mod panel;
mod source_dialog;
pub mod store;
mod table_view;
mod value_dialog;

pub use panel::DatabasePanel;

use gpui::{
    Action as _, App, AppContext, AsyncWindowContext, Context, PromptLevel, Task, WeakEntity,
    Window, actions,
};
use project::DirectoryLister;
use util::ResultExt as _;
use workspace::{Toast, ToggleWorktreeSecurity, Workspace, notifications::NotificationId};

actions!(
    database,
    [
        /// Toggles focus on the Database tool window.
        ToggleFocus,
        /// Adds a data source.
        NewDataSource,
        /// Reads the files with the data sources again, and what is open in the tree.
        Refresh,
        /// Closes the connections of the selected data source.
        Disconnect,
        /// Opens the SQL console of the selected data source.
        OpenConsole,
        /// Runs the statement at the caret, or the selected ones.
        RunStatement,
        /// Stops the statement that is running.
        StopStatement,
        /// Makes the changes of the open transaction permanent.
        Commit,
        /// Takes the changes of the open transaction back.
        Rollback,
        /// Shows the statements that were run before.
        ShowHistory,
        /// Saves the shown result to a CSV file.
        ExportResult,
        /// Copies the selected cells.
        CopyCells,
        /// Reads the rows of the table again.
        RefreshRows,
        /// Adds a row to the table, which is sent when the changes are submitted.
        AddRow,
        /// Marks the selected rows to be deleted when the changes are submitted.
        DeleteRows,
        /// Sends the changes to the database.
        SubmitChanges,
        /// Forgets the changes that were not submitted.
        RevertChanges,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<DatabasePanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &NewDataSource, window, cx| {
            source_dialog::SourceDialog::open(workspace, None, window, cx);
        });
    })
    .detach();
}

struct DatabaseNotification;

pub(crate) fn show_message(
    workspace: &mut Workspace,
    message: impl Into<String>,
    cx: &mut Context<Workspace>,
) {
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<DatabaseNotification>(),
            message.into(),
        )
        .autohide(),
        cx,
    );
}

/// Tells the user what went wrong in `result`, after `title`.
pub(crate) fn show_error<T>(
    workspace: &WeakEntity<Workspace>,
    title: &str,
    result: anyhow::Result<T>,
    cx: &mut impl AppContext,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<DatabaseNotification>(),
                            format!("{title}: {error:#}"),
                        ),
                        cx,
                    );
                })
                .log_err();
            None
        }
    }
}

pub(crate) fn show_not_trusted(workspace: &WeakEntity<Workspace>, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<ToggleWorktreeSecurity>(),
                    "Not connected: trust this project first, as its files can say where to connect",
                )
                .on_click("Manage Trust…", |window, cx| {
                    window.dispatch_action(ToggleWorktreeSecurity.boxed_clone(), cx);
                }),
                cx,
            );
        })
        .log_err();
}

/// Asks for a file and writes the text to it once it is there.
pub(crate) fn save_text(
    workspace: &WeakEntity<Workspace>,
    name: String,
    text: Task<anyhow::Result<String>>,
    is_cut: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let choice = workspace.update(cx, |workspace, cx| {
        let project = workspace.project().clone();
        let fs = project.read(cx).fs().clone();
        let path = workspace.prompt_for_new_path(
            DirectoryLister::Project(project),
            Some(name),
            window,
            cx,
        );
        (path, fs)
    });
    let Some((path, fs)) = choice.log_err() else {
        return;
    };
    let workspace = workspace.clone();
    cx.spawn(async move |cx| {
        let Some(path) = path.await.ok().flatten().and_then(|mut paths| paths.pop()) else {
            return;
        };
        let result = async { fs.write(&path, text.await?.as_bytes()).await }.await;
        if show_error(&workspace, "Cannot export", result, cx).is_some() {
            let mut message = format!("Exported to {}", path.display());
            if is_cut {
                message.push_str(". Only the rows that are shown: the result was cut");
            }
            workspace
                .update(cx, |workspace, cx| show_message(workspace, message, cx))
                .log_err();
        }
    })
    .detach();
}

/// Asks before something that cannot be undone. Cancel is the default.
pub(crate) async fn confirm(
    title: &str,
    detail: &str,
    answer: &str,
    cx: &mut AsyncWindowContext,
) -> bool {
    cx.prompt(
        PromptLevel::Warning,
        title,
        Some(detail),
        &["Cancel", answer],
    )
    .await
    .is_ok_and(|chosen| chosen == 1)
}

#[cfg(test)]
mod tests;
