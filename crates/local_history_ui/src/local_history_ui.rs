mod history_view;
mod recent_changes;
mod selection_history;

pub use history_view::{LocalHistoryView, LocalHistoryViewEvent};

use editor::{Editor, ToPoint as _};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    PromptLevel, Render, SharedString, WeakEntity, Window,
};
use history_view::SelectedLines;
use language::Point;
use local_history::LocalHistory;
use notifications::status_toast::StatusToast;
use project::ProjectPath;
use project_panel::ProjectPanel;
use std::ops::{Range, RangeInclusive};
use time::{OffsetDateTime, UtcOffset};
use ui::{Headline, HeadlineSize, Icon, IconName, Label, LabelSize, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};
use zed_actions::local_history::{
    ClearHistory, PutLabel, RecentChanges, ShowHistory, ShowHistoryForSelection,
};

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ShowHistory, window, cx| {
            match active_path(workspace, cx) {
                Some(path) => open_history(workspace, path, window, cx),
                None => show_message(workspace, "Open a file to show its history", cx),
            }
        });
        workspace.register_action(|workspace, _: &ShowHistoryForSelection, window, cx| {
            show_selection_history(workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &PutLabel, window, cx| {
            let Some(history) = history_of(workspace, cx) else {
                return;
            };
            if !history.read(cx).is_enabled() {
                show_message(workspace, "Local History is turned off", cx);
                return;
            }
            let workspace_handle = cx.weak_entity();
            workspace.toggle_modal(window, cx, |window, cx| {
                PutLabelModal::new(history, workspace_handle, window, cx)
            });
        });
        workspace.register_action(|workspace, _: &RecentChanges, window, cx| {
            if let Some(history) = history_of(workspace, cx) {
                recent_changes::toggle(workspace, history, window, cx);
            }
        });
        workspace.register_action(|workspace, _: &ClearHistory, window, cx| {
            clear_history(workspace, window, cx);
        });
        // Only while the Project panel has the focus, where the action is about its selection.
        workspace.register_action_renderer(|div, workspace, window, cx| {
            let Some(panel) = workspace.panel::<ProjectPanel>(cx) else {
                return div;
            };
            if !panel.focus_handle(cx).contains_focused(window, cx) {
                return div;
            }
            let Some(path) = panel.read(cx).selected_entry_project_path(cx) else {
                return div;
            };
            let workspace = cx.weak_entity();
            div.capture_action(move |_: &ShowHistory, window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        open_history(workspace, path.clone(), window, cx);
                    })
                    .log_err();
                cx.stop_propagation();
            })
        });
    })
    .detach();
}

fn history_of(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<Entity<LocalHistory>> {
    let history = LocalHistory::for_project(workspace.project(), cx);
    if history.is_none() {
        show_message(
            workspace,
            "Local History is only kept for projects on this computer",
            cx,
        );
    }
    history
}

fn active_path(workspace: &Workspace, cx: &App) -> Option<ProjectPath> {
    let item = workspace.active_item(cx)?;
    item.project_path(cx).or_else(|| {
        let view = item.downcast::<LocalHistoryView>()?;
        workspace::Item::active_project_path(view.read(cx), cx)
    })
}

pub(crate) fn open_history(
    workspace: &mut Workspace,
    path: ProjectPath,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_view(workspace, path, None, window, cx);
}

fn show_selection_history(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let selection = workspace
        .active_item_as::<Editor>(cx)
        .and_then(|editor| selected_lines(&editor, cx));
    match selection {
        Some((path, lines)) => open_view(workspace, path, Some(lines), window, cx),
        None => show_message(
            workspace,
            "Open a file to show the history of its selection",
            cx,
        ),
    }
}

fn selected_lines(editor: &Entity<Editor>, cx: &App) -> Option<(ProjectPath, SelectedLines)> {
    let editor = editor.read(cx);
    let multibuffer = editor.buffer().read(cx);
    let buffer = multibuffer.as_singleton()?.read(cx);
    let file = buffer.file()?;
    let path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    };
    let snapshot = multibuffer.snapshot(cx);
    let selection = editor.selections.newest_anchor();
    let selection = selection.start.to_point(&snapshot)..selection.end.to_point(&snapshot);
    Some((
        path,
        SelectedLines {
            lines: lines_of(selection),
            text: buffer.text().into(),
        },
    ))
}

/// A selection that ends at the start of a line does not include that line.
fn lines_of(selection: Range<Point>) -> RangeInclusive<usize> {
    let start = selection.start.row as usize;
    let end = selection.end.row as usize;
    if selection.end.column == 0 && end > start {
        start..=end - 1
    } else {
        start..=end
    }
}

