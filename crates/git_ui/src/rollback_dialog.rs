use crate::{
    shelf_tree::{DiffPreviewer, FileChecklist, FileChecklistEvent, TreeFile},
    shelf_ui::{confirm_button, dialog_frame, working_copy_texts},
};
use gpui::{DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Subscription, WeakEntity};
use project::{Project, git_store::Repository};
use shelf::ChangeKind;
use ui::{Checkbox, prelude::*};
use workspace::{ModalView, Workspace};

/// Called with the paths of the checked files and whether to delete the added ones.
type OnRollback = Box<dyn FnOnce(Vec<SharedString>, bool, &mut Window, &mut App)>;

/// Asks which of the changed files go back to the last commit.
pub(crate) struct RollbackDialog {
    project: Entity<Project>,
    repository: Entity<Repository>,
    pub(crate) checklist: Entity<FileChecklist>,
    is_unstaged_only: bool,
    is_added_deleted: bool,
    previewer: Entity<DiffPreviewer>,
    has_preview: bool,
    on_rollback: Option<OnRollback>,
    _subscription: Subscription,
}

impl RollbackDialog {
    pub fn new(
        project: Entity<Project>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        files: Vec<TreeFile>,
        is_unstaged_only: bool,
        on_rollback: OnRollback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let checked = (0..files.len()).collect();
        let root_label = repository.read(cx).display_name();
        let checklist = cx.new(|cx| FileChecklist::new(root_label, files, checked, false, cx));
        let previewer = cx.new(|_| DiffPreviewer::new(project.clone(), workspace));
        let subscription = cx.subscribe_in(&checklist, window, Self::on_checklist_event);
        Self {
            project,
            repository,
            checklist,
            is_unstaged_only,
            is_added_deleted: false,
            previewer,
            has_preview: false,
            on_rollback: Some(on_rollback),
            _subscription: subscription,
        }
    }

    fn on_checklist_event(
        &mut self,
        _: &Entity<FileChecklist>,
        event: &FileChecklistEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let FileChecklistEvent::ShowDiff(index) = event
            && let Some(file) = self.checklist.read(cx).files().get(*index).cloned()
        {
            let texts = working_copy_texts(&self.project, &self.repository, &file.path, cx);
            self.previewer.update(cx, |previewer, cx| {
                previewer.show(
                    file.path,
                    ("Last commit".into(), "Your version".into()),
                    texts,
                    window,
                    cx,
                )
            });
            self.has_preview = true;
        }
        cx.notify();
    }

    /// How many of the checked files were added, modified and deleted.
    fn counts(&self, cx: &App) -> [usize; 3] {
        let mut counts = [0; 3];
        for file in self.checklist.read(cx).checked_files() {
            let [added, modified, deleted] = &mut counts;
            match file.kind {
                ChangeKind::Added => *added += 1,
                ChangeKind::Modified => *modified += 1,
                ChangeKind::Deleted => *deleted += 1,
            }
        }
        counts
    }

    #[cfg(test)]
    pub(crate) fn set_added_deleted(&mut self, is_added_deleted: bool) {
        self.is_added_deleted = is_added_deleted;
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = self.checklist.read(cx).checked_paths();
        if paths.is_empty() {
            return;
        }
        if let Some(on_rollback) = self.on_rollback.take() {
            on_rollback(paths, self.is_added_deleted, window, cx);
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for RollbackDialog {}
impl ModalView for RollbackDialog {}

impl Focusable for RollbackDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.checklist.focus_handle(cx)
    }
}

impl Render for RollbackDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [added, modified, deleted] = self.counts(cx);
        let can_confirm = added + modified + deleted > 0;
        let (title, warning) = if self.is_unstaged_only {
            (
                "Rollback Unstaged Changes",
                "Rollback replaces the selected files with their staged versions.",
            )
        } else {
            (
                "Rollback Changes",
                "Rollback discards uncommitted changes in the selected files.",
            )
        };
        let count = |count: usize, what: &str, color| {
            (count > 0).then(|| {
                Label::new(format!("{count} {what}"))
                    .size(LabelSize::Small)
                    .color(color)
            })
        };
        dialog_frame(title, self.has_preview, cx)
            .key_context("RollbackDialog")
            .on_action(cx.listener(Self::cancel))
            // In the list the other key shows a diff.
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.confirm(&menu::Confirm, window, cx)
            }))
            .child(
                ui::dialog_body()
                    .child(div().h(px(240.)).child(self.checklist.clone()))
                    .when(self.has_preview, |dialog| {
                        dialog.child(div().h(px(260.)).child(self.previewer.clone()))
                    })
                    .child(
                        h_flex()
                            .gap_3()
                            .when(!can_confirm, |this| {
                                this.child(
                                    Label::new("No files selected")
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            })
                            .children(count(added, "added", Color::Created))
                            .children(count(modified, "modified", Color::Modified))
                            .children(count(deleted, "deleted", Color::Deleted)),
                    )
                    .when(!self.is_unstaged_only, |dialog| {
                        dialog.child(
                            Checkbox::new(
                                "delete-added",
                                (self.is_added_deleted && added > 0).into(),
                            )
                            .label("Delete local copies of added files")
                            .disabled(added == 0)
                            .on_click(cx.listener(
                                |this, state: &ToggleState, _, cx| {
                                    this.is_added_deleted = *state == ToggleState::Selected;
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(
                        Label::new(warning)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("close", "Close").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "rollback",
                        "Rollback",
                        can_confirm,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}
