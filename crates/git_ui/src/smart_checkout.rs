//! What happens when local changes are in the way of a checkout or a merge: the dialog with the
//! files, and the switch that stashes them and brings them back, or discards them.

use crate::{
    shelf_ui::{confirm_button, dialog_frame, resolve_conflicts, show_problem},
    stash_dialog::save_repository_buffers,
};
use anyhow::{Context as _, Result};
use futures::channel::oneshot;
use git::local_changes::{
    InTheWay, LocalChangesOutcome, LocalChangesRequest, SwitchMode, SwitchOperation,
    files_in_the_way,
};
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PromptLevel, WeakEntity, Window,
};
use project::git_store::Repository;
use ui::{Tooltip, prelude::*};
use workspace::{ModalView, Workspace};

/// Runs `operation`, and asks what to do if local changes are in its way. Returns false if it was
/// not done, or not without something left for the user to look at, which was then shown.
pub(crate) async fn switch(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    operation: SwitchOperation,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().downgrade())?;
    save_repository_buffers(&project, repository, cx).await?;
    let Err(error) = attempt(repository, &operation, cx).await else {
        return Ok(true);
    };
    let is_local = project.read_with(cx, |project, _| project.is_local())?;
    let Some(in_the_way) = files_in_the_way(&format!("{error:#}")).filter(|_| is_local) else {
        return Err(error);
    };
    let is_merge = matches!(operation, SwitchOperation::Merge(_));
    let files = match in_the_way {
        InTheWay::LocalChanges(files) => files,
        InTheWay::UntrackedFiles { files, removed } => {
            let (what, action) = if is_merge {
                ("merge", "merge")
            } else {
                ("checkout", "switch branches")
            };
            let fate = if removed { "removed" } else { "overwritten" };
            let detail = format!(
                "The following untracked working tree files would be {fate} by {what}:\n{}\n\
                 Please move or remove them before you {action}.",
                files.join("\n")
            );
            let answer = cx.update(|window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Untracked files prevent {what}"),
                    Some(&detail),
                    &["OK"],
                    cx,
                )
            })?;
            answer.await.context("the question was not answered")?;
            return Ok(false);
        }
    };

    let (sender, receiver) = oneshot::channel();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| {
            LocalChangesDialog::new(files, is_merge, sender, cx)
        });
    })?;
    // A dialog that was closed in another way drops the sender.
    let Ok(mode) = receiver.await else {
        return Ok(false);
    };
    save_repository_buffers(&project, repository, cx).await?;
    let outcome = repository
        .update(cx, |repository, _| {
            repository.local_changes(LocalChangesRequest::Switch { operation, mode })
        })
        .await??;
    const KEPT: &str = "Your local changes are kept in the stash.";
    match outcome {
        LocalChangesOutcome::Done => return Ok(true),
        LocalChangesOutcome::Conflicts(paths) => {
            workspace.update_in(cx, |workspace, window, cx| {
                show_problem(
                    workspace,
                    format!("Restoring the local changes ran into conflicts. {KEPT}"),
                    cx,
                );
                resolve_conflicts(repository.clone(), paths, window, cx);
            })?;
        }
        LocalChangesOutcome::StoppedWithChangesStashed(paths) => {
            workspace.update_in(cx, |workspace, window, cx| {
                show_problem(workspace, format!("Stopped at conflicts. {KEPT}"), cx);
                resolve_conflicts(repository.clone(), paths, window, cx);
            })?;
        }
        LocalChangesOutcome::RestoreFailed(message) | LocalChangesOutcome::CopyFailed(message) => {
            workspace.update(cx, |workspace, cx| {
                show_problem(
                    workspace,
                    format!("Could not restore local changes after checkout. {KEPT}\n{message}"),
                    cx,
                );
            })?;
        }
    }
    Ok(false)
}

async fn attempt(
    repository: &Entity<Repository>,
    operation: &SwitchOperation,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let operation = operation.clone();
    if let SwitchOperation::CheckoutAndRebase { branch, onto } = operation {
        repository
            .update(cx, |repository, _| repository.change_branch(branch))
            .await??;
        return repository
            .update(cx, |repository, _| repository.rebase_onto(onto))
            .await?;
    }
    repository
        .update(cx, |repository, _| match operation {
            SwitchOperation::Branch(name) => repository.change_branch(name),
            SwitchOperation::Detached(revision) => repository.checkout_revision(revision),
            SwitchOperation::NewBranch { name, base } => repository.create_branch(name, Some(base)),
            SwitchOperation::Merge(branch) => repository.merge_branch(branch),
            SwitchOperation::CheckoutAndRebase { branch, .. } => repository.change_branch(branch),
        })
        .await?
}

pub(crate) struct LocalChangesDialog {
    pub(crate) files: Vec<String>,
    is_merge: bool,
    answer: Option<oneshot::Sender<SwitchMode>>,
    focus_handle: FocusHandle,
}

impl LocalChangesDialog {
    fn new(
        files: Vec<String>,
        is_merge: bool,
        answer: oneshot::Sender<SwitchMode>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            files,
            is_merge,
            answer: Some(answer),
            focus_handle: cx.focus_handle(),
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        self.answer = None;
        cx.emit(DismissEvent);
    }

    pub(crate) fn choose(&mut self, mode: SwitchMode, cx: &mut Context<Self>) {
        if let Some(answer) = self.answer.take()
            && answer.send(mode).is_err()
        {
            log::warn!("nothing waits for the answer about the local changes any more");
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for LocalChangesDialog {}
impl ModalView for LocalChangesDialog {}

impl Focusable for LocalChangesDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LocalChangesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, operation, smart, cancel, after) = if self.is_merge {
            (
                "Git Merge Problem",
                "Merge",
                "Smart Merge",
                "Don't Merge",
                "merging",
            )
        } else {
            (
                "Git Checkout Problem",
                "Checkout",
                "Smart Checkout",
                "Don't Checkout",
                "checkout",
            )
        };
        dialog_frame(title, false, cx)
            .track_focus(&self.focus_handle)
            .key_context("GitLocalChangesDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(
                cx.listener(|this, _: &menu::Confirm, _, cx| this.choose(SwitchMode::Smart, cx)),
            )
            .child(
                ui::dialog_body()
                    .child(Label::new(format!(
                        "{operation} would overwrite the local changes in these files."
                    )))
                    .child(
                        Label::new(format!(
                            "{smart} stashes your changes and restores them after {after}."
                        ))
                        .color(Color::Muted),
                    )
                    .child(
                        v_flex()
                            .id("files-in-the-way")
                            .max_h(spec_rems(224.))
                            .overflow_y_scroll()
                            .p_1()
                            .border_1()
                            .border_color(cx.theme().colors().border)
                            .rounded_sm()
                            .children(self.files.iter().map(|file| Label::new(file.clone()))),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .when(!self.is_merge, |footer| {
                        footer.child(
                            h_flex().flex_1().child(
                                ui::DialogButton::new("force", "Force Checkout")
                                    .tooltip(Tooltip::text(
                                        "Discard local changes in affected repositories",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.choose(SwitchMode::Force, cx)
                                    })),
                            ),
                        )
                    })
                    .child(ui::DialogButton::new("cancel", cancel).on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "smart",
                        smart,
                        true,
                        cx.listener(|this, _, _, cx| this.choose(SwitchMode::Smart, cx)),
                    )),
            )
    }
}
