//! The Database tool window: data sources and what is in them.
//!
//! Only [`connection::Connection::run`] and [`store::DatabaseStore::test`] connect, and only
//! what the user opens or runs calls them.

pub mod connection;
mod dialogs;
mod panel;
mod source_dialog;
pub mod store;

pub use panel::DatabasePanel;

use gpui::{
    Action as _, App, AppContext, AsyncWindowContext, Context, PromptLevel, WeakEntity, actions,
};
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
