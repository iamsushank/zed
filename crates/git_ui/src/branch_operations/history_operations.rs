//! What the menu of the Log does with one or several commits of the history.

use super::{
    BranchOperations,
    commit_operations::{MessageDialog, subject},
};
use crate::{
    git_panel::{FixupTarget, GitPanel},
    rebase_dialog::RebasePlanDialog,
    revision_browser::RevisionBrowser,
    shelf_ui::{confirm_button, copy_patch, dialog_frame, resolve_conflicts, save_patch},
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use git::{
    Oid,
    operation::{CommitOperation, OperationOutcome, Refusal},
    rebase::{RebaseAction, RebaseRange, RebaseStep, initial_plan, plan_steps},
};
use gpui::{
    App, AsyncWindowContext, ClipboardItem, Context, DismissEvent, EventEmitter, FocusHandle,
    Focusable, SharedString, Window,
};
use ui::{Checkbox, prelude::*};
use util::ResultExt as _;
use workspace::ModalView;

impl BranchOperations {
    /// The commits from the oldest of `commits` up to HEAD, once the user agrees to rewrite
    /// them. `None` if not.
    async fn rewrite_range(
        &self,
        commits: Vec<Oid>,
        title: &str,
        button: &str,
        action: &str,
        warning: Option<String>,
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<RebaseRange>> {
        let range = self
            .repository
            .update(cx, |repository, _| repository.rebase_range(commits))
            .await??;
        let oldest = oldest_commit(&range)?;
        let is_confirmed = self
            .confirm_rewriting_history(title, button, action, warning, oldest, cx)
            .await?;
        Ok(is_confirmed.then_some(range))
    }

    async fn rebase(
        &self,
        range: RebaseRange,
        steps: Vec<RebaseStep>,
        done: String,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        // A fetch may have brought news while the user was deciding.
        self.pushed_unprotected(oldest_commit(&range)?, cx).await?;
        let outcome = self
            .repository
            .update(cx, |repository, _| {
                repository.interactive_rebase(range, steps)
            })
            .await??;
        self.show_outcome(outcome, done, cx)
    }

    /// Interactively Rebase from Here…
    pub fn show_rebase_dialog(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        self.run(
            "rebase --interactive",
            async move |this, cx| {
                let Some(range) = this
                    .rewrite_range(vec![commit], "Rebase", "Continue", "Rebasing", None, cx)
                    .await?
                else {
                    return Ok(());
                };
                let operations = this.clone();
                this.workspace.update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        RebasePlanDialog::new(operations, range, window, cx)
                    });
                })
            },
            window,
            cx,
        );
    }

    pub(crate) fn start_rebase(
        &self,
        range: RebaseRange,
        steps: Vec<RebaseStep>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.run(
            "rebase --interactive",
            async move |this, cx| {
                this.rebase(range, steps, "Rebase finished".into(), cx)
                    .await
            },
            window,
            cx,
        );
    }

    pub fn copy_messages(&self, commits: Vec<Oid>, window: &mut Window, cx: &mut App) {
        self.run(
            "show",
            async move |this, cx| {
                let mut messages = Vec::new();
                for commit in commits {
                    let details = this.commit_details(commit, cx).await?;
                    messages.push(details.message.trim_end().to_string());
                }
                cx.update(|_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(messages.join("\n\n")))
                })
            },
            window,
            cx,
        );
    }

    /// Cherry-picks or reverts `commits`, which come newest first.
    pub fn apply_several(
        &self,
        operation: CommitOperation,
        mut commits: Vec<Oid>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (command, done) = if operation == CommitOperation::Revert {
            ("revert", "Reverted")
        } else {
            // They are picked in the order in which they were made.
            commits.reverse();
            ("cherry-pick", "Cherry-picked")
        };
        let count = commits.len();
        self.run(
            command,
            async move |this, cx| {
                let outcome = this
                    .repository
                    .update(cx, |repository, _| {
                        repository.apply_commits(operation, commits)
                    })
                    .await??;
                let message = match outcome {
                    OperationOutcome::Finished { skipped: 0 } => format!("{done} {count} commits"),
                    OperationOutcome::Finished { skipped } => format!(
                        "{done} {} commits, and skipped {skipped} that are already applied",
                        count.saturating_sub(skipped)
                    ),
                    outcome => return this.show_outcome(outcome, String::new(), cx),
                };
                this.show_message(message, cx)
            },
            window,
            cx,
        );
    }

    /// Removes `commits`, which come newest first, from the current branch.
    pub fn drop_commits(&self, commits: Vec<Oid>, window: &mut Window, cx: &mut App) {
        let count = commits.len();
        self.run(
            "rebase",
            async move |this, cx| {
                let selected = commits
                    .iter()
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>();
                let range = this
                    .repository
                    .update(cx, |repository, _| repository.rebase_range(commits))
                    .await??;
                let keeps_a_commit = range.base.is_some()
                    || range
                        .commits
                        .iter()
                        .any(|commit| !selected.contains(commit.sha.as_ref()));
                anyhow::ensure!(
                    keeps_a_commit,
                    Refusal("At least one commit of the branch must be kept".into())
                );
                let warning = format!(
                    "Drop {count} commits from the current branch? Their changes are removed."
                );
                let oldest = oldest_commit(&range)?;
                if !this
                    .confirm_rewriting_history(
                        "Drop Commits",
                        "Drop",
                        "Dropping them",
                        Some(warning),
                        oldest,
                        cx,
                    )
                    .await?
                {
                    return Ok(());
                }
                let steps = range.drop_steps(&selected);
                this.rebase(range, steps, format!("Dropped {count} commits"), cx)
                    .await
            },
            window,
            cx,
        );
    }

    /// Asks for the message of the one commit that `commits` are to become.
    pub fn show_squash_dialog(&self, commits: Vec<Oid>, window: &mut Window, cx: &mut App) {
        self.run(
            "rebase",
            async move |this, cx| {
                let selected = commits
                    .iter()
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>();
                let Some(range) = this
                    .rewrite_range(
                        commits,
                        "Squash Commits",
                        "Continue",
                        "Squashing them",
                        None,
                        cx,
                    )
                    .await?
                else {
                    return Ok(());
                };
                let operations = this.clone();
                this.workspace.update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        MessageDialog::squash(operations, range, selected, window, cx)
                    });
                })
            },
            window,
            cx,
        );
    }

    pub(super) fn squash(
        &self,
        range: RebaseRange,
        selected: HashSet<String>,
        message: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.run(
            "rebase",
            async move |this, cx| {
                let steps = range.squash_steps(&selected, &message);
                let done = format!("Squashed {} commits", selected.len());
                this.rebase(range, steps, done, cx).await
            },
            window,
            cx,
        );
    }

    fn show_outcome(
        &self,
        outcome: OperationOutcome,
        done: String,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        match outcome {
            OperationOutcome::Conflicts(paths) => {
                let repository = self.repository.clone();
                self.workspace.update_in(cx, |_, window, cx| {
                    resolve_conflicts(repository, paths, window, cx);
                })
            }
            OperationOutcome::Paused => {
                self.show_message("The rebase stopped for editing".into(), cx)
            }
            OperationOutcome::Finished { .. } => self.show_message(done, cx),
        }
    }

    /// Fixup… and Squash Into…: prepares the message of a commit of the local changes, which
    /// can then be joined to `commit`.
    pub fn prepare_fixup(
        &self,
        commit: Oid,
        action: RebaseAction,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.run(
            "commit",
            async move |this, cx| {
                let details = this.commit_details(commit, cx).await?;
                let target = FixupTarget {
                    repository: this.repository.entity_id(),
                    commit,
                    subject: subject(&details).to_string(),
                    action,
                };
                this.workspace.update_in(cx, |workspace, window, cx| {
                    let panel = workspace
                        .panel::<GitPanel>(cx)
                        .context("The Commit tool window is not available")?;
                    let is_shown = panel.update(cx, |panel, cx| {
                        let is_shown = panel.active_repository.as_ref() == Some(&this.repository);
                        if is_shown {
                            panel.prepare_fixup(target, cx);
                        }
                        is_shown
                    });
                    anyhow::ensure!(
                        is_shown,
                        Refusal(
                            "The Commit tool window shows another repository. Select this one \
                             and try again"
                                .into()
                        )
                    );
                    workspace.focus_panel::<GitPanel>(window, cx);
                    Ok(())
                })?
            },
            window,
            cx,
        );
    }

    /// Joins the commit that was just made to its target.
    pub fn rebase_after_fixup(&self, target: FixupTarget, window: &mut Window, cx: &mut App) {
        self.run(
            "rebase",
            async move |this, cx| {
                let Some(range) = this
                    .rewrite_range(
                        vec![target.commit],
                        "Rebase",
                        "Continue",
                        "Rebasing",
                        None,
                        cx,
                    )
                    .await?
                else {
                    return Ok(());
                };
                let mut rows = initial_plan(&range.commits);
                // The message may have been changed so much that it does not name the target.
                if let Some(position) = rows.iter().position(|row| {
                    Some(row.commit.sha.as_ref()) == range.head()
                        && row.action == RebaseAction::Pick
                }) {
                    let mut row = rows.remove(position);
                    row.action = target.action;
                    rows.insert(1.min(rows.len()), row);
                }
                let steps = plan_steps(&rows);
                this.rebase(range, steps, "Rebase finished".into(), cx)
                    .await
            },
            window,
            cx,
        );
    }

    pub fn show_repository_at(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        // Opened from a task, so that the Log, whose menu is closing, does not take the focus
        // back from the dialog.
        self.run(
            "ls-tree",
            async move |this, cx| {
                let operations = this.clone();
                this.workspace.update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        RevisionBrowser::new(
                            operations.workspace,
                            operations.repository,
                            commit,
                            window,
                            cx,
                        )
                    });
                })
            },
            window,
            cx,
        );
    }

    /// Asks where the patch of `commits`, newest first, is to go.
    pub fn show_create_patch_dialog(&self, commits: Vec<Oid>, window: &mut Window, cx: &mut App) {
        let operations = self.clone();
        self.run(
            "diff-tree",
            async move |this, cx| {
                let (description, name) = match commits.as_slice() {
                    [commit] => {
                        let details = this.commit_details(*commit, cx).await?;
                        let subject = details.message.lines().next().unwrap_or_default();
                        (
                            format!("{} {subject}", commit.display_short()),
                            subject.to_string(),
                        )
                    }
                    _ => {
                        let count = format!("{} commits", commits.len());
                        (count.clone(), count)
                    }
                };
                this.workspace.update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| CreatePatchDialog {
                        operations,
                        commits,
                        description: description.into(),
                        name: name.into(),
                        is_to_file: true,
                        is_reversed: false,
                        focus_handle: cx.focus_handle(),
                    });
                })
            },
            window,
            cx,
        );
    }
}

