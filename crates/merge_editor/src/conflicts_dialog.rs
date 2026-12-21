use std::sync::Arc;

use file_icons::FileIcons;
use git::repository::RepoPath;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyContext, Render, Subscription, WeakEntity, Window, px,
};
use menu::Cancel;
use project::git_store::{Repository, RepositoryEvent};
use theme::ActiveTheme as _;
use ui::{Divider, IconButton, Tooltip, prelude::*};
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};

use crate::{
    git_ops::{ConflictSide, accept_conflict_side, conflicted_repo_paths},
    merge_view::MergeEditorView,
};

pub struct ConflictsDialog {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    unresolved: Vec<RepoPath>,
    resolved: Vec<RepoPath>,
    selected_index: Option<usize>,
    busy: bool,
    _subscription: Subscription,
}

impl ConflictsDialog {
    pub fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        let git_store = workspace.project().read(cx).git_store().clone();
        let Some(repository) = git_store.read(cx).active_repository() else {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<ConflictsDialog>(),
                    "No active Git repository",
                ),
                cx,
            );
            return;
        };
        let conflicts = conflicted_repo_paths(&repository, cx);
        if conflicts.is_empty() {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<ConflictsDialog>(),
                    "No merge conflicts",
                ),
                cx,
            );
            return;
        }
        let workspace_weak = workspace.weak_handle();
        workspace.toggle_modal(window, cx, move |window, cx| {
            Self::new(repository, workspace_weak, window, cx)
        });
    }

    pub fn new(
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let unresolved = conflicted_repo_paths(&repository, cx);
        let selected_index = (!unresolved.is_empty()).then_some(0);
        let subscription = cx.subscribe(&repository, |this, _, event: &RepositoryEvent, cx| {
            if matches!(event, RepositoryEvent::StatusesChanged) {
                this.refresh_from_repo(cx);
            }
        });

        Self {
            focus_handle: cx.focus_handle(),
            workspace,
            repository,
            unresolved,
            resolved: Vec::new(),
            selected_index,
            busy: false,
            _subscription: subscription,
        }
    }

    fn refresh_from_repo(&mut self, cx: &mut Context<Self>) {
        let current = conflicted_repo_paths(&self.repository, cx);
        for old in &self.unresolved {
            if !current.contains(old) && !self.resolved.contains(old) {
                self.resolved.push(old.clone());
            }
        }
        self.unresolved = current;
        if self.unresolved.is_empty() {
            self.selected_index = None;
        } else {
            let max = self.unresolved.len() - 1;
            self.selected_index = Some(self.selected_index.unwrap_or(0).min(max));
        }
        cx.notify();
    }

    fn selected_path(&self) -> Option<RepoPath> {
        let idx = self.selected_index?;
        self.unresolved.get(idx).cloned()
    }

    pub fn accept_selected(&mut self, side: ConflictSide, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected_path() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        let task = accept_conflict_side(&self.repository, vec![path.clone()], side, cx);
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, _window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.unresolved.retain(|p| p != &path);
                        if !this.resolved.contains(&path) {
                            this.resolved.push(path.clone());
                        }
                        if this.unresolved.is_empty() {
                            this.selected_index = None;
                        } else {
                            let max = this.unresolved.len() - 1;
                            this.selected_index = Some(this.selected_index.unwrap_or(0).min(max));
                        }
                    }
                    Err(err) => {
                        log::error!("accept_selected failed: {err}");
                        if let Some(ws) = workspace.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.show_toast(
                                    Toast::new(
                                        NotificationId::unique::<ConflictsDialog>(),
                                        format!("Failed to resolve conflict: {err}"),
                                    ),
                                    cx,
                                );
                            });
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn merge_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.selected_path() else {
            return;
        };
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        let repo_for_cb = repository.clone();
        let on_resolved = Arc::new(
            move |resolved_path: RepoPath,
                  ws_weak: WeakEntity<Workspace>,
                  window: &mut Window,
                  cx: &mut App| {
                let remaining = conflicted_repo_paths(&repo_for_cb, cx);
                if remaining.iter().any(|p| p != &resolved_path) {
                    if let Some(ws) = ws_weak.upgrade() {
                        ws.update(cx, |ws, cx| {
                            ConflictsDialog::show(ws, window, cx);
                        });
                    }
                }
            },
        );

        cx.emit(DismissEvent);
        MergeEditorView::open(
            repository,
            path,
            "Yours",
            "Theirs",
            workspace,
            Some(on_resolved),
            window,
            cx,
        )
        .detach_and_log_err(cx);
    }

    fn summary_text(&self) -> String {
        match self.unresolved.len() {
            0 => "All conflicts resolved".to_string(),
            1 => "1 file with conflicts".to_string(),
            count => format!("{count} files with conflicts"),
        }
    }

    fn file_name_and_dir(path: &RepoPath) -> (String, String) {
        let std_path = path.as_std_path();
        let name = std_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.as_unix_str().to_string());
        let dir = std_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        (name, dir)
    }

    pub fn unresolved_count(&self) -> usize {
        self.unresolved.len()
    }

    pub fn resolved_count(&self) -> usize {
        self.resolved.len()
    }
}