fn open_view(
    workspace: &mut Workspace,
    path: ProjectPath,
    selected_lines: Option<SelectedLines>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(history) = history_of(workspace, cx) else {
        return;
    };
    let project = workspace.project().clone();
    let folder = project
        .read(cx)
        .worktree_for_id(path.worktree_id, cx)
        .and_then(|worktree| {
            let worktree = worktree.read(cx);
            (worktree.is_visible() && !worktree.is_single_file()).then(|| {
                let name = path.path.file_name().unwrap_or(worktree.root_name_str());
                (worktree.abs_path(), SharedString::from(name.to_string()))
            })
        });
    let Some((root, name)) = folder else {
        show_message(
            workspace,
            "Local History is only kept for files in the folders of the project",
            cx,
        );
        return;
    };
    let lines = selected_lines.as_ref().map(|selected| &selected.lines);
    let existing = workspace
        .items_of_type::<LocalHistoryView>(cx)
        .find(|view| view.read(cx).shows(&path, lines));
    if let Some(view) = existing {
        view.update(cx, |view, cx| {
            view.set_selected_lines(selected_lines);
            view.reload(window, cx);
        });
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let workspace_handle = cx.weak_entity();
    let view = cx.new(|cx| {
        LocalHistoryView::new(
            history,
            project,
            workspace_handle,
            root,
            name,
            path,
            selected_lines,
            window,
            cx,
        )
    });
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

fn clear_history(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(history) = history_of(workspace, cx) else {
        return;
    };
    let answer = window.prompt(
        PromptLevel::Warning,
        "Clear the Local History of this project?",
        Some("All of its revisions and labels will be deleted. This cannot be undone."),
        &["Clear", "Cancel"],
        cx,
    );
    cx.spawn_in(window, async move |this, cx| {
        if answer.await != Ok(0) {
            return;
        }
        let cleared = history.read_with(cx, |history, cx| history.clear(cx)).await;
        this.update_in(cx, |workspace, window, cx| {
            match cleared {
                Ok(()) => show_message(workspace, "Local History cleared", cx),
                Err(error) => show_error(workspace, "Cannot clear Local History", &error, cx),
            }
            let views: Vec<_> = workspace.items_of_type::<LocalHistoryView>(cx).collect();
            for view in views {
                view.update(cx, |view, cx| view.reload(window, cx));
            }
        })
        .log_err();
    })
    .detach();
}

pub(crate) fn show_message(
    workspace: &mut Workspace,
    message: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let toast = StatusToast::new(message, cx, |toast, _| {
        toast.icon(
            Icon::new(IconName::HistoryRerun)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
    });
    workspace.toggle_status_toast(toast, cx);
}

pub(crate) fn show_error(
    workspace: &mut Workspace,
    title: &str,
    error: &anyhow::Error,
    cx: &mut Context<Workspace>,
) {
    let toast = StatusToast::new(format!("{title}: {}", message_of(error)), cx, |toast, _| {
        toast
            .icon(
                Icon::new(IconName::XCircle)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .auto_dismiss(false)
            .dismiss_button(true)
    });
    workspace.toggle_status_toast(toast, cx);
}

pub(crate) fn message_of(error: &anyhow::Error) -> SharedString {
    format!("{error:#}").into()
}

pub(crate) fn format_time(timestamp_ms: i64) -> SharedString {
    let Ok(timestamp) = OffsetDateTime::from_unix_timestamp(timestamp_ms.div_euclid(1000)) else {
        return SharedString::default();
    };
    time_format::format_localized_timestamp(
        timestamp,
        OffsetDateTime::now_utc(),
        UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
        time_format::TimestampFormat::EnhancedAbsolute,
    )
    .into()
}

pub(crate) fn format_size(bytes: u64) -> String {
    const KILOBYTE: f64 = 1024.;
    let size = bytes as f64;
    if size < KILOBYTE {
        format!("{bytes} B")
    } else if size < KILOBYTE * KILOBYTE {
        format!("{:.1} KB", size / KILOBYTE)
    } else {
        format!("{:.1} MB", size / KILOBYTE / KILOBYTE)
    }
}

struct PutLabelModal {
    history: Entity<LocalHistory>,
    workspace: WeakEntity<Workspace>,
    editor: Entity<Editor>,
    is_name_missing: bool,
}

impl PutLabelModal {
    fn new(
        history: Entity<LocalHistory>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            history,
            workspace,
            editor: cx.new(|cx| Editor::single_line(window, cx)),
            is_name_missing: false,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let label = self.editor.read(cx).text(cx).trim().to_string();
        if label.is_empty() {
            self.is_name_missing = true;
            cx.notify();
            return;
        }
        let added = self
            .history
            .update(cx, |history, cx| history.put_label(label.clone(), cx));
        let workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            let added = added.await;
            workspace
                .update(cx, |workspace, cx| match added {
                    Ok(()) => show_message(
                        workspace,
                        format!("Label '{label}' added to Local History"),
                        cx,
                    ),
                    Err(error) => show_error(workspace, "Cannot put label", &error, cx),
                })
                .log_err();
        })
        .detach();
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for PutLabelModal {}
impl ModalView for PutLabelModal {}

impl Focusable for PutLabelModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for PutLabelModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("PutLabelModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(28.))
            .p_3()
            .gap_2()
            .child(Headline::new("Put Label").size(HeadlineSize::XSmall))
            .child(Label::new("Label name:").size(LabelSize::Small))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(self.editor.clone()),
            )
            .when(self.is_name_missing, |modal| {
                modal.child(
                    Label::new("Enter a label name")
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(
                        Button::new("confirm", "OK")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&menu::Confirm, window, cx)
                            })),
                    ),
            )
    }
}
