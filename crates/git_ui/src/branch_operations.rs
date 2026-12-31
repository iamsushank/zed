//! What the menus of a branch and of a tag do.

use crate::{
    git_panel::{GitPanel, RemoteOperationKind},
    shelf_ui::show_message,
};
use anyhow::{Context as _, Result};
use askpass::AskPassDelegate;
use git::repository::Remote;
use git_ui_core::notifications::show_error_toast;
use gpui::{App, AsyncWindowContext, Entity, PromptLevel, SharedString, WeakEntity, Window};
use project::git_store::Repository;
use util::ResultExt as _;
use workspace::Workspace;

#[derive(Clone)]
pub(crate) struct BranchOperations {
    pub workspace: WeakEntity<Workspace>,
    pub repository: Entity<Repository>,
}

/// Splits `origin/feature` into its remote and the branch there. Names of remotes can contain
/// slashes, so the longest configured one that fits counts.
pub(crate) fn split_remote_branch(name: &str, remotes: &[Remote]) -> Option<(Remote, String)> {
    remotes
        .iter()
        .filter_map(|remote| {
            let branch = name.strip_prefix(remote.name.as_str())?.strip_prefix('/')?;
            (!branch.is_empty()).then(|| (remote.clone(), branch.to_string()))
        })
        .max_by_key(|(remote, _)| remote.name.len())
}

impl BranchOperations {
    /// Runs `operation` and shows its error as a failure of `git {command}`.
    fn run(
        &self,
        command: impl Into<SharedString>,
        operation: impl AsyncFnOnce(&Self, &mut AsyncWindowContext) -> Result<()> + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = self.clone();
        let command = command.into();
        window
            .spawn(cx, async move |cx| {
                let Err(error) = operation(&this, cx).await else {
                    return;
                };
                log::error!("git {command} failed: {error:#}");
                if let Some(workspace) = this.workspace.upgrade() {
                    cx.update(|_, cx| show_error_toast(workspace, command, error, cx))
                        .log_err();
                }
            })
            .detach();
    }

    async fn run_on_remote<T: 'static>(
        &self,
        kind: RemoteOperationKind,
        command: String,
        operation: impl AsyncFnOnce(AskPassDelegate, &mut AsyncWindowContext) -> Result<T> + 'static,
        cx: &mut AsyncWindowContext,
    ) -> Result<T> {
        self.workspace
            .update_in(cx, |workspace, window, cx| {
                let panel = workspace
                    .panel::<GitPanel>(cx)
                    .context("The Commit tool window is not available")?;
                anyhow::Ok(panel.update(cx, |panel, cx| {
                    panel.run_remote_operation(kind, command, operation, window, cx)
                }))
            })??
            .await
    }

    async fn remotes(&self, cx: &mut AsyncWindowContext) -> Result<Vec<Remote>> {
        self.repository
            .update(cx, |repository, _| repository.get_remotes(None, false))
            .await?
    }

    fn show_message(&self, message: String, cx: &mut AsyncWindowContext) -> Result<()> {
        self.workspace
            .update(cx, |workspace, cx| show_message(workspace, message, cx))
    }

    /// Asks, and then deletes the branch `name`, such as `origin/feature`, on its remote.
    pub fn delete_remote_branch(&self, name: String, window: &mut Window, cx: &mut App) {
        self.run(
            format!("push --delete {name}"),
            async move |this, cx| {
                let (remote, branch) = split_remote_branch(&name, &this.remotes(cx).await?)
                    .filter(|(_, branch)| branch != "HEAD")
                    .with_context(|| format!("'{name}' is not a branch of a remote"))?;
                let answer = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        "Delete Remote Branch",
                        Some(&format!(
                            "Delete branch '{branch}' on the remote? The remote-tracking branch \
                             '{name}' is removed as well."
                        )),
                        &["Delete", "Cancel"],
                        cx,
                    )
                })?;
                if answer.await != Ok(0) {
                    return Ok(());
                }
                this.delete_on_remote(remote.name.clone(), format!("refs/heads/{branch}"), cx)
                    .await
                    .or_else(|error| {
                        // Someone else has deleted it; only the tracking branch is left.
                        if error.to_string().contains("remote ref does not exist") {
                            Ok(())
                        } else {
                            Err(error)
                        }
                    })?;
                let is_still_tracked = this.repository.read_with(cx, |repository, _| {
                    repository
                        .branch_list
                        .iter()
                        .any(|branch| branch.is_remote() && branch.name() == name)
                });
                if is_still_tracked {
                    this.repository
                        .update(cx, |repository, _| {
                            repository.delete_branch(true, name.clone(), false)
                        })
                        .await??;
                }
                this.show_message(format!("Deleted branch {name}"), cx)
            },
            window,
            cx,
        );
    }

    /// `reference` is a full name, since a branch and a tag of the remote can share the short one.
    async fn delete_on_remote(
        &self,
        remote: SharedString,
        reference: String,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let repository = self.repository.clone();
        self.run_on_remote(
            RemoteOperationKind::Push,
            format!("git push {remote}"),
            async move |askpass, cx| {
                repository
                    .update(cx, |repository, cx| {
                        // An empty source deletes the destination.
                        repository.push(
                            SharedString::default(),
                            reference.into(),
                            remote,
                            None,
                            askpass,
                            cx,
                        )
                    })
                    .await??;
                Ok(())
            },
            cx,
        )
        .await
    }
}
