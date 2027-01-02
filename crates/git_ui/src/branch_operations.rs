//! What the menus of a branch and of a tag do.

use crate::{
    branch_comparison::BranchComparison,
    branch_diff::BranchDiff,
    branch_picker::force_delete_prompt_for_branch_delete_error,
    git_graph::open_or_reuse_graph,
    git_panel::{GitPanel, RemoteOperationKind},
    picker_prompt,
    shelf_ui::{has_conflicts, report_git_failure, show_message, show_problem},
    smart_checkout,
    worktree_dialog::NewWorktreeDialog,
};
use anyhow::{Context as _, Result};
use askpass::AskPassDelegate;
use git::local_changes::{LocalChangesRequest, SwitchOperation};
use git::operation::Refusal;
use git::repository::{
    Branch, FetchOptions, LogSource, PushOptions, Remote, UpstreamTracking, split_remote_branch,
};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Entity, PromptLevel, SharedString, WeakEntity, Window,
};
use project::git_store::Repository;
use util::ResultExt as _;
use workspace::{
    Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};
use zed_actions::{CreateWorktree, NewWorktreeBranchTarget, SwitchWorktree};

mod commit_operations;
mod history_operations;

#[cfg(test)]
pub(crate) use history_operations::CreatePatchDialog;

#[cfg(test)]
pub(crate) use commit_operations::{MessageDialog, NewBranchDialog, ResetDialog};

#[derive(Clone)]
pub(crate) struct BranchOperations {
    pub workspace: WeakEntity<Workspace>,
    pub repository: Entity<Repository>,
}

/// A branch or a tag, or what else a branch is compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NamedRevision {
    pub name: SharedString,
    /// The full name, which means the same if a branch and a tag share the short one.
    pub reference: SharedString,
}

impl NamedRevision {
    pub fn branch(branch: &Branch) -> Self {
        Self {
            name: branch.name().to_string().into(),
            reference: branch.ref_name.clone(),
        }
    }

    pub fn tag(name: &str) -> Self {
        Self {
            name: name.to_string().into(),
            reference: format!("refs/tags/{name}").into(),
        }
    }

    pub fn head(repository: &Repository) -> Self {
        repository
            .branch
            .as_ref()
            .map_or_else(|| Self::commit("HEAD"), Self::branch)
    }

    fn commit(name: &str) -> Self {
        Self {
            name: name.to_string().into(),
            reference: name.to_string().into(),
        }
    }

    pub fn oid(commit: git::Oid) -> Self {
        Self {
            name: commit.display_short().into(),
            reference: commit.to_string().into(),
        }
    }
}

struct TagDeleted;

struct BranchDeleted;

