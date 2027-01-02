//! What the menu of a commit in the Log does.

use super::{BranchOperations, NamedRevision, split_remote};
use crate::{
    create_tag_at_commit,
    git_panel::GitPanel,
    shelf_ui::{confirm_button, dialog_frame, resolve_conflicts, text_field},
    smart_checkout,
};
use anyhow::Result;
use collections::HashSet;
use editor::{Editor, EditorEvent};
use git::{
    Oid,
    local_changes::SwitchOperation,
    normalize_branch_name,
    operation::{CommitOperation, OperationOutcome, Refusal},
    rebase::RebaseRange,
    repository::{Branch, CommitDetails, ResetMode},
};
use gpui::{
    App, AppContext as _, AsyncWindowContext, ClipboardItem, Context, DismissEvent, EventEmitter,
    FocusHandle, Focusable, PromptLevel, SharedString, Subscription, Window,
};
use ui::{Checkbox, prelude::*};
use workspace::ModalView;

/// Commits that these branches of a remote contain are not rewritten.
const PROTECTED_BRANCHES: [&str; 2] = ["master", "main"];

const RESET_MODES: [(ResetMode, &str, &str); 4] = [
    (
        ResetMode::Soft,
        "Soft",
        "Files won't change, differences will be staged for commit.",
    ),
    (
        ResetMode::Mixed,
        "Mixed",
        "Files won't change, differences won't be staged.",
    ),
    (
        ResetMode::Hard,
        "Hard",
        "Files will be reverted to the state of the selected commit. Warning: any local changes will be lost.",
    ),
    (
        ResetMode::Keep,
        "Keep",
        "Files will be reverted to the state of the selected commit, but local changes will be kept intact.",
    ),
];

pub(super) fn subject(details: &CommitDetails) -> &str {
    details.message.lines().next().unwrap_or_default()
}

impl BranchOperations {
    pub(super) async fn commit_details(
        &self,
        commit: Oid,
        cx: &mut AsyncWindowContext,
    ) -> Result<CommitDetails> {
        self.repository
            .update(cx, |repository, cx| {
                repository.show_commit(commit.to_string(), cx)
            })
            .await
    }

    fn current_branch(&self, cx: &mut AsyncWindowContext) -> Option<Branch> {
        self.repository
            .read_with(cx, |repository, _| repository.branch.clone())
    }

