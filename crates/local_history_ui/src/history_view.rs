use crate::{
    format_size, format_time, message_of,
    selection_history::{block_history, block_of, lines_before},
    show_error, show_message,
};
use anyhow::{Context as _, Result};
use collections::{BTreeSet, HashMap, HashSet};
use editor::{Editor, SplittableEditor};
use git_ui_core::file_diff_view::{FileDiffView, build_buffer_diff};
use gpui::{
    AnyElement, App, AppContext as _, AsyncWindowContext, Bounds, ClickEvent, Context,
    DragMoveEvent, Empty, Entity, EntityId, EventEmitter, FocusHandle, Focusable, IntoElement,
    Pixels, PromptLevel, Render, ScrollStrategy, SharedString, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, canvas, px, relative, uniform_list,
};
use language::{Buffer, BufferEvent, Capability};
use local_history::{ContentId, HistoryEntry, LocalHistory, Recorded};
use project::{Project, ProjectItem, ProjectPath};
use std::{
    any::TypeId,
    ops::{Range, RangeInclusive},
    path::Path,
    sync::Arc,
};
use ui::{Icon, IconName, Label, LabelSize, SpinnerLabel, Tooltip, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    Item, Workspace,
    item::{ItemEvent, SaveOptions},
    searchable::SearchableItemHandle,
};

const STACKED_BELOW: Pixels = px(620.);
const MIN_LIST_WIDTH: Pixels = px(160.);
const MIN_STACKED_LIST_FRACTION: f32 = 0.24;
const MAX_LIST_FRACTION: f32 = 0.52;

/// The lines whose history is shown, and the text of the file when it was requested.
#[derive(Clone, Debug)]
pub(crate) struct SelectedLines {
    pub lines: RangeInclusive<usize>,
    pub text: Arc<str>,
}

/// The rows selected in the list, of which the active one was selected last.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Selection {
    active: usize,
    others: BTreeSet<usize>,
    anchor: usize,
}

impl Selection {
    fn select(&mut self, index: usize) {
        *self = Self {
            active: index,
            others: BTreeSet::new(),
            anchor: index,
        };
    }

    fn extend_to(&mut self, index: usize) {
        self.active = index;
        self.others = (self.anchor.min(index)..=self.anchor.max(index))
            .filter(|other| *other != index)
            .collect();
    }

    fn toggle(&mut self, index: usize) {
        if index == self.active {
            if let Some(other) = self.others.pop_last() {
                self.active = other;
            }
        } else if !self.others.remove(&index) {
            self.others.insert(self.active);
            self.active = index;
        }
        self.anchor = self.active;
    }

    /// Keeps the same entries selected in a new list.
    fn follow(&mut self, old: &[HistoryEntry], new: &[HistoryEntry]) {
        let position = |index: usize| {
            let entry = old.get(index)?;
            new.iter().position(|other| other == entry)
        };
        let last = new.len().saturating_sub(1);
        self.others = self
            .others
            .iter()
            .filter_map(|index| position(*index))
            .collect();
        self.active = position(self.active)
            .or_else(|| self.others.pop_last())
            .unwrap_or(self.active.min(last));
        self.others.remove(&self.active);
        self.anchor = position(self.anchor).unwrap_or(self.active);
    }

    fn rows(&self) -> BTreeSet<usize> {
        let mut rows = self.others.clone();
        rows.insert(self.active);
        rows
    }
}

/// The oldest and the newest of the selected revisions, if they are of one file.
pub(crate) fn revision_range<'a>(
    entries: &'a [HistoryEntry],
    selected: &BTreeSet<usize>,
) -> Option<(&'a HistoryEntry, &'a HistoryEntry)> {
    let revisions: Vec<_> = selected
        .iter()
        .filter_map(|index| entries.get(*index))
        .filter(|entry| !entry.is_label())
        .collect();
    let [newest, .., oldest] = revisions.as_slice() else {
        return None;
    };
    revisions
        .iter()
        .all(|entry| entry.path == newest.path)
        .then_some((*oldest, *newest))
}