fn split_remote<'a>(name: &'a str, remotes: &'a [Remote]) -> Result<(&'a str, &'a str)> {
    split_remote_branch(name, remotes.iter().map(|remote| remote.name.as_ref()))
        .with_context(|| format!("'{name}' is not a branch of a remote"))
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
        let had_conflicts = has_conflicts(self.repository.read(cx));
        window
            .spawn(cx, async move |cx| {
                let Err(error) = operation(&this, cx).await else {
                    return;
                };
                if let Some(refusal) = error.downcast_ref::<Refusal>() {
                    let reason = refusal.to_string();
                    this.workspace
                        .update(cx, |workspace, cx| show_problem(workspace, reason, cx))
                        .log_err();
                    return;
                }
                report_git_failure(
                    &this.workspace,
                    &this.repository,
                    had_conflicts,
                    command,
                    error,
                    cx,
                )
                .await;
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

    pub fn is_remote_busy(&self, cx: &App) -> bool {
        self.workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<GitPanel>(cx))
            .is_some_and(|panel| panel.read(cx).has_pending_remote_operation())
    }

    /// Checks out a local branch and then pulls it.
    pub fn checkout_and_update(&self, branch: Branch, window: &mut Window, cx: &mut App) {
        self.run(
            format!("pull {}", branch.name()),
            async move |this, cx| {
                let remotes = this.remotes(cx).await?;
                let (remote, _) = upstream(&branch, &remotes)?;
                let repository = this.repository.clone();
                let name = branch.name().to_string();
                let command = format!("git pull {remote}");
                let operation = SwitchOperation::Branch(name);
                if !smart_checkout::switch(&this.workspace, &this.repository, operation, cx).await?
                {
                    return Ok(());
                }
                this.run_on_remote(
                    RemoteOperationKind::Pull,
                    command,
                    async move |askpass, cx| {
                        repository
                            .update(cx, |repository, cx| {
                                repository.pull(None, remote, false, askpass, cx)
                            })
                            .await??;
                        Ok(())
                    },
                    cx,
                )
                .await?;
                this.show_message(format!("Checked out and updated {}", branch.name()), cx)
            },
            window,
            cx,
        );
    }

    /// Fetches what a branch that is not checked out tracks, and moves the branch there.
    pub fn update(&self, branch: Branch, window: &mut Window, cx: &mut App) {
        self.run(
            format!("fetch for {}", branch.name()),
            async move |this, cx| {
                let remotes = this.remotes(cx).await?;
                let tracked = branch
                    .upstream
                    .as_ref()
                    .context("The branch tracks no other branch")?
                    .ref_name
                    .to_string();
                if tracked.starts_with("refs/remotes/") {
                    let (remote, _) = upstream(&branch, &remotes)?;
                    this.fetch(remote, cx).await?;
                }
                let name = branch.name().to_string();
                let has_moved = this
                    .repository
                    .update(cx, |repository, _| {
                        repository.fast_forward_branch(name.clone(), tracked)
                    })
                    .await?;
                match has_moved {
                    Ok(true) => this.show_message(format!("Updated: {name}"), cx),
                    Ok(false) => this.show_message(format!("Already up-to-date: {name}"), cx),
                    Err(error) if error.to_string().contains("non-fast-forward") => {
                        anyhow::bail!("Not updated, cannot be fast-forwarded: {name}")
                    }
                    Err(error) => Err(error),
                }
            },
            window,
            cx,
        );
    }

    async fn fetch(&self, remote: SharedString, cx: &mut AsyncWindowContext) -> Result<()> {
        let repository = self.repository.clone();
        self.run_on_remote(
            RemoteOperationKind::Fetch,
            format!("git fetch {remote}"),
            async move |askpass, cx| {
                repository
                    .update(cx, |repository, cx| {
                        repository.fetch(
                            FetchOptions::Remote(Remote { name: remote }),
                            Some(askpass),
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

    /// Pulls a branch of a remote into the current branch.
    pub fn pull_into_current(&self, name: String, rebase: bool, window: &mut Window, cx: &mut App) {
        self.run(
            format!("pull {name}"),
            async move |this, cx| {
                let remotes = this.remotes(cx).await?;
                let (remote, branch) = split_remote(&name, &remotes)?;
                let remote = SharedString::from(remote.to_string());
                let branch = format!("refs/heads/{branch}");
                if rebase {
                    let repository = this.repository.clone();
                    this.run_on_remote(
                        RemoteOperationKind::Pull,
                        format!("git pull --rebase {remote}"),
                        async move |askpass, cx| {
                            repository
                                .update(cx, |repository, cx| {
                                    repository.pull(Some(branch.into()), remote, true, askpass, cx)
                                })
                                .await??;
                            Ok(())
                        },
                        cx,
                    )
                    .await?;
                } else {
                    // `git pull` could rebase, if the user's configuration says so.
                    this.fetch(remote, cx).await?;
                    this.repository
                        .update(cx, |repository, _| repository.merge_branch(name.clone()))
                        .await??;
                }
                this.show_message(format!("Pulled {name}"), cx)
            },
            window,
            cx,
        );
    }

    /// The remote and its branch that `branch` is pushed to, and whether that becomes its
    /// upstream. Returns nothing if the user chose no remote.
    async fn push_target(
        &self,
        branch: &Branch,
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<(SharedString, String, bool)>> {
        let remotes = self.remotes(cx).await?;
        if let Some(tracked) = &branch.upstream {
            let (remote, remote_branch) = upstream(branch, &remotes)?;
            let is_gone = tracked.tracking == UpstreamTracking::Gone;
            return Ok(Some((remote, remote_branch, is_gone)));
        }
        anyhow::ensure!(
            !remotes.is_empty(),
            Refusal("No remote is configured".into())
        );
        let names = remotes.iter().map(|remote| remote.name.clone()).collect();
        let workspace = self.workspace.clone();
        let chosen = cx
            .update(|window, cx| {
                picker_prompt::prompt("Pick which remote to push to", names, workspace, window, cx)
            })?
            .await;
        Ok(chosen
            .and_then(|index| remotes.get(index))
            .map(|remote| (remote.name.clone(), branch.name().to_string(), true)))
    }

    /// Pushes a branch that need not be checked out.
    pub fn push_branch(&self, branch: Branch, window: &mut Window, cx: &mut App) {
        self.run(
            format!("push {}", branch.name()),
            async move |this, cx| {
                let name = branch.name().to_string();
                let Some((remote, remote_branch, sets_upstream)) =
                    this.push_target(&branch, cx).await?
                else {
                    return Ok(());
                };
                this.push(
                    branch.ref_name.clone(),
                    format!("refs/heads/{remote_branch}"),
                    remote.clone(),
                    sets_upstream.then_some(PushOptions::SetUpstream),
                    cx,
                )
                .await?;
                this.show_message(format!("Pushed {name} to {remote}/{remote_branch}"), cx)
            },
            window,
            cx,
        );
    }

    pub fn push_tag(&self, tag: String, remote: SharedString, window: &mut Window, cx: &mut App) {
        self.run(
            format!("push {remote} {tag}"),
            async move |this, cx| {
                let reference = format!("refs/tags/{tag}");
                this.push(
                    reference.clone().into(),
                    reference,
                    remote.clone(),
                    None,
                    cx,
                )
                .await?;
                this.show_message(format!("Pushed tag {tag} to {remote}"), cx)
            },
            window,
            cx,
        );
    }

    /// The names are full ones, since a branch and a tag of the remote can share the short one.
    /// An empty `source` deletes the destination.
    async fn push(
        &self,
        source: SharedString,
        destination: String,
        remote: SharedString,
        options: Option<PushOptions>,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let repository = self.repository.clone();
        self.run_on_remote(
            RemoteOperationKind::Push,
            format!("git push {remote}"),
            async move |askpass, cx| {
                repository
                    .update(cx, |repository, cx| {
                        repository.push(source, destination.into(), remote, options, askpass, cx)
                    })
                    .await??;
                Ok(())
            },
            cx,
        )
        .await
    }

    /// Asks, and then deletes the branch `name`, such as `origin/feature`, on its remote.
    pub fn delete_remote_branch(&self, name: String, window: &mut Window, cx: &mut App) {
        self.run(
            format!("push --delete {name}"),
            async move |this, cx| {
                let remotes = this.remotes(cx).await?;
                let (remote, branch) = split_remote(&name, &remotes)?;
                anyhow::ensure!(branch != "HEAD", "'{name}' is not a branch");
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
                this.push(
                    SharedString::default(),
                    format!("refs/heads/{branch}"),
                    remote.to_string().into(),
                    None,
                    cx,
                )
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

    /// Deletes a local branch, and asks before it drops commits that are nowhere else.
    pub fn delete_local_branch(&self, name: String, window: &mut Window, cx: &mut App) {
        self.run(
            format!("branch -d {name}"),
            async move |this, cx| {
                let branch = this.repository.read_with(cx, |repository, _| {
                    repository
                        .branch_list
                        .iter()
                        .find(|branch| !branch.is_remote() && branch.name() == name)
                        .cloned()
                });
                let mut discards_commits = false;
                let deleted = this
                    .repository
                    .update(cx, |repository, _| {
                        repository.delete_branch(false, name.clone(), false)
                    })
                    .await?;
                if let Err(error) = deleted {
                    let Some(message) = force_delete_prompt_for_branch_delete_error(&error, &name)
                    else {
                        return Err(error);
                    };
                    let answer = cx.update(|window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            &message,
                            None,
                            &["Force Delete", "Cancel"],
                            cx,
                        )
                    })?;
                    if answer.await != Ok(0) {
                        return Ok(());
                    }
                    this.repository
                        .update(cx, |repository, _| {
                            repository.delete_branch(false, name.clone(), true)
                        })
                        .await??;
                    discards_commits = true;
                }
                match &branch {
                    Some(branch) => cx
                        .update(|_, cx| this.offer_to_restore_branch(branch, discards_commits, cx)),
                    None => this.show_message(format!("Deleted branch {name}"), cx),
                }
            },
            window,
            cx,
        );
    }

    /// Says that a local branch was deleted, with a button that makes it again.
    pub fn offer_to_restore_branch(&self, branch: &Branch, discards_commits: bool, cx: &mut App) {
        let name = branch.name().to_string();
        let message = if discards_commits {
            format!("Deleted branch {name}\nUnmerged commits were discarded")
        } else {
            format!("Deleted branch {name}")
        };
        let request =
            branch
                .most_recent_commit
                .as_ref()
                .map(|commit| LocalChangesRequest::RestoreBranch {
                    name: name.clone(),
                    tip: commit.sha.to_string(),
                    upstream: branch
                        .upstream
                        .as_ref()
                        .map(|upstream| upstream.ref_name.to_string()),
                });
        let operations = self.clone();
        let id = NotificationId::composite::<BranchDeleted>(SharedString::from(name.clone()));
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_notification(id, cx, |cx| {
                    cx.new(|cx| {
                        let mut notification = MessageNotification::new(message, cx);
                        if let Some(request) = request {
                            notification = notification
                                .primary_message("Restore")
                                .primary_on_click(move |window, cx| {
                                    operations.restore_branch(
                                        name.clone(),
                                        request.clone(),
                                        window,
                                        cx,
                                    );
                                    cx.emit(gpui::DismissEvent);
                                });
                        }
                        notification
                    })
                });
            })
            .log_err();
    }

    fn restore_branch(
        &self,
        name: String,
        request: LocalChangesRequest,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.run(
            format!("branch {name}"),
            async move |this, cx| {
                this.repository
                    .update(cx, |repository, _| repository.local_changes(request))
                    .await??;
                this.show_message(format!("Restored branch {name}"), cx)
            },
            window,
            cx,
        );
    }

    /// Deletes the local tag, and offers to restore it or to delete it on the remotes too.
    pub fn delete_tag(&self, tag: String, window: &mut Window, cx: &mut App) {
        self.run(
            format!("tag -d {tag}"),
            async move |this, cx| {
                let target = this
                    .repository
                    .update(cx, |repository, cx| repository.delete_tag(tag.clone(), cx))
                    .await??;
                let remotes = this.remotes(cx).await.log_err().unwrap_or_default();
                let operations = this.clone();
                this.workspace.update(cx, |workspace, cx| {
                    workspace.show_notification(NotificationId::unique::<TagDeleted>(), cx, |cx| {
                        cx.new(|cx| {
                            let restore = (operations.clone(), tag.clone(), target.clone());
                            let mut notification =
                                MessageNotification::new(format!("Deleted tag {tag}"), cx)
                                    .primary_message("Restore")
                                    .primary_on_click(move |window, cx| {
                                        let (operations, tag, target) = restore.clone();
                                        operations.restore_tag(tag, target, window, cx);
                                        cx.emit(gpui::DismissEvent);
                                    });
                            if !remotes.is_empty() {
                                let label = if remotes.len() == 1 {
                                    "Delete on Remote"
                                } else {
                                    "Delete on Remotes"
                                };
                                notification = notification
                                    .secondary_message(label)
                                    .secondary_on_click(move |window, cx| {
                                        operations.delete_tag_on_remotes(
                                            tag.clone(),
                                            target.clone(),
                                            remotes.clone(),
                                            window,
                                            cx,
                                        );
                                        cx.emit(gpui::DismissEvent);
                                    });
                            }
                            notification
                        })
                    });
                })
            },
            window,
            cx,
        );
    }

    /// A remote keeps its tag if that points elsewhere than the deleted one did.
    pub(crate) fn delete_tag_on_remotes(
        &self,
        tag: String,
        target: String,
        remotes: Vec<Remote>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.run(
            format!("push --delete {tag}"),
            async move |this, cx| {
                let mut failures = Vec::new();
                for remote in remotes {
                    let repository = this.repository.clone();
                    let (remote, tag, target) = (remote.name, tag.clone(), target.clone());
                    let command = format!("git push {remote}");
                    let deleted = this
                        .run_on_remote(
                            RemoteOperationKind::Push,
                            command,
                            {
                                let remote = remote.clone();
                                async move |askpass, cx| {
                                    repository
                                        .update(cx, |repository, _| {
                                            repository
                                                .delete_remote_tag(remote, tag, target, askpass)
                                        })
                                        .await??;
                                    Ok(())
                                }
                            },
                            cx,
                        )
                        .await;
                    if let Err(error) = deleted {
                        failures.push(format!("{remote}: {error:#}"));
                    }
                }
                anyhow::ensure!(failures.is_empty(), failures.join("\n"));
                this.show_message(format!("Deleted tag {tag} on the remotes"), cx)
            },
            window,
            cx,
        );
    }

    pub fn restore_tag(&self, tag: String, target: String, window: &mut Window, cx: &mut App) {
        self.run(
            format!("tag {tag}"),
            async move |this, cx| {
                this.repository
                    .update(cx, |repository, _| {
                        repository.create_tag(tag.clone(), target)
                    })
                    .await??;
                this.show_message(format!("Restored tag {tag}"), cx)
            },
            window,
            cx,
        );
    }

    fn update_workspace(
        &self,
        update: impl FnOnce(&Self, &mut Workspace, &mut Window, &mut gpui::Context<Workspace>) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let this = self.clone();
        window.defer(cx, move |window, cx| {
            this.workspace
                .update(cx, |workspace, cx| update(&this, workspace, window, cx))
                .log_err();
        });
    }

    pub fn compare_with_current(&self, target: NamedRevision, window: &mut Window, cx: &mut App) {
        let current = NamedRevision::head(self.repository.read(cx));
        self.update_workspace(
            move |this, workspace, window, cx| {
                BranchComparison::open(
                    workspace,
                    this.repository.clone(),
                    current,
                    target,
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    pub fn show_working_tree_diff(&self, target: NamedRevision, window: &mut Window, cx: &mut App) {
        self.update_workspace(
            move |this, workspace, window, cx| {
                BranchDiff::deploy_working_tree_diff(
                    workspace,
                    this.repository.clone(),
                    target.reference,
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    pub fn show_history(&self, target: NamedRevision, window: &mut Window, cx: &mut App) {
        self.update_workspace(
            move |this, workspace, window, cx| {
                let git_store = workspace.project().read(cx).git_store().clone();
                open_or_reuse_graph(
                    workspace,
                    this.repository.read(cx).id,
                    git_store,
                    LogSource::Branch(target.reference),
                    None,
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    /// Opens the New Worktree dialog on `target`. Where that cannot work, the new worktree is
    /// detached at `target` and gets a random name.
    pub fn new_worktree(
        &self,
        target: NamedRevision,
        is_remote: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let is_local = self
            .workspace
            .read_with(cx, |workspace, cx| workspace.project().read(cx).is_local())
            .log_err()
            .unwrap_or(false);
        if is_local {
            self.update_workspace(
                move |this, workspace, window, cx| {
                    NewWorktreeDialog::show(
                        workspace,
                        this.repository.clone(),
                        Some(target.reference),
                        window,
                        cx,
                    );
                },
                window,
                cx,
            );
            return;
        }
        self.run(
            "worktree add",
            async move |this, cx| {
                let branch_target = if is_remote {
                    let remotes = this.remotes(cx).await?;
                    let (remote, branch) = split_remote(&target.name, &remotes)?;
                    NewWorktreeBranchTarget::RemoteBranch {
                        remote_name: remote.to_string(),
                        branch_name: branch.to_string(),
                    }
                } else {
                    NewWorktreeBranchTarget::ExistingBranch {
                        name: target.reference.to_string(),
                    }
                };
                this.workspace.update_in(cx, |workspace, window, cx| {
                    git_ui_core::worktree_service::handle_create_worktree(
                        workspace,
                        &CreateWorktree {
                            worktree_name: None,
                            branch_target,
                        },
                        window,
                        None,
                        cx,
                    );
                })
            },
            window,
            cx,
        );
    }

    pub fn open_worktree(&self, path: std::path::PathBuf, window: &mut Window, cx: &mut App) {
        let display_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        self.update_workspace(
            move |_, workspace, window, cx| {
                git_ui_core::worktree_service::handle_switch_worktree(
                    workspace,
                    &SwitchWorktree { path, display_name },
                    window,
                    None,
                    cx,
                );
            },
            window,
            cx,
        );
    }
}

/// The remote that a branch tracks and the name of the branch there.
fn upstream(branch: &Branch, remotes: &[Remote]) -> Result<(SharedString, String)> {
    let tracked = branch
        .upstream
        .as_ref()
        .context("The branch tracks no other branch")?;
    let name = tracked
        .ref_name
        .strip_prefix("refs/remotes/")
        .with_context(|| format!("'{}' is not a branch of a remote", tracked.ref_name))?;
    let (remote, branch) = split_remote(name, remotes)?;
    Ok((remote.to_string().into(), branch.to_string()))
}