    pub(super) async fn confirm(
        &self,
        title: &str,
        detail: &str,
        button: &str,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool> {
        let answer = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Warning,
                title,
                Some(detail),
                &[button, "Cancel"],
                cx,
            )
        })?;
        Ok(answer.await == Ok(0))
    }

    pub fn run_on_commit(
        &self,
        operation: CommitOperation,
        commit: Oid,
        window: &mut Window,
        cx: &mut App,
    ) {
        let short = commit.display_short();
        let command = match operation {
            CommitOperation::CherryPick => format!("cherry-pick {short}"),
            CommitOperation::Revert => format!("revert {short}"),
            CommitOperation::Undo => "reset --soft HEAD~1".to_string(),
            CommitOperation::Drop => format!("rebase without {short}"),
        };
        self.run(
            command,
            async move |this, cx| {
                let details = this.commit_details(commit, cx).await?;
                let name = format!("{short} “{}”", subject(&details));
                if !this.confirm_rewriting(operation, commit, &name, cx).await? {
                    return Ok(());
                }
                let outcome = this
                    .repository
                    .update(cx, |repository, _| {
                        repository.run_commit_operation(operation, commit)
                    })
                    .await??;
                let skipped = match outcome {
                    OperationOutcome::Conflicts(paths) => {
                        let repository = this.repository.clone();
                        return this.workspace.update_in(cx, |_, window, cx| {
                            resolve_conflicts(repository, paths, window, cx);
                        });
                    }
                    OperationOutcome::Paused => {
                        return this.show_message("The rebase stopped for editing".into(), cx);
                    }
                    OperationOutcome::Finished { skipped } => skipped,
                };
                if operation == CommitOperation::Undo {
                    this.reuse_message(&details.message, cx)?;
                }
                let message = match operation {
                    CommitOperation::CherryPick | CommitOperation::Revert if skipped > 0 => {
                        format!("Skipped {name}: its changes are already applied")
                    }
                    CommitOperation::CherryPick => format!("Cherry-picked {name}"),
                    CommitOperation::Revert => format!("Reverted {name}"),
                    CommitOperation::Undo => format!("Undid commit {name}"),
                    CommitOperation::Drop => format!("Dropped commit {short}"),
                };
                this.show_message(message, cx)
            },
            window,
            cx,
        );
    }

    /// Refuses to rewrite protected history, and asks before other history is rewritten that
    /// has been pushed, or a commit gets lost.
    async fn confirm_rewriting(
        &self,
        operation: CommitOperation,
        commit: Oid,
        name: &str,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool> {
        let (title, button, action, warning) = match operation {
            CommitOperation::CherryPick | CommitOperation::Revert => return Ok(true),
            CommitOperation::Undo => ("Undo Commit", "Undo Commit", "Undoing it", None),
            CommitOperation::Drop => (
                "Drop Commit",
                "Drop",
                "Dropping it",
                Some(format!(
                    "Drop commit {name} from the current branch? Its changes are removed."
                )),
            ),
        };
        self.confirm_rewriting_history(title, button, action, warning, commit, cx)
            .await
    }

    pub(super) async fn confirm_rewriting_history(
        &self,
        title: &str,
        button: &str,
        action: &str,
        warning: Option<String>,
        commit: Oid,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool> {
        let mut warnings = Vec::from_iter(warning);
        let pushed_to = self.pushed_unprotected(commit, cx).await?;
        if !pushed_to.is_empty() {
            warnings.push(format!(
                "The commit is already pushed to {}. {action} rewrites published history; \
                 pushing afterwards needs a force push.",
                pushed_to.join(", ")
            ));
        }
        if warnings.is_empty() {
            return Ok(true);
        }
        self.confirm(title, &warnings.join("\n\n"), button, cx)
            .await
    }

    /// The branches of remotes that contain `commit`, which must not be a protected one.
    pub(super) async fn pushed_unprotected(
        &self,
        commit: Oid,
        cx: &mut AsyncWindowContext,
    ) -> Result<Vec<SharedString>> {
        let pushed_to = self
            .repository
            .update(cx, |repository, _| {
                repository.remote_branches_containing(commit)
            })
            .await??;
        if !pushed_to.is_empty() {
            let remotes = self.remotes(cx).await?;
            let protected = pushed_to.iter().find(|name| {
                split_remote(name, &remotes)
                    .is_ok_and(|(_, branch)| PROTECTED_BRANCHES.contains(&branch))
            });
            if let Some(protected) = protected {
                anyhow::bail!(Refusal(format!(
                    "The commit has already been pushed to protected branch '{protected}'."
                )));
            }
        }
        Ok(pushed_to)
    }

    /// Puts the message of an undone commit into the Commit tool window.
    fn reuse_message(&self, message: &str, cx: &mut AsyncWindowContext) -> Result<()> {
        self.workspace.update(cx, |workspace, cx| {
            let Some(panel) = workspace.panel::<GitPanel>(cx) else {
                return;
            };
            panel.update(cx, |panel, cx| {
                if panel.active_repository.as_ref() == Some(&self.repository) {
                    panel.set_commit_message(message, cx);
                }
            });
        })
    }

    pub fn show_message_dialog(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        self.run(
            "commit-tree",
            async move |this, cx| {
                let title = "Edit Commit Message";
                if !this
                    .confirm_rewriting_history(title, "Continue", title, None, commit, cx)
                    .await?
                {
                    return Ok(());
                }
                let details = this.commit_details(commit, cx).await?;
                let operations = this.clone();
                this.workspace.update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        MessageDialog::new(operations, commit, details, window, cx)
                    });
                })
            },
            window,
            cx,
        );
    }

    fn reword(&self, commit: Oid, message: String, window: &mut Window, cx: &mut App) {
        let short = commit.display_short();
        self.run(
            format!("commit-tree {short}"),
            async move |this, cx| {
                this.repository
                    .update(cx, |repository, _| {
                        repository.reword_commit(commit, message)
                    })
                    .await??;
                this.show_message(format!("Commit message of {short} changed"), cx)
            },
            window,
            cx,
        );
    }

    pub fn copy_message(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        self.run(
            "show",
            async move |this, cx| {
                let details = this.commit_details(commit, cx).await?;
                cx.update(|_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(details.message.to_string()))
                })
            },
            window,
            cx,
        );
    }

    pub fn show_reset_dialog(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        self.run(
            "reset",
            async move |this, cx| {
                let details = this.commit_details(commit, cx).await?;
                let operations = this.clone();
                this.workspace.update_in(cx, |workspace, window, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| {
                        ResetDialog::new(operations, commit, details, cx)
                    });
                })
            },
            window,
            cx,
        );
    }

    fn reset(&self, commit: Oid, mode: ResetMode, window: &mut Window, cx: &mut App) {
        let name = mode_name(mode).to_lowercase();
        let short = commit.display_short();
        self.run(
            format!("reset --{name} {short}"),
            async move |this, cx| {
                let branch = this.current_branch(cx);
                this.repository
                    .update(cx, |repository, cx| {
                        repository.reset(commit.to_string(), mode, cx)
                    })
                    .await??;
                let branch = branch.as_ref().map_or("HEAD", |branch| branch.name());
                this.show_message(format!("Reset {branch} to {short} ({name})"), cx)
            },
            window,
            cx,
        );
    }

    pub fn checkout_commit(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        let short = commit.display_short();
        self.run(
            format!("checkout {short}"),
            async move |this, cx| {
                let operation = SwitchOperation::Detached(commit.to_string());
                if !smart_checkout::switch(&this.workspace, &this.repository, operation, cx).await?
                {
                    return Ok(());
                }
                this.show_message(format!("Checked out {short}"), cx)
            },
            window,
            cx,
        );
    }

    pub fn checkout_local_branch(&self, name: String, window: &mut Window, cx: &mut App) {
        self.run(
            format!("checkout {name}"),
            async move |this, cx| {
                let operation = SwitchOperation::Branch(name.clone());
                if !smart_checkout::switch(&this.workspace, &this.repository, operation, cx).await?
                {
                    return Ok(());
                }
                this.show_message(format!("Checked out {name}"), cx)
            },
            window,
            cx,
        );
    }

    pub fn rebase_current_onto(&self, target: NamedRevision, window: &mut Window, cx: &mut App) {
        self.run(
            format!("rebase {}", target.name),
            async move |this, cx| {
                let branch = this.current_branch(cx);
                this.repository
                    .update(cx, |repository, _| {
                        repository.rebase_onto(target.reference.to_string())
                    })
                    .await??;
                let branch = branch.as_ref().map_or("HEAD", |branch| branch.name());
                this.show_message(format!("Rebased {branch} onto {}", target.name), cx)
            },
            window,
            cx,
        );
    }

    pub fn merge_into_current(&self, target: NamedRevision, window: &mut Window, cx: &mut App) {
        self.run(
            format!("merge {}", target.name),
            async move |this, cx| {
                let branch = this.current_branch(cx);
                let operation = SwitchOperation::Merge(target.name.to_string());
                if !smart_checkout::switch(&this.workspace, &this.repository, operation, cx).await?
                {
                    return Ok(());
                }
                let branch = branch.as_ref().map_or("HEAD", |branch| branch.name());
                this.show_message(format!("Merged {} into {branch}", target.name), cx)
            },
            window,
            cx,
        );
    }

    /// Asks, and then pushes the commits of the current branch up to `commit`.
    pub fn push_up_to(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        let short = commit.display_short();
        self.run(
            format!("push {short}"),
            async move |this, cx| {
                let branch = this
                    .current_branch(cx)
                    .ok_or_else(|| Refusal("No branch is checked out".into()))?;
                let contained = |revision: String, cx: &mut AsyncWindowContext| {
                    this.repository.update(cx, |repository, _| {
                        repository.is_contained(commit, revision)
                    })
                };
                anyhow::ensure!(
                    contained("HEAD".into(), cx).await??,
                    Refusal("The commit is not in the current branch".into())
                );
                let Some((remote, remote_branch, sets_upstream)) =
                    this.push_target(&branch, cx).await?
                else {
                    return Ok(());
                };
                let target = format!("{remote}/{remote_branch}");
                if !sets_upstream
                    && let Some(upstream) = &branch.upstream
                    && contained(upstream.ref_name.to_string(), cx).await??
                {
                    return this.show_message(format!("{target} already contains {short}"), cx);
                }
                let details = this.commit_details(commit, cx).await?;
                let question = format!(
                    "Push all commits up to {short} “{}” to {target}?",
                    subject(&details)
                );
                if !this
                    .confirm("Push All up to Here", &question, "Push", cx)
                    .await?
                {
                    return Ok(());
                }
                this.push(
                    commit.to_string().into(),
                    format!("refs/heads/{remote_branch}"),
                    remote,
                    None,
                    cx,
                )
                .await?;
                this.show_message(format!("Pushed {short} to {target}"), cx)
            },
            window,
            cx,
        );
    }

    pub fn show_new_branch_dialog(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        let operations = self.clone();
        self.update_workspace(
            move |_, workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    NewBranchDialog::new(operations, commit, window, cx)
                });
            },
            window,
            cx,
        );
    }

    pub fn show_new_tag_dialog(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        self.update_workspace(
            move |this, workspace, window, cx| {
                let repository = this.repository.clone();
                create_tag_at_commit(commit, false, repository, workspace, window, cx);
            },
            window,
            cx,
        );
    }

    fn create_branch_at(
        &self,
        name: String,
        commit: Oid,
        checks_out: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.run(
            format!("branch {name}"),
            async move |this, cx| {
                let commit = commit.to_string();
                if checks_out {
                    let operation = SwitchOperation::NewBranch {
                        name: name.clone(),
                        base: commit,
                    };
                    if !smart_checkout::switch(&this.workspace, &this.repository, operation, cx)
                        .await?
                    {
                        return Ok(());
                    }
                } else {
                    this.repository
                        .update(cx, |repository, _| {
                            repository.create_ref(format!("refs/heads/{name}"), commit)
                        })
                        .await??;
                }
                let message = if checks_out {
                    format!("Created and checked out {name}")
                } else {
                    format!("Created branch {name}")
                };
                this.show_message(message, cx)
            },
            window,
            cx,
        );
    }
}

