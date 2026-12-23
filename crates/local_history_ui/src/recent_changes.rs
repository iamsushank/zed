use crate::{format_time, open_history, show_error};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Task, WeakEntity, Window,
};
use local_history::{HistoryEntry, LocalHistory};
use picker::{Picker, PickerDelegate};
use project::ProjectPath;
use std::{path::Path, sync::Arc};
use ui::{Icon, IconName, Label, LabelSize, ListItem, ListItemSpacing, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{ModalView, Workspace};

const MAX_ROWS: usize = 40;
/// A label is put into every folder of a project at nearly the same time.
const SAME_LABEL_MS: i64 = 2_000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecentChange {
    pub root: Arc<Path>,
    pub entry: HistoryEntry,
}

/// The newest changes first, with consecutive ones that have the same file and label only once.
pub(crate) fn recent_changes(mut changes: Vec<RecentChange>, limit: usize) -> Vec<RecentChange> {
    changes.sort_by_key(|change| std::cmp::Reverse(change.entry.timestamp_ms));
    let mut recent: Vec<RecentChange> = Vec::new();
    for change in changes {
        if recent.len() >= limit {
            break;
        }
        let entry = &change.entry;
        let is_repeated = if entry.is_label() {
            recent
                .iter()
                .rev()
                .take_while(|other| other.entry.timestamp_ms - entry.timestamp_ms <= SAME_LABEL_MS)
                .any(|other| {
                    other.entry.is_label()
                        && other.root != change.root
                        && other.entry.label == entry.label
                })
        } else {
            recent.last().is_some_and(|other| {
                !other.entry.is_label()
                    && other.root == change.root
                    && other.entry.path == entry.path
                    && other.entry.label == entry.label
            })
        };
        if !is_repeated {
            recent.push(change);
        }
    }
    recent
}

pub(crate) fn recent_change_label(change: &RecentChange, include_root: bool) -> String {
    let entry = &change.entry;
    if entry.is_label() {
        return entry.label.to_string();
    }
    let root = change
        .root
        .file_name()
        .filter(|_| include_root)
        .map(|name| format!("{}/", name.to_string_lossy()))
        .unwrap_or_default();
    format!("{root}{} — {}", entry.path, entry.label)
}

pub(crate) fn toggle(
    workspace: &mut Workspace,
    history: Entity<LocalHistory>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if workspace.active_modal::<RecentChanges>(cx).is_some() {
        workspace.hide_modal(window, cx);
        return;
    }
    let (store, folders, flushed) = history.read_with(cx, |history, cx| {
        (
            history.store().clone(),
            history.folders(cx),
            history.flush(),
        )
    });
    let changes = cx.background_spawn({
        let folders = folders.clone();
        async move {
            flushed.await;
            let mut changes = Vec::new();
            for root in folders {
                changes.extend(
                    store
                        .list(&root, "")?
                        .into_iter()
                        .map(|entry| RecentChange {
                            root: root.clone(),
                            entry,
                        }),
                );
            }
            anyhow::Ok(recent_changes(changes, MAX_ROWS))
        }
    });
    cx.spawn_in(window, async move |this, cx| {
        let changes = changes.await;
        this.update_in(cx, |workspace, window, cx| {
            let changes = match changes {
                Ok(changes) => changes,
                Err(error) => {
                    show_error(workspace, "Cannot read Local History", &error, cx);
                    return;
                }
            };
            let workspace_handle = cx.weak_entity();
            workspace.toggle_modal(window, cx, |window, cx| {
                RecentChanges::new(workspace_handle, changes, folders.len() > 1, window, cx)
            });
        })
        .log_err();
    })
    .detach();
}

pub(crate) struct RecentChanges {
    pub(crate) picker: Entity<Picker<RecentChangesDelegate>>,
}

impl RecentChanges {
    fn new(
        workspace: WeakEntity<Workspace>,
        changes: Vec<RecentChange>,
        include_root: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rows: Vec<_> = changes
            .into_iter()
            .map(|change| Row {
                label: recent_change_label(&change, include_root).into(),
                time: format_time(change.entry.timestamp_ms),
                change,
            })
            .collect();
        let delegate = RecentChangesDelegate {
            recent_changes: cx.weak_entity(),
            workspace,
            matches: (0..rows.len()).collect(),
            rows,
            selected_index: 0,
        };
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        Self { picker }
    }
}

impl ModalView for RecentChanges {}
impl EventEmitter<DismissEvent> for RecentChanges {}

impl Focusable for RecentChanges {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for RecentChanges {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("RecentChanges")
            .w(rems(40.))
            .child(self.picker.clone())
    }
}

struct Row {
    change: RecentChange,
    label: SharedString,
    time: SharedString,
}

pub(crate) struct RecentChangesDelegate {
    recent_changes: WeakEntity<RecentChanges>,
    workspace: WeakEntity<Workspace>,
    rows: Vec<Row>,
    matches: Vec<usize>,
    selected_index: usize,
}

impl PickerDelegate for RecentChangesDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "recent changes"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.selected_index = index;
        cx.notify();
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Recent Changes".into()
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<SharedString> {
        Some(if self.rows.is_empty() {
            "Local History has no entries yet".into()
        } else {
            "No recent changes".into()
        })
    }

    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.trim().to_lowercase();
        self.matches = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.label.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect();
        self.selected_index = 0;
        cx.notify();
        Task::ready(())
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(row) = self
            .matches
            .get(self.selected_index)
            .and_then(|index| self.rows.get(*index))
        else {
            return;
        };
        let change = row.change.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                let worktree = workspace
                    .project()
                    .read(cx)
                    .visible_worktrees(cx)
                    .find(|worktree| worktree.read(cx).abs_path() == change.root);
                // The history of the whole folder has its labels.
                let path = if change.entry.is_label() {
                    RelPath::empty().into_arc()
                } else {
                    match RelPath::from_unix_str(change.entry.path.as_ref()) {
                        Ok(path) => path.into_arc(),
                        Err(error) => {
                            show_error(workspace, "Cannot read Local History", &error, cx);
                            return;
                        }
                    }
                };
                if let Some(worktree) = worktree {
                    let worktree_id = worktree.read(cx).id();
                    open_history(workspace, ProjectPath { worktree_id, path }, window, cx);
                }
            })
            .log_err();
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.recent_changes
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let row = self.rows.get(*self.matches.get(index)?)?;
        let icon = if row.change.entry.is_label() {
            IconName::Bookmark
        } else {
            IconName::HistoryRerun
        };
        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            Label::new(row.time.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(Label::new(row.label.clone()).truncate()),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use local_history::{EntryKind, LABEL_SAVED};

    fn change(root: &str, path: &str, timestamp_ms: i64, label: Option<&str>) -> RecentChange {
        RecentChange {
            root: Path::new(root).into(),
            entry: HistoryEntry {
                kind: if label.is_some() {
                    EntryKind::Label
                } else {
                    EntryKind::Revision(local_history::ContentId::of(b"x"))
                },
                path: path.into(),
                label: label.unwrap_or(LABEL_SAVED).into(),
                timestamp_ms,
                size: 1,
            },
        }
    }

    fn times(changes: &[RecentChange]) -> Vec<i64> {
        changes
            .iter()
            .map(|change| change.entry.timestamp_ms)
            .collect()
    }

    #[test]
    fn lists_newest_first_and_collapses_runs_of_saves() {
        let changes = vec![
            change("/p", "a.ts", 1, None),
            change("/p", "a.ts", 3, None),
            change("/p", "a.ts", 2, None),
            change("/p", "", 4, Some("Before Git checkout")),
            change("/p", "b.ts", 5, None),
        ];
        assert_eq!(times(&recent_changes(changes.clone(), MAX_ROWS)), [5, 4, 3]);
        assert_eq!(times(&recent_changes(changes, 2)), [5, 4]);
    }

    #[test]
    fn shows_a_label_of_several_folders_once() {
        let changes = vec![
            change("/p", "", 1, Some("Release")),
            change("/q", "", 3, Some("Release")),
            change("/q", "", 5_000, Some("Release")),
            change("/q", "", 5_001, Some("Release")),
        ];
        assert_eq!(times(&recent_changes(changes, MAX_ROWS)), [5_001, 5_000, 3]);
    }

    #[test]
    fn labels_revisions_by_path() {
        let revision = change("/p", "src/a.ts", 1, None);
        assert_eq!(recent_change_label(&revision, false), "src/a.ts — Saved");
        assert_eq!(recent_change_label(&revision, true), "p/src/a.ts — Saved");
        let label = change("/p", "", 1, Some("Release"));
        assert_eq!(recent_change_label(&label, true), "Release");
    }
}