fn oldest_commit(range: &RebaseRange) -> Result<Oid> {
    range
        .commits
        .first()
        .context("There are no commits to rebase")?
        .sha
        .parse()
}

pub(crate) struct CreatePatchDialog {
    operations: BranchOperations,
    commits: Vec<Oid>,
    description: SharedString,
    name: SharedString,
    pub(crate) is_to_file: bool,
    pub(crate) is_reversed: bool,
    focus_handle: FocusHandle,
}

impl CreatePatchDialog {
    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let commits = self.commits.clone();
        let reverse = self.is_reversed;
        let receiver = self.operations.repository.update(cx, |repository, _| {
            repository.commits_patch(commits, reverse)
        });
        let patch = cx.background_spawn(async move { receiver.await? });
        if self.is_to_file {
            let name = self.name.clone();
            let workspace = self.operations.workspace.clone();
            // The workspace cannot be updated while it may still be updating this dialog.
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        save_patch(workspace, &name, patch, window, cx)
                    })
                    .log_err();
            });
        } else {
            copy_patch(self.operations.workspace.clone(), patch, window, cx);
        }
        cx.emit(DismissEvent);
    }

    fn render_destination(
        &self,
        is_to_file: bool,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_selected = self.is_to_file == is_to_file;
        let colors = cx.theme().colors();
        let color = if is_selected {
            colors.border_focused
        } else {
            colors.border
        };
        h_flex()
            .id(label)
            .debug_selector(move || format!("patch-destination-{label}"))
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.is_to_file = is_to_file;
                cx.notify();
            }))
            .child(
                h_flex()
                    .flex_none()
                    .size_3p5()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(color)
                    .when(is_selected, |this| {
                        this.child(div().size_1p5().rounded_full().bg(color))
                    }),
            )
            .child(Label::new(label))
    }
}

impl EventEmitter<DismissEvent> for CreatePatchDialog {}
impl ModalView for CreatePatchDialog {}

impl Focusable for CreatePatchDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CreatePatchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dialog_frame("Create Patch", false, cx)
            .track_focus(&self.focus_handle)
            .key_context("GitCreatePatchDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .child(
                ui::dialog_body()
                    .child(Label::new(self.description.clone()).truncate())
                    .child(self.render_destination(true, "Save to file", cx))
                    .child(self.render_destination(false, "Copy to clipboard", cx))
                    .child(
                        Checkbox::new("reverse-patch", self.is_reversed.into())
                            .label("Reverse patch")
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.is_reversed = *state == ToggleState::Selected;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "create-patch",
                        "Create",
                        true,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}