/// The newest revision of each file before a label, which is its state at the label.
pub(crate) fn revisions_before<'a>(
    entries: &'a [HistoryEntry],
    label: &HistoryEntry,
) -> Vec<&'a HistoryEntry> {
    let mut paths = HashSet::default();
    entries
        .iter()
        .filter(|entry| !entry.is_label() && entry.timestamp_ms < label.timestamp_ms)
        .filter(|entry| paths.insert(entry.path.clone()))
        .collect()
}

enum State {
    Loading,
    Failed(SharedString),
    Loaded,
}

enum Detail {
    Loading,
    Message(SharedString),
    Diff {
        left: SharedString,
        right: SharedString,
        view: Entity<FileDiffView>,
    },
}

/// What a diff shows on its right side.
enum NewSide {
    Current,
    Revision(ContentId, SharedString),
    Text(Arc<str>, SharedString),
}

enum OldSide {
    Revision(ContentId),
    Text(Arc<str>),
}

/// A tab with the history of a file or folder, or of some lines of a file.
pub struct LocalHistoryView {
    pub(crate) history: Entity<LocalHistory>,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    root: Arc<Path>,
    path: ProjectPath,
    name: SharedString,
    selected_lines: Option<SelectedLines>,
    state: State,
    /// Newest first.
    entries: Vec<HistoryEntry>,
    /// The selected lines in each of the entries.
    blocks: Vec<Arc<str>>,
    deleted: HashSet<Arc<str>>,
    is_folder: bool,
    selection: Selection,
    detail: Detail,
    /// Every file that was shown, which keeps changes made here until they are saved or undone.
    buffers: HashMap<EntityId, (Entity<Buffer>, Subscription)>,
    focus_handle: FocusHandle,
    list_scroll: UniformListScrollHandle,
    list_fraction: f32,
    bounds: Bounds<Pixels>,
    is_loading: bool,
    /// There are entries that the list does not show yet.
    is_stale: bool,
    _recorded: Subscription,
    load_task: Task<()>,
    detail_task: Task<()>,
    restore_task: Task<()>,
}

pub enum LocalHistoryViewEvent {
    TitleChanged,
    Edited,
}

struct DraggedListEdge;

impl LocalHistoryView {
    pub(crate) fn new(
        history: Entity<LocalHistory>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        root: Arc<Path>,
        name: SharedString,
        path: ProjectPath,
        selected_lines: Option<SelectedLines>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let recorded = cx.subscribe(&history, Self::on_recorded);
        let mut this = Self {
            history,
            project,
            workspace,
            root,
            path,
            name,
            selected_lines,
            state: State::Loading,
            entries: Vec::new(),
            blocks: Vec::new(),
            deleted: HashSet::default(),
            is_folder: false,
            selection: Selection::default(),
            detail: Detail::Loading,
            buffers: HashMap::default(),
            focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            list_fraction: 0.28,
            bounds: Bounds::default(),
            is_loading: false,
            is_stale: false,
            _recorded: recorded,
            load_task: Task::ready(()),
            detail_task: Task::ready(()),
            restore_task: Task::ready(()),
        };
        this.reload(window, cx);
        this
    }

    pub(crate) fn shows(&self, path: &ProjectPath, lines: Option<&RangeInclusive<usize>>) -> bool {
        self.path == *path && self.selected_lines.as_ref().map(|selected| &selected.lines) == lines
    }

    /// Replaces the text that the lines belong to, for a tab that is shown again.
    pub(crate) fn set_selected_lines(&mut self, selected_lines: Option<SelectedLines>) {
        self.selected_lines = selected_lines;
    }

    fn on_recorded(
        &mut self,
        _: Entity<LocalHistory>,
        recorded: &Recorded,
        cx: &mut Context<Self>,
    ) {
        let path = self.path.path.as_unix_str();
        let is_shown = |recorded: &Arc<str>| {
            recorded
                .strip_prefix(path)
                .is_some_and(|rest| path.is_empty() || rest.is_empty() || rest.starts_with('/'))
        };
        if recorded.folder == self.root
            && (recorded.has_label || recorded.paths.iter().any(is_shown))
        {
            self.is_stale = true;
            // The list is read when the tab is drawn, so that a hidden one costs nothing.
            cx.notify();
        }
    }