impl EventEmitter<DismissEvent> for ConflictsDialog {}

impl Focusable for ConflictsDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for ConflictsDialog {}

impl Render for ConflictsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("ConflictsDialog");

        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let has_selection = self.selected_path().is_some();
        let can_act = has_selection && !self.busy;
        let summary = self.summary_text();

        v_flex()
            .id("conflicts-dialog")
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .w(px(680.))
            .max_h(px(520.))
            .elevation_3(cx)
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .rounded_lg()
            .on_action(cx.listener(|_, _: &Cancel, _, cx| {
                cx.emit(DismissEvent);
            }))
            .child(
                h_flex()
                    .flex_none()
                    .h(px(36.))
                    .px_4()
                    .justify_between()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(Label::new("Conflicts").weight(gpui::FontWeight::SEMIBOLD))
                    .child(
                        IconButton::new("conflicts-close-icon", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Close (Esc)"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(DismissEvent);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_3()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .child(
                                Label::new("Merge conflicts must be resolved before committing.")
                                    .size(LabelSize::Small),
                            )
                            .child(
                                Label::new(summary)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h(px(240.))
                            .gap_3()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .border_1()
                                    .border_color(colors.border)
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(
                                        h_flex()
                                            .flex_none()
                                            .h(px(26.))
                                            .px_3()
                                            .border_b_1()
                                            .border_color(colors.border)
                                            .bg(colors.surface_background)
                                            .child(
                                                Label::new("Name")
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .id("conflicts-file-list")
                                            .flex_1()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .when(!self.unresolved.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .px_3()
                                                        .py_1()
                                                        .bg(colors.surface_background)
                                                        .child(
                                                            Label::new("Unresolved")
                                                                .size(LabelSize::XSmall)
                                                                .color(Color::Muted),
                                                        ),
                                                )
                                                .children(self.unresolved.iter().enumerate().map(
                                                    |(idx, path)| {
                                                        let (name, dir) =
                                                            Self::file_name_and_dir(path);
                                                        let is_selected =
                                                            self.selected_index == Some(idx);
                                                        let icon = FileIcons::get_icon(
                                                            path.as_std_path(),
                                                            cx,
                                                        )
                                                        .map(Icon::from_path)
                                                        .unwrap_or_else(|| {
                                                            Icon::new(IconName::FileGeneric)
                                                        })
                                                        .size(IconSize::Small);
                                                        h_flex()
                                                            .id(("conflict-row", idx))
                                                            .w_full()
                                                            .h(px(26.))
                                                            .px_3()
                                                            .gap_2()
                                                            .cursor_pointer()
                                                            .when(is_selected, |el| {
                                                                el.bg(colors.element_selected)
                                                            })
                                                            .hover(|style| {
                                                                style.bg(colors.ghost_element_hover)
                                                            })
                                                            .child(icon)
                                                            .child(
                                                                div()
                                                                    .text_color(status.error)
                                                                    .text_sm()
                                                                    .child(name),
                                                            )
                                                            .when(!dir.is_empty(), |el| {
                                                                el.child(
                                                                    Label::new(dir)
                                                                        .size(LabelSize::Small)
                                                                        .color(Color::Muted)
                                                                        .truncate(),
                                                                )
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, event: &gpui::ClickEvent, window, cx| {
                                                                    this.selected_index = Some(idx);
                                                                    if event.click_count() >= 2 {
                                                                        this.merge_selected(window, cx);
                                                                    } else {
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            ))
                                                    },
                                                ))
                                            })
                                            .when(!self.resolved.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .px_3()
                                                        .py_1()
                                                        .bg(colors.surface_background)
                                                        .child(
                                                            Label::new("Resolved")
                                                                .size(LabelSize::XSmall)
                                                                .color(Color::Muted),
                                                        ),
                                                )
                                                .children(self.resolved.iter().enumerate().map(
                                                    |(idx, path)| {
                                                        let (name, dir) =
                                                            Self::file_name_and_dir(path);
                                                        h_flex()
                                                            .id(("resolved-row", idx))
                                                            .w_full()
                                                            .h(px(26.))
                                                            .px_3()
                                                            .gap_2()
                                                            .child(
                                                                Icon::new(IconName::Check)
                                                                    .size(IconSize::Small)
                                                                    .color(Color::Success),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_color(
                                                                        colors
                                                                            .version_control_added,
                                                                    )
                                                                    .text_sm()
                                                                    .child(name),
                                                            )
                                                            .when(!dir.is_empty(), |el| {
                                                                el.child(
                                                                    Label::new(dir)
                                                                        .size(LabelSize::Small)
                                                                        .color(Color::Muted)
                                                                        .truncate(),
                                                                )
                                                            })
                                                    },
                                                ))
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_none()
                                    .w(px(160.))
                                    .gap_2()
                                    .child(
                                        Button::new("conflicts-accept-yours", "Accept Yours")
                                            .full_width()
                                            .style(ButtonStyle::Outlined)
                                            .disabled(!can_act)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.accept_selected(
                                                    ConflictSide::Ours,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("conflicts-accept-theirs", "Accept Theirs")
                                            .full_width()
                                            .style(ButtonStyle::Outlined)
                                            .disabled(!can_act)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.accept_selected(
                                                    ConflictSide::Theirs,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("conflicts-merge", "Merge…")
                                            .full_width()
                                            .style(ButtonStyle::Filled)
                                            .disabled(!can_act)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.merge_selected(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .child(Divider::horizontal())
            .child(
                h_flex()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .justify_end()
                    .child(
                        Button::new("conflicts-close", "Close")
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(DismissEvent);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::status::{FileStatus, UnmergedStatus, UnmergedStatusCode};
    use gpui::TestAppContext;
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::Path;
    use workspace::Workspace;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    #[gpui::test]
    async fn test_conflicts_dialog_lists_conflicted_files(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/project",
            json!({
                ".git": {},
                "a.txt": "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n",
                "b.txt": "clean\n",
            }),
        )
        .await;
        fs.set_status_for_repo(
            Path::new("/project/.git"),
            &[(
                "a.txt",
                FileStatus::Unmerged(UnmergedStatus {
                    first_head: UnmergedStatusCode::Updated,
                    second_head: UnmergedStatusCode::Updated,
                }),
            )],
        );

        let project = Project::test(fs, ["/project".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));

        let repo = workspace
            .read_with(cx, |ws, cx| ws.project().read(cx).git_store().read(cx).active_repository())
            .expect("repository should exist");

        let dialog = cx.update(|window, cx| {
            let ws_weak = workspace.downgrade();
            cx.new(|cx| ConflictsDialog::new(repo, ws_weak, window, cx))
        });

        dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.unresolved_count(), 1);
            assert_eq!(dialog.resolved_count(), 0);
            assert_eq!(
                dialog.selected_path().map(|p| p.as_unix_str().to_string()),
                Some("a.txt".to_string())
            );
            assert_eq!(dialog.summary_text(), "1 file with conflicts");
        });
    }

    #[gpui::test]
    async fn test_conflicts_dialog_accept_yours_and_theirs_with_fake_repo(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/project",
            json!({
                ".git": {},
                "first.txt": "<<<<<<< HEAD\nours1\n=======\ntheirs1\n>>>>>>> branch\n",
                "second.txt": "<<<<<<< HEAD\nours2\n=======\ntheirs2\n>>>>>>> branch\n",
            }),
        )
        .await;
        let unmerged = FileStatus::Unmerged(UnmergedStatus {
            first_head: UnmergedStatusCode::Updated,
            second_head: UnmergedStatusCode::Updated,
        });
        fs.set_status_for_repo(
            Path::new("/project/.git"),
            &[("first.txt", unmerged), ("second.txt", unmerged)],
        );

        let project = Project::test(fs, ["/project".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));

        let repo = workspace
            .read_with(cx, |ws, cx| {
                ws.project().read(cx).git_store().read(cx).active_repository()
            })
            .expect("repository should exist");

        let dialog = cx.update(|window, cx| {
            let ws_weak = workspace.downgrade();
            cx.new(|cx| ConflictsDialog::new(repo.clone(), ws_weak, window, cx))
        });

        dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.unresolved_count(), 2);
            assert_eq!(dialog.summary_text(), "2 files with conflicts");
        });

        // Selecting index 0 and accepting Yours resolves the first file.
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.accept_selected(ConflictSide::Ours, window, cx);
        });
        cx.run_until_parked();

        dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.unresolved_count(), 1, "busy={}, resolved={}", dialog.busy, dialog.resolved_count());
            assert_eq!(dialog.resolved_count(), 1);
            assert_eq!(dialog.summary_text(), "1 file with conflicts");
        });

        // Accepting Theirs resolves the second file.
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.accept_selected(ConflictSide::Theirs, window, cx);
        });
        cx.run_until_parked();

        dialog.read_with(cx, |dialog, _| {
            assert_eq!(dialog.unresolved_count(), 0);
            assert_eq!(dialog.resolved_count(), 2);
            assert_eq!(dialog.summary_text(), "All conflicts resolved");
        });
    }
}