fn mode_name(mode: ResetMode) -> &'static str {
    RESET_MODES
        .iter()
        .find(|(candidate, _, _)| *candidate == mode)
        .map_or("", |(_, name, _)| name)
}

pub(crate) struct ResetDialog {
    operations: BranchOperations,
    commit: Oid,
    details: CommitDetails,
    branch: SharedString,
    mode: ResetMode,
    focus_handle: FocusHandle,
}

impl ResetDialog {
    fn new(
        operations: BranchOperations,
        commit: Oid,
        details: CommitDetails,
        cx: &mut Context<Self>,
    ) -> Self {
        let branch = operations.repository.read(cx).branch.as_ref().map_or_else(
            || "Detached HEAD".into(),
            |branch| branch.name().to_string().into(),
        );
        Self {
            operations,
            commit,
            details,
            branch,
            mode: ResetMode::Mixed,
            focus_handle: cx.focus_handle(),
        }
    }

    pub(crate) fn set_mode(&mut self, mode: ResetMode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    fn move_selection(&mut self, offset: isize, cx: &mut Context<Self>) {
        let index = RESET_MODES
            .iter()
            .position(|(mode, _, _)| *mode == self.mode)
            .and_then(|index| index.checked_add_signed(offset));
        if let Some((mode, _, _)) = index.and_then(|index| RESET_MODES.get(index)) {
            self.set_mode(*mode, cx);
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.operations.reset(self.commit, self.mode, window, cx);
        cx.emit(DismissEvent);
    }

    fn render_mode(
        &self,
        (mode, name, hint): (ResetMode, &'static str, &'static str),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_selected = self.mode == mode;
        let colors = cx.theme().colors();
        let color = if is_selected {
            colors.border_focused
        } else {
            colors.border
        };
        h_flex()
            .id(name)
            .debug_selector(move || format!("reset-mode-{name}"))
            .items_start()
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
            .child(
                h_flex()
                    .mt_0p5()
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
            .child(
                v_flex()
                    .min_w_0()
                    .child(Label::new(name))
                    .child(Label::new(hint).size(LabelSize::Small).color(Color::Muted)),
            )
    }
}

impl EventEmitter<DismissEvent> for ResetDialog {}
impl ModalView for ResetDialog {}

impl Focusable for ResetDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ResetDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let modes = RESET_MODES.map(|mode| self.render_mode(mode, cx).into_any_element());
        dialog_frame("Git Reset", false, cx)
            .track_focus(&self.focus_handle)
            .key_context("GitResetDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_selection(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_selection(1, cx)))
            .child(
                ui::dialog_body()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(Label::new(self.branch.clone()).weight(gpui::FontWeight::SEMIBOLD))
                        .child(
                            Icon::new(IconName::ArrowRight)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(self.commit.display_short()).weight(gpui::FontWeight::SEMIBOLD),
                        )
                        .child(
                            div().min_w_0().flex_1().child(
                                Label::new(format!(
                                    "{} · {}",
                                    subject(&self.details),
                                    self.details.author_name
                                ))
                                .truncate(),
                            ),
                        ),
                )
                .child(Label::new(
                    "This will reset the current branch head to the selected commit, and update the \
                     working tree and the index according to the selected mode:",
                ))
                .children(modes),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "reset",
                        "Reset",
                        true,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}

pub(crate) struct NewBranchDialog {
    operations: BranchOperations,
    commit: Oid,
    pub(crate) name_editor: gpui::Entity<Editor>,
    pub(crate) checks_out: bool,
    _subscription: Subscription,
}

impl NewBranchDialog {
    fn new(
        operations: BranchOperations,
        commit: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_editor = cx.new(|cx| Editor::single_line(window, cx));
        let subscription = cx.subscribe(&name_editor, |_, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        Self {
            operations,
            commit,
            name_editor,
            checks_out: true,
            _subscription: subscription,
        }
    }

    fn name(&self, cx: &App) -> String {
        normalize_branch_name(&self.name_editor.read(cx).text(cx))
    }

    fn is_taken(&self, name: &str, cx: &App) -> bool {
        self.operations
            .repository
            .read(cx)
            .branch_list
            .iter()
            .any(|branch| !branch.is_remote() && branch.name() == name)
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name(cx);
        if name.is_empty() || self.is_taken(&name, cx) {
            return;
        }
        self.operations
            .create_branch_at(name, self.commit, self.checks_out, window, cx);
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for NewBranchDialog {}
impl ModalView for NewBranchDialog {}

impl Focusable for NewBranchDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name_editor.focus_handle(cx)
    }
}

impl Render for NewBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.name(cx);
        let is_taken = self.is_taken(&name, cx);
        let title = format!("Create New Branch from {}", self.commit.display_short());
        dialog_frame(title, false, cx)
            .key_context("NewBranchDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .child(
                ui::dialog_body()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new("New branch name:").size(LabelSize::Small))
                            .child(text_field(&self.name_editor, cx)),
                    )
                    .when(is_taken, |dialog| {
                        dialog.child(
                            Label::new(format!("Branch '{name}' already exists"))
                                .size(LabelSize::Small)
                                .color(Color::Error),
                        )
                    })
                    .child(
                        Checkbox::new("checkout-branch", self.checks_out.into())
                            .label("Checkout branch")
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.checks_out = *state == ToggleState::Selected;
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
                        "create-branch",
                        "Create",
                        !name.is_empty() && !is_taken,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}

/// What the message of the dialog is for.
enum MessageUse {
    Reword(Oid),
    Squash(RebaseRange, HashSet<String>),
}

pub(crate) struct MessageDialog {
    operations: BranchOperations,
    purpose: MessageUse,
    label: SharedString,
    initial_message: SharedString,
    pub(crate) message_editor: gpui::Entity<Editor>,
    _subscription: Subscription,
}

impl MessageDialog {
    fn new(
        operations: BranchOperations,
        commit: Oid,
        details: CommitDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let label = format!(
            "Edit message for commit {} by {}",
            commit.display_short(),
            details.author_name
        );
        Self::with_purpose(
            operations,
            MessageUse::Reword(commit),
            label.into(),
            details.message,
            window,
            cx,
        )
    }

    pub(super) fn squash(
        operations: BranchOperations,
        range: RebaseRange,
        selected: HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let message = range.combined_message(&selected).into();
        Self::with_purpose(
            operations,
            MessageUse::Squash(range, selected),
            "Edit message for squashed commit".into(),
            message,
            window,
            cx,
        )
    }

    fn with_purpose(
        operations: BranchOperations,
        purpose: MessageUse,
        label: SharedString,
        initial_message: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let message_editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(8, 20, window, cx);
            editor.set_text(initial_message.trim(), window, cx);
            editor.move_to_beginning(&Default::default(), window, cx);
            editor
        });
        let subscription = cx.subscribe(&message_editor, |_, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        Self {
            operations,
            purpose,
            label,
            initial_message,
            message_editor,
            _subscription: subscription,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &git::Commit, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message_editor.read(cx).text(cx);
        if message.trim().is_empty() {
            return;
        }
        match &self.purpose {
            MessageUse::Reword(commit) => {
                if message.trim() != self.initial_message.trim() {
                    self.operations.reword(*commit, message, window, cx);
                }
            }
            MessageUse::Squash(range, selected) => {
                self.operations
                    .squash(range.clone(), selected.clone(), message, window, cx);
            }
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for MessageDialog {}
impl ModalView for MessageDialog {}

impl Focusable for MessageDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.message_editor.focus_handle(cx)
    }
}

impl Render for MessageDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.message_editor.read(cx).text(cx).trim().is_empty();
        let title = match self.purpose {
            MessageUse::Reword(_) => "Edit Commit Message",
            MessageUse::Squash(..) => "Squashed Commit Message",
        };
        dialog_frame(title, false, cx)
            // Has the keys of the editor for a commit message.
            .key_context("GitCommit")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .child(
                ui::dialog_body()
                    .child(
                        Label::new(self.label.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(h_flex().child(text_field(&self.message_editor, cx))),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "edit-message",
                        "OK",
                        !is_empty,
                        cx.listener(|this, _, window, cx| this.confirm(&git::Commit, window, cx)),
                    )),
            )
    }
}
