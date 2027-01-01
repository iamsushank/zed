//! What the menu of the Log does with one or several commits of the history.

use super::BranchOperations;
use crate::{
    revision_browser::RevisionBrowser,
    shelf_ui::{confirm_button, copy_patch, dialog_frame, save_patch},
};
use git::Oid;
use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, SharedString, Window,
};
use ui::{Checkbox, prelude::*};
use util::ResultExt as _;
use workspace::ModalView;

impl BranchOperations {
    pub fn show_repository_at(&self, commit: Oid, window: &mut Window, cx: &mut App) {
        let operations = self.clone();
        self.update_workspace(
            move |_, workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    RevisionBrowser::new(
                        operations.workspace,
                        operations.repository,
                        commit,
                        window,
                        cx,
                    )
                });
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