    pub(crate) fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(false, window, cx);
        cx.notify();
    }

    /// `is_update` keeps the selected entries and the scroll position.
    fn load(&mut self, is_update: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_loading = true;
        self.is_stale = false;
        let store = self.history.read(cx).store().clone();
        // Flushing would record files earlier than their rate limit allows, which would cause the
        // next update.
        let flushed = (!is_update).then(|| self.history.read(cx).flush());
        let root = self.root.clone();
        let path: Arc<str> = self.path.path.as_unix_str().into();
        let mut selected_lines = self.selected_lines.clone();
        let fs = self.project.read(cx).fs().clone();
        let loaded = cx.background_spawn(async move {
            if let Some(flushed) = flushed {
                flushed.await;
            }
            let mut entries = store.list(&root, &path)?;
            let mut blocks = Vec::new();
            if let Some(selected) = &mut selected_lines {
                entries.retain(|entry| !entry.is_label());
                if is_update
                    && let Some(newest) = entries.first()
                    && let Some(content) = newest.content_id()
                {
                    let text = String::from_utf8(store.content(&root, content)?)?;
                    if let Some(lines) = lines_before(&text, &selected.text, &selected.lines) {
                        *selected = SelectedLines {
                            lines,
                            text: text.into(),
                        };
                    }
                }
                let lines = selected.lines.clone();
                let revisions = block_history(&selected.text, lines, entries, |entry| {
                    let content = entry.content_id().context("a label has no content")?;
                    Ok(String::from_utf8(store.content(&root, content)?)?)
                })?;
                (entries, blocks) = revisions
                    .into_iter()
                    .map(|revision| (revision.entry, Arc::<str>::from(revision.block)))
                    .unzip();
            }
            let paths: HashSet<_> = entries
                .iter()
                .filter(|entry| !entry.is_label())
                .map(|entry| entry.path.clone())
                .collect();
            let is_folder = path.is_empty() || paths.iter().any(|entry_path| *entry_path != path);
            let deleted: HashSet<_> = paths
                .into_iter()
                .filter(|path| !fs.path_exists(&root.join(path.as_ref())))
                .collect();
            anyhow::Ok((entries, blocks, deleted, is_folder, selected_lines))
        });
        self.load_task = cx.spawn_in(window, async move |this, cx| {
            let loaded = loaded.await;
            this.update_in(cx, |this, window, cx| {
                this.is_loading = false;
                let shown = is_update.then(|| this.shown_detail());
                match loaded {
                    Ok((entries, blocks, deleted, is_folder, selected_lines)) => {
                        this.state = State::Loaded;
                        if is_update {
                            this.keep_scroll_position(&entries);
                            this.selection.follow(&this.entries, &entries);
                            this.selected_lines = selected_lines;
                        } else {
                            this.selection
                                .select(this.selection.active.min(entries.len().saturating_sub(1)));
                        }
                        this.entries = entries;
                        this.blocks = blocks;
                        this.deleted = deleted;
                        this.is_folder = is_folder;
                    }
                    Err(error) => {
                        this.state = State::Failed(message_of(&error));
                        this.entries.clear();
                        this.blocks.clear();
                    }
                }
                if shown.is_none_or(|shown| shown != this.shown_detail()) {
                    this.show_detail(window, cx);
                }
                cx.notify();
            })
            .log_err();
        });
    }

    /// What the detail depends on, which would lose its scroll position if it was shown again.
    fn shown_detail(&self) -> impl PartialEq + use<> {
        let entries = self
            .selection
            .rows()
            .into_iter()
            .filter_map(|index| self.entries.get(index).cloned())
            .collect::<Vec<_>>();
        let is_deleted = self
            .active_entry()
            .is_some_and(|entry| self.deleted.contains(&entry.path));
        let blocks = self.selected_lines.as_ref().map(|selected| {
            (
                self.blocks.get(self.selection.active).cloned(),
                block_of(&selected.text, &selected.lines),
            )
        });
        (entries, is_deleted, self.is_folder, blocks)
    }

    /// Keeps the same rows in view if the list is not at its top.
    fn keep_scroll_position(&self, entries: &[HistoryEntry]) {
        let state = self.list_scroll.0.borrow();
        let offset = state.base_handle.offset();
        let Some(size) = state.last_item_size.filter(|_| offset.y < px(0.)) else {
            return;
        };
        let row_height = size.contents.height / self.entries.len().max(1) as f32;
        if row_height <= px(0.) {
            return;
        }
        let first_visible = (-offset.y / row_height) as usize;
        let Some(position) = self
            .entries
            .get(first_visible)
            .and_then(|entry| entries.iter().position(|other| other == entry))
        else {
            return;
        };
        let moved = row_height * (position as f32 - first_visible as f32);
        state
            .base_handle
            .set_offset(gpui::point(offset.x, offset.y - moved));
    }

    fn active_entry(&self) -> Option<&HistoryEntry> {
        self.entries.get(self.selection.active)
    }

    fn change_selection(
        &mut self,
        change: impl FnOnce(&mut Selection),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.selection.clone();
        change(&mut self.selection);
        if self.selection != previous {
            self.list_scroll
                .scroll_to_item(self.selection.active, ScrollStrategy::Nearest);
            self.show_detail(window, cx);
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.entries.len().saturating_sub(1);
        let next = (self.selection.active + 1).min(last);
        self.change_selection(|selection| selection.select(next), window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.selection.active.saturating_sub(1);
        self.change_selection(|selection| selection.select(previous), window, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.change_selection(|selection| selection.select(0), window, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.entries.len().saturating_sub(1);
        self.change_selection(|selection| selection.select(last), window, cx);
    }

    fn click(
        &mut self,
        index: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let is_extended = event.modifiers().shift;
        let is_toggled = event.modifiers().secondary(cx);
        // There is only one file whose lines could be compared, with the current ones.
        let is_single = self.selected_lines.is_some();
        self.change_selection(
            |selection| {
                if is_extended && !is_single {
                    selection.extend_to(index);
                } else if is_toggled && !is_single {
                    selection.toggle(index);
                } else {
                    selection.select(index);
                }
            },
            window,
            cx,
        );
    }

    fn show_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let revision_label = |entry: &HistoryEntry| -> SharedString {
            format!("{} · {}", format_time(entry.timestamp_ms), entry.label).into()
        };
        let Some(entry) = self.active_entry() else {
            self.show_text("Select a revision");
            return;
        };

        if let Some(selected) = &self.selected_lines {
            let block = self
                .blocks
                .get(self.selection.active)
                .cloned()
                .unwrap_or_default();
            let left = revision_label(entry);
            let path = entry.path.clone();
            let current = block_of(&selected.text, &selected.lines).into();
            self.show_diff(
                path,
                OldSide::Text(block),
                left,
                NewSide::Text(current, "Current".into()),
                window,
                cx,
            );
            return;
        }

        if !self.selection.others.is_empty() {
            let Some((older, newer)) = revision_range(&self.entries, &self.selection.rows()) else {
                self.show_text("Select revisions of one file to compare them");
                return;
            };
            let (Some(old_content), Some(new_content)) = (older.content_id(), newer.content_id())
            else {
                return;
            };
            let left = revision_label(older);
            let right = revision_label(newer);
            self.show_diff(
                newer.path.clone(),
                OldSide::Revision(old_content),
                left,
                NewSide::Revision(new_content, right),
                window,
                cx,
            );
            return;
        }

        let revision = if entry.is_label() {
            let before = revisions_before(&self.entries, entry);
            match before.as_slice() {
                [revision] if !self.is_folder => *revision,
                _ => {
                    let count = match before.len() {
                        0 => String::new(),
                        1 => " · 1 file recorded before it".to_string(),
                        count => format!(" · {count} files recorded before it"),
                    };
                    self.show_text(format!("Label '{}'{count}", entry.label));
                    return;
                }
            }
        } else {
            entry
        };
        let Some(content) = revision.content_id() else {
            return;
        };
        let left = revision_label(revision);
        let path = revision.path.clone();
        let new_side = if self.deleted.contains(&path) {
            NewSide::Text(Arc::default(), "Deleted".into())
        } else {
            NewSide::Current
        };
        self.show_diff(path, OldSide::Revision(content), left, new_side, window, cx);
    }

    fn show_text(&mut self, text: impl Into<SharedString>) {
        self.detail_task = Task::ready(());
        self.detail = Detail::Message(text.into());
    }

    fn show_diff(
        &mut self,
        path: Arc<str>,
        old_side: OldSide,
        left: SharedString,
        new_side: NewSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.detail = Detail::Loading;
        self.detail_task = cx.spawn_in(window, async move |this, cx| {
            let shown = Self::load_diff(this.clone(), path, old_side, left, new_side, cx).await;
            if let Err(error) = shown {
                this.update(cx, |this, cx| {
                    this.detail = Detail::Message(message_of(&error));
                    cx.notify();
                })
                .log_err();
            }
        });
    }

    async fn load_diff(
        this: WeakEntity<Self>,
        path: Arc<str>,
        old_side: OldSide,
        left: SharedString,
        new_side: NewSide,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let (project, workspace, store, root, worktree_id) = this.read_with(cx, |this, cx| {
            (
                this.project.clone(),
                this.workspace.clone(),
                this.history.read(cx).store().clone(),
                this.root.clone(),
                this.path.worktree_id,
            )
        })?;
        let content = |id: ContentId, cx: &mut AsyncWindowContext| {
            let store = store.clone();
            let root = root.clone();
            cx.background_spawn(async move {
                anyhow::Ok(Arc::<str>::from(String::from_utf8(
                    store.content(&root, id)?,
                )?))
            })
        };

        let old_text = match old_side {
            OldSide::Revision(id) => content(id, cx).await?,
            OldSide::Text(text) => text,
        };
        let languages = project.read_with(cx, |project, _| project.languages().clone());
        // Files of an unknown type are shown as plain text.
        let language = languages
            .load_language_for_file_path(&root.join(path.as_ref()))
            .await
            .ok();
        let read_only_buffer = |text: Arc<str>, cx: &mut AsyncWindowContext| {
            cx.new(|cx| {
                let mut buffer = Buffer::local(text.trim_start_matches('\u{feff}'), cx);
                buffer.set_language_registry(languages.clone());
                buffer.set_language(language.clone(), cx);
                buffer.set_capability(Capability::ReadOnly, cx);
                buffer
            })
        };

        let old_buffer = read_only_buffer(old_text, cx);
        let (new_buffer, right) = match new_side {
            NewSide::Current => {
                let path = ProjectPath {
                    worktree_id,
                    path: RelPath::from_unix_str(path.as_ref())?.into_arc(),
                };
                let buffer = project
                    .update(cx, |project, cx| project.open_buffer(path, cx))
                    .await?;
                this.update(cx, |this, cx| this.keep_buffer(&buffer, cx))?;
                (buffer, "Current".into())
            }
            NewSide::Revision(id, label) => {
                let text = content(id, cx).await?;
                (read_only_buffer(text, cx), label)
            }
            NewSide::Text(text, label) => (read_only_buffer(text, cx), label),
        };
        let diff = build_buffer_diff(&old_buffer, &new_buffer, cx).await?;
        let workspace = workspace.upgrade().context("the window was closed")?;
        this.update_in(cx, |this, window, cx| {
            let view = cx.new(|cx| {
                FileDiffView::new(old_buffer, new_buffer, diff, project, workspace, window, cx)
            });
            this.detail = Detail::Diff { left, right, view };
            cx.notify();
        })
    }

    fn keep_buffer(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        self.buffers.entry(buffer.entity_id()).or_insert_with(|| {
            let subscription = cx.subscribe(buffer, |_, _, event, cx| match event {
                BufferEvent::DirtyChanged | BufferEvent::Saved => {
                    cx.emit(LocalHistoryViewEvent::TitleChanged)
                }
                BufferEvent::Edited { .. } => cx.emit(LocalHistoryViewEvent::Edited),
                _ => {}
            });
            (buffer.clone(), subscription)
        });
    }

    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.active_entry().cloned() else {
            return;
        };
        if !self.selection.others.is_empty() {
            return;
        }
        if !entry.is_label() {
            let question = format!(
                "Revert {} to the revision from {} ({})?",
                file_name(&entry.path),
                format_time(entry.timestamp_ms),
                entry.label
            );
            self.restore(vec![entry], question, window, cx);
            return;
        }

        let recorded = revisions_before(&self.entries, &entry);
        if !self.is_folder && recorded.iter().any(|revision| revision.is_deletion()) {
            let message = format!("{} did not exist at label '{}'", self.name, entry.label);
            self.notify_user(message, cx);
            return;
        }
        let revisions: Vec<_> = recorded
            .into_iter()
            .filter(|revision| !revision.is_deletion())
            .cloned()
            .collect();
        let question = match (revisions.len(), self.is_folder) {
            (0, _) => {
                self.notify_user("Nothing recorded before this label".to_string(), cx);
                return;
            }
            (_, false) => format!("Revert {} to label '{}'?", self.name, entry.label),
            (1, true) => format!(
                "Revert 1 file under {} to label '{}'?",
                self.name, entry.label
            ),
            (count, true) => format!(
                "Revert {count} files under {} to label '{}'?",
                self.name, entry.label
            ),
        };
        self.restore(revisions, question, window, cx);
    }

    fn notify_user(&self, message: String, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| show_message(workspace, message, cx))
            .log_err();
    }

    fn restore(
        &mut self,
        revisions: Vec<HistoryEntry>,
        question: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            None,
            &["Revert", "Cancel"],
            cx,
        );
        // The list may change while the question is open, but a file that appears meanwhile must
        // not be overwritten.
        let deleted = self.deleted.clone();
        self.restore_task = cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let result = Self::restore_all(&this, &revisions, &deleted, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.workspace
                    .update(cx, |workspace, cx| match (&result, revisions.as_slice()) {
                        (Err(error), _) => {
                            show_error(workspace, "Cannot revert from Local History", error, cx)
                        }
                        (Ok(()), [revision]) => show_message(
                            workspace,
                            format!("{} reverted", file_name(&revision.path)),
                            cx,
                        ),
                        (Ok(()), _) => show_message(
                            workspace,
                            format!("{} files reverted", revisions.len()),
                            cx,
                        ),
                    })
                    .log_err();
                this.reload(window, cx);
            })
            .log_err();
        });
    }

    async fn restore_all(
        this: &WeakEntity<Self>,
        revisions: &[HistoryEntry],
        deleted: &HashSet<Arc<str>>,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        for revision in revisions {
            let content = revision.content_id().context("a label has no content")?;
            let restored = this.update(cx, |this, cx| {
                let deleted = deleted.contains(&revision.path);
                let project = this.project.clone();
                let root = this.root.clone();
                this.history.update(cx, |history, cx| {
                    history.restore(&project, root, revision.path.clone(), content, deleted, cx)
                })
            })?;
            restored
                .await
                .with_context(|| format!("restoring {}", revision.path))?;
        }
        Ok(())
    }

    fn dirty_buffers(&self, cx: &App) -> Vec<Entity<Buffer>> {
        self.buffers
            .values()
            .map(|(buffer, _)| buffer.clone())
            .filter(|buffer| buffer.read(cx).is_dirty())
            .collect()
    }

    fn is_stacked(&self) -> bool {
        let width = self.bounds.size.width;
        width > px(0.) && width < STACKED_BELOW
    }

    fn resize_list(
        &mut self,
        event: &DragMoveEvent<DraggedListEdge>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = event.bounds;
        let position = event.event.position;
        let (offset, length, min) = if self.is_stacked() {
            (
                position.y - bounds.top(),
                bounds.size.height,
                MIN_STACKED_LIST_FRACTION,
            )
        } else {
            (position.x - bounds.left(), bounds.size.width, 0.)
        };
        if length > px(0.) {
            self.list_fraction = (offset / length).clamp(min, MAX_LIST_FRACTION);
            cx.notify();
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let colors = cx.theme().colors().clone();
        let selected = self.selection.rows();
        range
            .filter_map(|index| {
                let entry = self.entries.get(index)?;
                let is_label = entry.is_label();
                let path = (self.is_folder && !is_label).then(|| SharedString::from(&entry.path));
                let is_deleted = self.deleted.contains(&entry.path);
                let mut meta = format_time(entry.timestamp_ms).to_string();
                if !is_label && self.selected_lines.is_none() {
                    meta.push_str(&format!(" · {}", format_size(entry.size)));
                }
                Some(
                    v_flex()
                        .id(("local-history-revision", index))
                        .w_full()
                        .h(self.row_height())
                        .px_3()
                        .gap_0p5()
                        .justify_center()
                        .overflow_hidden()
                        .cursor_pointer()
                        .map(|row| {
                            if selected.contains(&index) {
                                row.bg(colors.element_selected)
                            } else {
                                row.hover(|row| row.bg(colors.element_hover))
                            }
                        })
                        .child(
                            h_flex()
                                .gap_1p5()
                                .when(is_label, |row| {
                                    row.child(
                                        Icon::new(IconName::Bookmark)
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                })
                                .child(Label::new(SharedString::from(&entry.label)).truncate()),
                        )
                        .when_some(path, |row, path| {
                            row.child(
                                Label::new(path.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate_start()
                                    .when(is_deleted, |label| label.strikethrough()),
                            )
                            .tooltip(Tooltip::text(path))
                        })
                        .child(
                            Label::new(meta)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                        .on_click(cx.listener(move |this, event, window, cx| {
                            this.click(index, event, window, cx);
                        }))
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn row_height(&self) -> Pixels {
        if self.is_folder { px(56.) } else { px(44.) }
    }

    fn title(&self) -> SharedString {
        match &self.selected_lines {
            Some(selected) => format!(
                "Local History: {}:{}-{}",
                self.name,
                selected.lines.start() + 1,
                selected.lines.end() + 1
            )
            .into(),
            None => "Local History".into(),
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_restore = self
            .active_entry()
            .is_some_and(|entry| !entry.is_label() && self.deleted.contains(&entry.path));
        let empty_message = if self.selected_lines.is_some() {
            "No local history for these lines yet"
        } else if self.is_folder {
            "No local history for this folder yet"
        } else {
            "No local history for this path yet"
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h(px(32.))
                    .pl_3()
                    .pr_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(self.title())
                                .weight(gpui::FontWeight::SEMIBOLD)
                                .truncate(),
                        ),
                    )
                    .when(self.selected_lines.is_none(), |header| {
                        header.child(
                            Button::new("revert", if is_restore { "Restore" } else { "Revert" })
                                .label_size(LabelSize::Small)
                                .style(ButtonStyle::Outlined)
                                .disabled(
                                    self.active_entry().is_none()
                                        || !self.selection.others.is_empty(),
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.revert(window, cx)),
                                ),
                        )
                    }),
            )
            .child(match &self.state {
                State::Loading => centered(SpinnerLabel::new()).into_any_element(),
                State::Failed(message) => render_message(message.clone()),
                State::Loaded if self.entries.is_empty() => render_message(empty_message.into()),
                State::Loaded => uniform_list(
                    "local-history-revisions",
                    self.entries.len(),
                    cx.processor(Self::render_rows),
                )
                .flex_1()
                .track_scroll(&self.list_scroll)
                .into_any_element(),
            })
    }

    fn render_detail(&self, cx: &App) -> AnyElement {
        match &self.detail {
            Detail::Loading => centered(SpinnerLabel::new()).into_any_element(),
            Detail::Message(message) => render_message(message.clone()),
            Detail::Diff { left, right, view } => {
                let side = |label: &SharedString| {
                    div().flex_1().min_w_0().px_3().child(
                        Label::new(label.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                };
                v_flex()
                    .size_full()
                    .child(
                        h_flex()
                            .flex_none()
                            .h(px(32.))
                            .border_b_1()
                            .border_color(cx.theme().colors().border)
                            .child(side(left))
                            .child(side(right)),
                    )
                    .child(div().flex_1().min_h_0().child(view.clone()))
                    .into_any_element()
            }
        }
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn centered(child: impl IntoElement) -> Div {
    h_flex().w_full().p_4().justify_center().child(child)
}

fn render_message(message: SharedString) -> AnyElement {
    centered(
        div()
            .text_center()
            .child(Label::new(message).color(Color::Muted)),
    )
    .into_any_element()
}

impl EventEmitter<LocalHistoryViewEvent> for LocalHistoryView {}

impl Focusable for LocalHistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LocalHistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_stale && !self.is_loading {
            self.load(true, window, cx);
        }
        let is_stacked = self.is_stacked();
        let border = cx.theme().colors().border;
        let this = cx.weak_entity();
        let handle = div()
            .id("local-history-list-edge")
            .flex_none()
            .bg(border)
            .map(|handle| {
                if is_stacked {
                    handle.w_full().h(px(1.)).cursor_row_resize()
                } else {
                    handle.h_full().w(px(1.)).cursor_col_resize()
                }
            })
            .child(
                // Wider than the line, so that it can be hit.
                div()
                    .id("local-history-list-edge-target")
                    .relative()
                    .map(|target| {
                        if is_stacked {
                            target.top(px(-3.)).w_full().h(px(7.)).cursor_row_resize()
                        } else {
                            target.left(px(-3.)).h_full().w(px(7.)).cursor_col_resize()
                        }
                    })
                    .on_drag(DraggedListEdge, |_, _, _, cx| cx.new(|_| Empty)),
            );
        div()
            .key_context("LocalHistory menu")
            .size_full()
            .relative()
            .bg(cx.theme().colors().editor_background)
            .on_drag_move(cx.listener(Self::resize_list))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        this.update(cx, |this, cx| {
                            let was_stacked = this.is_stacked();
                            this.bounds = bounds;
                            if this.is_stacked() != was_stacked {
                                cx.notify();
                            }
                        })
                        .log_err();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .size_full()
                    .flex()
                    .when(is_stacked, |container| container.flex_col())
                    .child(
                        div()
                            .track_focus(&self.focus_handle)
                            .on_action(cx.listener(Self::select_next))
                            .on_action(cx.listener(Self::select_previous))
                            .on_action(cx.listener(Self::select_first))
                            .on_action(cx.listener(Self::select_last))
                            .flex_none()
                            .overflow_hidden()
                            .map(|list| {
                                if is_stacked {
                                    list.w_full().h(relative(
                                        self.list_fraction.max(MIN_STACKED_LIST_FRACTION),
                                    ))
                                } else {
                                    list.h_full()
                                        .w(relative(self.list_fraction))
                                        .min_w(MIN_LIST_WIDTH)
                                }
                            })
                            .child(self.render_list(cx)),
                    )
                    .child(handle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(self.render_detail(cx)),
                    ),
            )
    }
}

impl Item for LocalHistoryView {
    type Event = LocalHistoryViewEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::HistoryRerun).color(Color::Muted))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        match &self.selected_lines {
            Some(_) => self.title(),
            None => format!("Local History: {}", self.name).into(),
        }
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        let path = self.root.join(self.path.path.as_std_path());
        Some(path.to_string_lossy().into_owned().into())
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            LocalHistoryViewEvent::TitleChanged => f(ItemEvent::UpdateTab),
            LocalHistoryViewEvent::Edited => {
                f(ItemEvent::Edit);
                f(ItemEvent::UpdateTab);
            }
        }
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<gpui::AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            return Some(self_handle.clone().into());
        }
        let Detail::Diff { view, .. } = &self.detail else {
            return None;
        };
        if type_id == TypeId::of::<Editor>() || type_id == TypeId::of::<SplittableEditor>() {
            view.read(cx).act_as_type(type_id, view, cx)
        } else {
            None
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, cx: &App) -> Option<Box<dyn SearchableItemHandle>> {
        match &self.detail {
            Detail::Diff { view, .. } => view.read(cx).as_searchable(view, cx),
            _ => None,
        }
    }

    fn for_each_project_item(&self, cx: &App, f: &mut dyn FnMut(EntityId, &dyn ProjectItem)) {
        for (buffer, _) in self.buffers.values() {
            f(buffer.entity_id(), buffer.read(cx));
        }
    }

    fn active_project_path(&self, _: &App) -> Option<ProjectPath> {
        Some(self.path.clone())
    }

    fn is_dirty(&self, cx: &App) -> bool {
        !self.dirty_buffers(cx).is_empty()
    }

    fn has_conflict(&self, cx: &App) -> bool {
        self.buffers
            .values()
            .any(|(buffer, _)| buffer.read(cx).has_conflict())
    }

    fn can_save(&self, _: &App) -> bool {
        self.selected_lines.is_none()
    }

    fn save(
        &mut self,
        _: SaveOptions,
        project: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let buffers = self.dirty_buffers(cx).into_iter().collect();
        project.update(cx, |project, cx| project.save_buffers(buffers, cx))
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let buffers = self.dirty_buffers(cx).into_iter().collect();
        let reloaded = project.update(cx, |project, cx| project.reload_buffers(buffers, true, cx));
        cx.spawn(async move |_, _| reloaded.await.map(|_| ()))
    }
}

#[cfg(test)]
#[path = "history_view_tests.rs"]
mod tests;
