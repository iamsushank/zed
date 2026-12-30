use std::{ops::Range, path::PathBuf, pin::pin, time::Duration};

use anyhow::Result;
use buffer_diff::DiffHunkStatusKind;
use editor::{
    Editor, EditorEvent, HighlightKey, MultiBuffer, RowHighlightOptions, ScrollbarChangeMarker,
};
use futures::{FutureExt as _, select_biased};
use git::repository::RepoPath;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, HighlightStyle,
    Hsla, IntoElement, KeyContext, Render, SharedString, Subscription, Task, WeakEntity, Window,
    point, px,
};
use language::{Buffer, BufferEvent, Capability, Point};
use menu::Cancel;
use project::{Project, ProjectPath};
use theme::ActiveTheme as _;
use ui::{ContextMenu, Divider, IconButton, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Item, ItemHandle, ItemNavHistory, SaveIntent, Workspace,
    item::{ItemEvent, SaveOptions},
    searchable::SearchableItemHandle,
};

use crate::{
    NextDifference, PreviousDifference,
    connector_band::{ConnectorBand, render_connector_bands},
    diff_model::{
        ComputedDiff, DEFAULT_CONTEXT_LINES, DiffHunkInfo, DiffHunkKind, DiffViewMode,
        HighlightMode, IgnoreWhitespace, UnifiedLine, build_unified_lines, compute_diff,
        line_count, map_scroll_row, step_hunk_index, visible_ranges_for_hunks,
    },
};

const RECOMPUTE_DEBOUNCE: Duration = Duration::from_millis(250);
const BAND_WIDTH: f32 = 30.0;

struct AddedRowHighlight;
struct DeletedRowHighlight;
struct ModifiedRowHighlight;

#[derive(Clone)]
pub struct DiffRequest {
    pub title: SharedString,
    pub repo_path: Option<RepoPath>,
    pub left_label: SharedString,
    pub right_label: SharedString,
    pub left_text: String,
    pub right_buffer: Entity<Buffer>,
    pub is_right_editable: bool,
    /// Where the left text comes from, when that is not the file shown on the right.
    pub left_path: Option<PathBuf>,
}

impl DiffRequest {
    pub fn from_texts(
        title: impl Into<SharedString>,
        repo_path: Option<RepoPath>,
        left_label: impl Into<SharedString>,
        right_label: impl Into<SharedString>,
        left_text: String,
        right_text: String,
        cx: &mut App,
    ) -> Self {
        let right_buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(right_text, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        Self {
            title: title.into(),
            repo_path,
            left_label: left_label.into(),
            right_label: right_label.into(),
            left_text,
            right_buffer,
            is_right_editable: false,
            left_path: None,
        }
    }
}

pub struct SideBySideDiffView {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    chain: Vec<DiffRequest>,
    current_index: usize,
    left_buffer: Entity<Buffer>,
    left_multibuffer: Entity<MultiBuffer>,
    left_editor: Entity<Editor>,
    right_buffer: Entity<Buffer>,
    right_multibuffer: Entity<MultiBuffer>,
    right_editor: Entity<Editor>,
    view_mode: DiffViewMode,
    ignore_whitespace: IgnoreWhitespace,
    highlight_mode: HighlightMode,
    collapse_unchanged: bool,
    computed: ComputedDiff,
    unified_lines: Vec<UnifiedLine>,
    active_hunk: Option<usize>,
    syncing_scroll: bool,
    pending_scroll_sync: Option<(bool, gpui::Point<f64>)>,
    left_changes_tx: watch::Sender<()>,
    _recompute_task: Task<()>,
    _editor_subscriptions: Vec<Subscription>,
    _buffer_subscription: Subscription,
    whitespace_menu: PopoverMenuHandle<ContextMenu>,
    highlight_menu: PopoverMenuHandle<ContextMenu>,
    files_menu: PopoverMenuHandle<ContextMenu>,
}

impl SideBySideDiffView {
    pub fn open_chain(
        chain: Vec<DiffRequest>,
        initial_index: usize,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<Entity<Self>> {
        if chain.is_empty() {
            return None;
        }
        let clamped_index = initial_index.min(chain.len() - 1);
        let project = workspace.project().clone();
        let workspace_weak = workspace.weak_handle();
        let view =
            cx.new(|cx| Self::new(chain, clamped_index, project, workspace_weak, window, cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        Some(view)
    }

    pub fn new(
        chain: Vec<DiffRequest>,
        initial_index: usize,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let request = &chain[initial_index.min(chain.len() - 1)];
        let left_text = normalize_lf(&request.left_text);
        let right_buffer = request.right_buffer.clone();
        let right_text = right_buffer.read(cx).text();

        let left_buffer = Self::new_left_buffer(request, left_text.clone(), &project, cx);

        let computed = compute_diff(&left_text, &right_text, IgnoreWhitespace::None, true);
        let unified_lines = build_unified_lines(
            &left_text,
            &right_text,
            &computed,
            false,
            DEFAULT_CONTEXT_LINES,
        );

        let left_multibuffer = cx.new(|cx| {
            let mut mb = MultiBuffer::without_headers(Capability::ReadOnly);
            mb.set_excerpts_for_buffer(
                left_buffer.clone(),
                vec![Point::zero()..left_buffer.read(cx).max_point()],
                0,
                cx,
            );
            mb
        });
        let right_cap = if request.is_right_editable {
            Capability::ReadWrite
        } else {
            Capability::ReadOnly
        };
        let right_multibuffer = cx.new(|cx| {
            let mut mb = MultiBuffer::without_headers(right_cap);
            mb.set_excerpts_for_buffer(
                right_buffer.clone(),
                vec![Point::zero()..right_buffer.read(cx).max_point()],
                0,
                cx,
            );
            mb
        });

        let left_editor = cx.new(|cx| {
            let mut editor = Editor::for_multibuffer(
                left_multibuffer.clone(),
                Some(project.clone()),
                window,
                cx,
            );
            editor.set_read_only(true);
            editor.disable_runnables();
            editor.set_show_runnables(false, cx);
            editor.set_should_serialize(false, cx);
            editor
        });
        let right_editor = cx.new(|cx| {
            let mut editor = Editor::for_multibuffer(
                right_multibuffer.clone(),
                Some(project.clone()),
                window,
                cx,
            );
            editor.set_read_only(!request.is_right_editable);
            if !request.is_right_editable {
                editor.disable_runnables();
                editor.set_show_runnables(false, cx);
            }
            editor.set_should_serialize(false, cx);
            editor
        });

        let (left_changes_tx, mut left_changes_rx) = watch::channel(());
        let buffer_subscription = Self::subscribe_right_buffer(&right_buffer, cx);
        let editor_subscriptions = Self::subscribe_scroll_sync(&left_editor, &right_editor, cx);

        let recompute_task = cx.spawn_in(window, async move |this, cx| {
            while left_changes_rx.recv().await.is_ok() {
                loop {
                    let mut timer = cx.background_executor().timer(RECOMPUTE_DEBOUNCE).fuse();
                    let mut recv = pin!(left_changes_rx.recv().fuse());
                    select_biased! {
                        _ = timer => break,
                        _ = recv => continue,
                    }
                }
                let ok = this
                    .update_in(cx, |this, window, cx| {
                        this.schedule_recompute(window, cx);
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        });

        let mut this = Self {
            focus_handle,
            workspace,
            project,
            chain,
            current_index: initial_index,
            left_buffer,
            left_multibuffer,
            left_editor,
            right_buffer,
            right_multibuffer,
            right_editor,
            view_mode: DiffViewMode::SideBySide,
            ignore_whitespace: IgnoreWhitespace::None,
            highlight_mode: HighlightMode::Words,
            collapse_unchanged: false,
            computed,
            unified_lines,
            active_hunk: None,
            syncing_scroll: false,
            pending_scroll_sync: None,
            left_changes_tx,
            _recompute_task: recompute_task,
            _editor_subscriptions: editor_subscriptions,
            _buffer_subscription: buffer_subscription,
            whitespace_menu: PopoverMenuHandle::default(),
            highlight_menu: PopoverMenuHandle::default(),
            files_menu: PopoverMenuHandle::default(),
        };
        this.apply_highlights(cx);
        if !this.computed.hunks.is_empty() {
            this.active_hunk = Some(0);
        }
        this
    }

    fn new_left_buffer(
        request: &DiffRequest,
        text: String,
        project: &Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Entity<Buffer> {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(text, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let right_buffer = request.right_buffer.read(cx);
        let right_language = right_buffer.language().cloned();
        let repo_path = request
            .repo_path
            .as_ref()
            .map(|repo_path| repo_path.as_std_path().to_path_buf());
        let right_path = repo_path.or_else(|| {
            right_buffer
                .file()
                .map(|file| file.path().as_std_path().to_path_buf())
        });
        let right_is_detached = right_buffer.file().is_none() && right_language.is_none();

        if right_is_detached && let Some(path) = &right_path {
            crate::assign_language(&request.right_buffer, path, project, cx);
        }
        match (&request.left_path, right_language) {
            (None, Some(language)) => {
                let registry = project.read(cx).languages().clone();
                buffer.update(cx, |buffer, cx| {
                    buffer.set_language_registry(registry);
                    buffer.set_language(Some(language), cx);
                });
            }
            (left_path, _) => {
                if let Some(path) = left_path.as_ref().or(right_path.as_ref()) {
                    crate::assign_language(&buffer, path, project, cx);
                }
            }
        }
        buffer
    }

    fn subscribe_right_buffer(buffer: &Entity<Buffer>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(buffer, move |this, _, event, _| {
            if matches!(event, BufferEvent::Edited { .. }) && this.left_changes_tx.send(()).is_err()
            {
                log::debug!("diff recompute channel closed");
            }
        })
    }

    fn subscribe_scroll_sync(
        left_editor: &Entity<Editor>,
        right_editor: &Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let left_sub = cx.subscribe(left_editor, |this, _, event, cx| {
            if matches!(
                event,
                EditorEvent::ScrollPositionChanged { local: true, .. }
            ) {
                this.sync_scroll_from(true, cx);
            }
        });
        let right_sub = cx.subscribe(right_editor, |this, _, event, cx| {
            if matches!(
                event,
                EditorEvent::ScrollPositionChanged { local: true, .. }
            ) {
                this.sync_scroll_from(false, cx);
            }
        });
        vec![left_sub, right_sub]
    }

    fn sync_scroll_from(&mut self, source_is_left: bool, cx: &mut Context<Self>) {
        if self.syncing_scroll || self.view_mode != DiffViewMode::SideBySide {
            return;
        }
        self.syncing_scroll = true;
        let (src_editor, tgt_editor) = if source_is_left {
            (&self.left_editor, &self.right_editor)
        } else {
            (&self.right_editor, &self.left_editor)
        };
        let src_pos = src_editor.update(cx, |editor, cx| editor.scroll_position(cx));
        let mapped_row = map_scroll_row(
            src_pos.y,
            &self.computed.hunks,
            source_is_left,
            if source_is_left {
                self.computed.left_line_count
            } else {
                self.computed.right_line_count
            },
            if source_is_left {
                self.computed.right_line_count
            } else {
                self.computed.left_line_count
            },
        );
        let tgt_pos = tgt_editor.update(cx, |editor, cx| editor.scroll_position(cx));
        let target_point = point(src_pos.x, mapped_row);
        if (tgt_pos.y - target_point.y).abs() > 0.01 || (tgt_pos.x - target_point.x).abs() > 0.01 {
            self.pending_scroll_sync = Some((!source_is_left, target_point));
            cx.notify();
        }
        self.syncing_scroll = false;
    }

    pub fn current_request(&self) -> &DiffRequest {
        &self.chain[self.current_index.min(self.chain.len().saturating_sub(1))]
    }

    /// The file of the project on the right side; `None` when both sides are only texts.
    pub fn project_path(&self, cx: &App) -> Option<ProjectPath> {
        project::ProjectItem::project_path(self.right_buffer.read(cx), cx)
    }

    fn schedule_recompute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left_text = self.left_buffer.read(cx).text();
        let right_text = self.right_buffer.read(cx).text();
        let ignore_ws = self.ignore_whitespace;
        let compute_words = self.highlight_mode == HighlightMode::Words;
        let collapse = self.collapse_unchanged;

        let task = cx.background_executor().spawn(async move {
            let diff = compute_diff(&left_text, &right_text, ignore_ws, compute_words);
            let unified = build_unified_lines(
                &left_text,
                &right_text,
                &diff,
                collapse,
                DEFAULT_CONTEXT_LINES,
            );
            (diff, unified)
        });

        cx.spawn_in(window, async move |this, cx| {
            let (diff, unified) = task.await;
            this.update_in(cx, |this, _window, cx| {
                this.computed = diff;
                this.unified_lines = unified;
                if this.computed.hunks.is_empty() {
                    this.active_hunk = None;
                } else {
                    let max = this.computed.hunks.len() - 1;
                    this.active_hunk = Some(this.active_hunk.unwrap_or(0).min(max));
                }
                if this.collapse_unchanged {
                    this.rebuild_excerpts(cx);
                }
                this.apply_highlights(cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn rebuild_excerpts(&mut self, cx: &mut Context<Self>) {
        let left_max = self.left_buffer.read(cx).max_point();
        let right_max = self.right_buffer.read(cx).max_point();
        let (left_ranges, right_ranges) = if self.collapse_unchanged {
            let (l, r) = visible_ranges_for_hunks(
                &self.computed.hunks,
                self.computed.left_line_count,
                self.computed.right_line_count,
                DEFAULT_CONTEXT_LINES,
            );
            let to_points = |ranges: Vec<Range<u32>>, max: Point| -> Vec<Range<Point>> {
                if ranges.is_empty() {
                    return vec![Point::zero()..max];
                }
                ranges
                    .into_iter()
                    .map(|r| {
                        let start = Point::new(r.start.min(max.row), 0);
                        let end = Point::new(
                            r.end.min(max.row),
                            if r.end > max.row { max.column } else { 0 },
                        );
                        start..end
                    })
                    .collect()
            };
            (to_points(l, left_max), to_points(r, right_max))
        } else {
            (
                vec![Point::zero()..left_max],
                vec![Point::zero()..right_max],
            )
        };

        self.left_multibuffer.update(cx, |mb, cx| {
            mb.clear(cx);
            mb.set_excerpts_for_buffer(self.left_buffer.clone(), left_ranges, 0, cx);
        });
        self.right_multibuffer.update(cx, |mb, cx| {
            mb.clear(cx);
            mb.set_excerpts_for_buffer(self.right_buffer.clone(), right_ranges, 0, cx);
        });
    }

    fn apply_highlights(&mut self, cx: &mut Context<Self>) {
        self.left_editor.update(cx, |editor, cx| {
            editor.clear_row_highlights::<AddedRowHighlight>();
            editor.clear_row_highlights::<DeletedRowHighlight>();
            editor.clear_row_highlights::<ModifiedRowHighlight>();
            editor.clear_highlights(HighlightKey::Editor, cx);
        });
        self.right_editor.update(cx, |editor, cx| {
            editor.clear_row_highlights::<AddedRowHighlight>();
            editor.clear_row_highlights::<DeletedRowHighlight>();
            editor.clear_row_highlights::<ModifiedRowHighlight>();
            editor.clear_highlights(HighlightKey::Editor, cx);
        });

        if self.highlight_mode == HighlightMode::None {
            for editor in [&self.left_editor, &self.right_editor] {
                editor.update(cx, |editor, cx| {
                    editor.set_scrollbar_change_markers(Vec::new(), cx)
                });
            }
            return;
        }

        let left_mb = self.left_multibuffer.read(cx);
        let right_mb = self.right_multibuffer.read(cx);
        let left_buf = self.left_buffer.read(cx).snapshot();
        let right_buf = self.right_buffer.read(cx).snapshot();

        let mut left_markers = Vec::new();
        let mut right_markers = Vec::new();
        let mut left_word_anchors = Vec::new();
        let mut right_word_anchors = Vec::new();
        let mut left_row_highlights: Vec<(
            Range<multi_buffer::Anchor>,
            fn(&App) -> Hsla,
            DiffHunkKind,
        )> = Vec::new();
        let mut right_row_highlights: Vec<(
            Range<multi_buffer::Anchor>,
            fn(&App) -> Hsla,
            DiffHunkKind,
        )> = Vec::new();

        for hunk in &self.computed.hunks {
            let left_color: fn(&App) -> Hsla = match hunk.kind {
                DiffHunkKind::Deleted => {
                    |cx| cx.theme().colors().version_control_deleted.opacity(0.18)
                }
                DiffHunkKind::Modified => {
                    |cx| cx.theme().colors().version_control_modified.opacity(0.16)
                }
                DiffHunkKind::Added => |cx| cx.theme().colors().version_control_added.opacity(0.10),
            };
            let right_color: fn(&App) -> Hsla = match hunk.kind {
                DiffHunkKind::Added => |cx| cx.theme().colors().version_control_added.opacity(0.18),
                DiffHunkKind::Modified => {
                    |cx| cx.theme().colors().version_control_modified.opacity(0.16)
                }
                DiffHunkKind::Deleted => {
                    |cx| cx.theme().colors().version_control_deleted.opacity(0.10)
                }
            };

            let marker_kind = match hunk.kind {
                DiffHunkKind::Added => DiffHunkStatusKind::Added,
                DiffHunkKind::Modified => DiffHunkStatusKind::Modified,
                DiffHunkKind::Deleted => DiffHunkStatusKind::Deleted,
            };

            let start = Point::new(hunk.left_rows.start.min(left_buf.max_point().row), 0);
            let end = Point::new(hunk.left_rows.end.min(left_buf.max_point().row), 0);
            if let (Some(sa), Some(ea)) = (
                left_mb.buffer_point_to_anchor(&self.left_buffer, start, cx),
                left_mb.buffer_point_to_anchor(&self.left_buffer, end, cx),
            ) {
                left_markers.push(ScrollbarChangeMarker {
                    range: sa..ea,
                    kind: marker_kind,
                });
                if !hunk.left_rows.is_empty() {
                    left_row_highlights.push((sa..ea, left_color, hunk.kind));
                }
            }

            let start = Point::new(hunk.right_rows.start.min(right_buf.max_point().row), 0);
            let end = Point::new(hunk.right_rows.end.min(right_buf.max_point().row), 0);
            if let (Some(sa), Some(ea)) = (
                right_mb.buffer_point_to_anchor(&self.right_buffer, start, cx),
                right_mb.buffer_point_to_anchor(&self.right_buffer, end, cx),
            ) {
                right_markers.push(ScrollbarChangeMarker {
                    range: sa..ea,
                    kind: marker_kind,
                });
                if !hunk.right_rows.is_empty() {
                    right_row_highlights.push((sa..ea, right_color, hunk.kind));
                }
            }

            if self.highlight_mode == HighlightMode::Words {
                for r in &hunk.left_word_ranges {
                    let s = left_buf.offset_to_point(r.start.min(left_buf.len()));
                    let e = left_buf.offset_to_point(r.end.min(left_buf.len()));
                    if let (Some(sa), Some(ea)) = (
                        left_mb.buffer_point_to_anchor(&self.left_buffer, s, cx),
                        left_mb.buffer_point_to_anchor(&self.left_buffer, e, cx),
                    ) {
                        left_word_anchors.push(sa..ea);
                    }
                }
                for r in &hunk.right_word_ranges {
                    let s = right_buf.offset_to_point(r.start.min(right_buf.len()));
                    let e = right_buf.offset_to_point(r.end.min(right_buf.len()));
                    if let (Some(sa), Some(ea)) = (
                        right_mb.buffer_point_to_anchor(&self.right_buffer, s, cx),
                        right_mb.buffer_point_to_anchor(&self.right_buffer, e, cx),
                    ) {
                        right_word_anchors.push(sa..ea);
                    }
                }
            }
        }

        self.left_editor.update(cx, |editor, cx| {
            editor.set_scrollbar_change_markers(left_markers, cx)
        });
        self.right_editor.update(cx, |editor, cx| {
            editor.set_scrollbar_change_markers(right_markers, cx)
        });

        let opts = RowHighlightOptions {
            autoscroll: false,
            include_gutter: true,
        };
        for (range, color, kind) in left_row_highlights {
            self.left_editor.update(cx, |editor, cx| match kind {
                DiffHunkKind::Deleted => {
                    editor.highlight_rows::<DeletedRowHighlight>(range, color, opts, cx)
                }
                DiffHunkKind::Modified => {
                    editor.highlight_rows::<ModifiedRowHighlight>(range, color, opts, cx)
                }
                DiffHunkKind::Added => {
                    editor.highlight_rows::<AddedRowHighlight>(range, color, opts, cx)
                }
            });
        }
        for (range, color, kind) in right_row_highlights {
            self.right_editor.update(cx, |editor, cx| match kind {
                DiffHunkKind::Added => {
                    editor.highlight_rows::<AddedRowHighlight>(range, color, opts, cx)
                }
                DiffHunkKind::Modified => {
                    editor.highlight_rows::<ModifiedRowHighlight>(range, color, opts, cx)
                }
                DiffHunkKind::Deleted => {
                    editor.highlight_rows::<DeletedRowHighlight>(range, color, opts, cx)
                }
            });
        }

        if !left_word_anchors.is_empty() {
            let word_bg = cx.theme().colors().version_control_deleted.opacity(0.32);
            self.left_editor.update(cx, |editor, cx| {
                editor.highlight_text(
                    HighlightKey::Editor,
                    left_word_anchors,
                    HighlightStyle {
                        background_color: Some(word_bg),
                        ..Default::default()
                    },
                    cx,
                );
            });
        }
        if !right_word_anchors.is_empty() {
            let word_bg = cx.theme().colors().version_control_added.opacity(0.32);
            self.right_editor.update(cx, |editor, cx| {
                editor.highlight_text(
                    HighlightKey::Editor,
                    right_word_anchors,
                    HighlightStyle {
                        background_color: Some(word_bg),
                        ..Default::default()
                    },
                    cx,
                );
            });
        }
    }

    pub fn select_file(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.chain.len() || index == self.current_index {
            return;
        }
        self.current_index = index;
        let request = &self.chain[index];
        let left_text = normalize_lf(&request.left_text);
        let right_buffer = request.right_buffer.clone();
        let editable = request.is_right_editable;

        self.left_buffer = Self::new_left_buffer(request, left_text, &self.project, cx);
        self.right_buffer = right_buffer;
        self._buffer_subscription = Self::subscribe_right_buffer(&self.right_buffer, cx);
        self.right_editor.update(cx, |editor, cx| {
            editor.set_read_only(!editable);
            editor.set_enable_runnables(editable, window, cx);
            editor.set_show_runnables(editable, cx);
            cx.notify();
        });

        self.active_hunk = None;
        self.rebuild_excerpts(cx);
        self.schedule_recompute(window, cx);
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    pub fn step_difference(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next_idx) = step_hunk_index(self.active_hunk, self.computed.hunks.len(), forward)
        else {
            return;
        };
        self.active_hunk = Some(next_idx);
        let hunk = self.computed.hunks[next_idx].clone();
        self.scroll_to_hunk(&hunk, window, cx);
        cx.notify();
    }

    fn scroll_to_hunk(&mut self, hunk: &DiffHunkInfo, window: &mut Window, cx: &mut Context<Self>) {
        let left_row = hunk.left_rows.start as f64;
        let right_row = hunk.right_rows.start as f64;
        self.syncing_scroll = true;
        self.left_editor.update(cx, |editor, cx| {
            editor.set_scroll_position(point(0.0, (left_row - 2.0).max(0.0)), window, cx);
        });
        self.right_editor.update(cx, |editor, cx| {
            editor.set_scroll_position(point(0.0, (right_row - 2.0).max(0.0)), window, cx);
        });
        self.syncing_scroll = false;
    }

    fn set_view_mode(&mut self, mode: DiffViewMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_mode = mode;
        if mode == DiffViewMode::Unified {
            let left_text = self.left_buffer.read(cx).text();
            let right_text = self.right_buffer.read(cx).text();
            self.unified_lines = build_unified_lines(
                &left_text,
                &right_text,
                &self.computed,
                self.collapse_unchanged,
                DEFAULT_CONTEXT_LINES,
            );
        } else {
            self.rebuild_excerpts(cx);
            self.schedule_recompute(window, cx);
        }
        cx.notify();
    }

    fn set_ignore_whitespace(
        &mut self,
        mode: IgnoreWhitespace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ignore_whitespace == mode {
            return;
        }
        self.ignore_whitespace = mode;
        self.schedule_recompute(window, cx);
        cx.notify();
    }

    fn set_highlight_mode(
        &mut self,
        mode: HighlightMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.highlight_mode == mode {
            return;
        }
        self.highlight_mode = mode;
        self.schedule_recompute(window, cx);
        cx.notify();
    }

    fn toggle_collapse_unchanged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.collapse_unchanged = !self.collapse_unchanged;
        self.rebuild_excerpts(cx);
        self.schedule_recompute(window, cx);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = self.workspace.upgrade() {
            let item_id = cx.entity_id();
            workspace.update(cx, |workspace, cx| {
                let pane = workspace.active_pane().clone();
                pane.update(cx, |pane, cx| {
                    pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
                        .detach_and_log_err(cx);
                });
            });
        }
    }

    fn build_connector_bands(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<ConnectorBand> {
        let left_scroll = self
            .left_editor
            .update(cx, |editor, cx| editor.scroll_position(cx))
            .y as f32;
        let right_scroll = self
            .right_editor
            .update(cx, |editor, cx| editor.scroll_position(cx))
            .y as f32;
        let line_height = f32::from(self.left_editor.update(cx, |editor, cx| {
            editor
                .style(cx)
                .text
                .line_height_in_pixels(window.rem_size())
        }));
        let colors = cx.theme().colors();

        self.computed
            .hunks
            .iter()
            .map(|hunk| {
                let color = match hunk.kind {
                    DiffHunkKind::Added => colors.version_control_added,
                    DiffHunkKind::Deleted => colors.version_control_deleted,
                    DiffHunkKind::Modified => colors.version_control_modified,
                };
                let left_top = (hunk.left_rows.start as f32 - left_scroll) * line_height;
                let left_bottom = (hunk.left_rows.end as f32 - left_scroll) * line_height;
                let right_top = (hunk.right_rows.start as f32 - right_scroll) * line_height;
                let right_bottom = (hunk.right_rows.end as f32 - right_scroll) * line_height;
                ConnectorBand::new(left_top, left_bottom, right_top, right_bottom, color)
            })
            .collect()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let has_hunks = !self.computed.hunks.is_empty();
        let summary = self.computed.summary_label();
        let view_mode = self.view_mode;
        let ignore_ws = self.ignore_whitespace;
        let highlight_mode = self.highlight_mode;
        let collapsed = self.collapse_unchanged;
        let chain_len = self.chain.len();
        let current_idx = self.current_index;
        let weak = cx.weak_entity();
        let weak_ws = weak.clone();
        let weak_hl = weak.clone();
        let weak_files = weak;

        h_flex()
            .flex_none()
            .h(px(30.))
            .w_full()
            .px_2()
            .gap_1()
            .bg(colors.surface_background)
            .border_b_1()
            .border_color(colors.border)
            .child(
                IconButton::new("diff-prev-change", IconName::ArrowUp)
                    .icon_size(IconSize::Small)
                    .disabled(!has_hunks)
                    .tooltip(Tooltip::text("Previous Difference (Shift+F7)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_difference(false, window, cx);
                    })),
            )
            .child(
                IconButton::new("diff-next-change", IconName::ArrowDown)
                    .icon_size(IconSize::Small)
                    .disabled(!has_hunks)
                    .tooltip(Tooltip::text("Next Difference (F7)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_difference(true, window, cx);
                    })),
            )
            .child(Divider::vertical().h(px(14.)).mx_1())
            .child(
                IconButton::new(
                    "diff-mode-toggle",
                    if view_mode == DiffViewMode::SideBySide {
                        IconName::DiffUnified
                    } else {
                        IconName::DiffSplit
                    },
                )
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(if view_mode == DiffViewMode::SideBySide {
                    "Switch to Unified View"
                } else {
                    "Switch to Side-by-Side View"
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_view_mode(this.view_mode.toggled(), window, cx);
                })),
            )
            .child(
                PopoverMenu::new("diff-whitespace-menu")
                    .with_handle(self.whitespace_menu.clone())
                    .trigger(
                        Button::new("diff-whitespace-trigger", ignore_ws.short_label())
                            .label_size(LabelSize::Small)
                            .color(Color::Muted)
                            .end_icon(
                                Icon::new(IconName::ChevronDown)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .menu(move |window, cx| {
                        let weak = weak_ws.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for mode in [
                                IgnoreWhitespace::None,
                                IgnoreWhitespace::LeadingAndTrailing,
                                IgnoreWhitespace::All,
                            ] {
                                let weak = weak.clone();
                                menu = menu.toggleable_entry(
                                    mode.label(),
                                    ignore_ws == mode,
                                    IconPosition::Start,
                                    None,
                                    move |window, cx| {
                                        weak.update(cx, |this, cx| {
                                            this.set_ignore_whitespace(mode, window, cx);
                                        })
                                        .ok();
                                    },
                                );
                            }
                            menu
                        }))
                    }),
            )
            .child(
                PopoverMenu::new("diff-highlight-menu")
                    .with_handle(self.highlight_menu.clone())
                    .trigger(
                        Button::new("diff-highlight-trigger", highlight_mode.label())
                            .label_size(LabelSize::Small)
                            .color(Color::Muted)
                            .end_icon(
                                Icon::new(IconName::ChevronDown)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .menu(move |window, cx| {
                        let weak = weak_hl.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for mode in [
                                HighlightMode::Words,
                                HighlightMode::Lines,
                                HighlightMode::None,
                            ] {
                                let weak = weak.clone();
                                menu = menu.toggleable_entry(
                                    mode.label(),
                                    highlight_mode == mode,
                                    IconPosition::Start,
                                    None,
                                    move |window, cx| {
                                        weak.update(cx, |this, cx| {
                                            this.set_highlight_mode(mode, window, cx);
                                        })
                                        .ok();
                                    },
                                );
                            }
                            menu
                        }))
                    }),
            )
            .child(
                IconButton::new(
                    "diff-collapse-unchanged",
                    if collapsed {
                        IconName::ChevronUpDown
                    } else {
                        IconName::ChevronDownUp
                    },
                )
                .icon_size(IconSize::Small)
                .toggle_state(collapsed)
                .tooltip(Tooltip::text(if collapsed {
                    "Expand Unchanged Fragments"
                } else {
                    "Collapse Unchanged Fragments"
                }))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_collapse_unchanged(window, cx);
                })),
            )
            .when(chain_len > 1, |this| {
                let titles: Vec<SharedString> =
                    self.chain.iter().map(|r| r.title.clone()).collect();
                this.child(Divider::vertical().h(px(14.)).mx_1()).child(
                    PopoverMenu::new("diff-files-popup")
                        .with_handle(self.files_menu.clone())
                        .trigger(
                            Button::new(
                                "diff-files-trigger",
                                format!("{}/{} files", current_idx + 1, chain_len),
                            )
                            .start_icon(Icon::new(IconName::ListFiles).size(IconSize::Small))
                            .label_size(LabelSize::Small)
                            .color(Color::Muted),
                        )
                        .menu(move |window, cx| {
                            let weak = weak_files.clone();
                            let titles = titles.clone();
                            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                for (idx, title) in titles.iter().enumerate() {
                                    let weak = weak.clone();
                                    menu = menu.toggleable_entry(
                                        title.clone(),
                                        idx == current_idx,
                                        IconPosition::Start,
                                        None,
                                        move |window, cx| {
                                            weak.update(cx, |this, cx| {
                                                this.select_file(idx, window, cx);
                                            })
                                            .ok();
                                        },
                                    );
                                }
                                menu
                            }))
                        }),
                )
            })
            .child(div().flex_1())
            .child(
                Label::new(summary)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }

    fn render_labels(&self, cx: &App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let req = self.current_request();
        let left_label = req.left_label.clone();
        let right_label = req.right_label.clone();
        let editable = req.is_right_editable;

        if self.view_mode == DiffViewMode::Unified {
            return h_flex()
                .flex_none()
                .h(px(24.))
                .w_full()
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(colors.border)
                .child(
                    Label::new(left_label)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(Label::new("→").size(LabelSize::Small).color(Color::Muted))
                .child(
                    Label::new(right_label)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        }

        h_flex()
            .flex_none()
            .h(px(24.))
            .w_full()
            .border_b_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .gap_2()
                    .child(
                        Label::new(left_label)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .child(
                        Label::new("Read-only")
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(BAND_WIDTH))
                    .border_l_1()
                    .border_r_1()
                    .border_color(colors.border),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .gap_2()
                    .child(
                        Label::new(right_label)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .when(!editable, |this| {
                        this.child(
                            Label::new("Read-only")
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_unified(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let added_bg = colors.version_control_added.opacity(0.16);
        let deleted_bg = colors.version_control_deleted.opacity(0.16);
        let added_word_bg = colors.version_control_added.opacity(0.32);
        let deleted_word_bg = colors.version_control_deleted.opacity(0.32);
        let show_words = self.highlight_mode == HighlightMode::Words;
        let show_lines = self.highlight_mode != HighlightMode::None;

        v_flex()
            .id("unified-diff-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .bg(colors.editor_background)
            .font_buffer(cx)
            .text_sm()
            .children(self.unified_lines.iter().enumerate().map(|(ix, line)| {
                match line {
                    UnifiedLine::Collapsed { hidden_lines } => h_flex()
                        .id(("unified-collapsed", ix))
                        .w_full()
                        .h(px(22.))
                        .justify_center()
                        .bg(colors.surface_background)
                        .border_y_1()
                        .border_color(colors.border_variant)
                        .cursor_pointer()
                        .child(
                            Label::new(format!("··· {hidden_lines} unchanged lines ···"))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_collapse_unchanged(window, cx);
                        }))
                        .into_any_element(),
                    UnifiedLine::Context {
                        left_line,
                        right_line,
                        text,
                    } => h_flex()
                        .w_full()
                        .px_2()
                        .gap_2()
                        .child(
                            div()
                                .w(px(40.))
                                .flex_none()
                                .text_color(colors.text_muted)
                                .child(format!("{left_line:>4}")),
                        )
                        .child(
                            div()
                                .w(px(40.))
                                .flex_none()
                                .text_color(colors.text_muted)
                                .child(format!("{right_line:>4}")),
                        )
                        .child(div().flex_1().min_w_0().child(text.clone()))
                        .into_any_element(),
                    UnifiedLine::Deleted {
                        left_line,
                        text,
                        word_ranges,
                        ..
                    } => h_flex()
                        .w_full()
                        .px_2()
                        .gap_2()
                        .when(show_lines, |this| this.bg(deleted_bg))
                        .child(
                            div()
                                .w(px(40.))
                                .flex_none()
                                .text_color(colors.text_muted)
                                .child(format!("{left_line:>4}")),
                        )
                        .child(div().w(px(40.)).flex_none().child("-"))
                        .child(render_text_with_word_highlights(
                            text,
                            if show_words { word_ranges } else { &[] },
                            deleted_word_bg,
                        ))
                        .into_any_element(),
                    UnifiedLine::Added {
                        right_line,
                        text,
                        word_ranges,
                        ..
                    } => h_flex()
                        .w_full()
                        .px_2()
                        .gap_2()
                        .when(show_lines, |this| this.bg(added_bg))
                        .child(div().w(px(40.)).flex_none().child("+"))
                        .child(
                            div()
                                .w(px(40.))
                                .flex_none()
                                .text_color(colors.text_muted)
                                .child(format!("{right_line:>4}")),
                        )
                        .child(render_text_with_word_highlights(
                            text,
                            if show_words { word_ranges } else { &[] },
                            added_word_bg,
                        ))
                        .into_any_element(),
                }
            }))
    }
}

fn render_text_with_word_highlights(
    text: &str,
    ranges: &[Range<usize>],
    highlight_bg: Hsla,
) -> impl IntoElement {
    if ranges.is_empty() {
        return div()
            .flex_1()
            .min_w_0()
            .child(text.to_string())
            .into_any_element();
    }
    let mut row = h_flex().flex_1().min_w_0();
    let mut cursor = 0usize;
    for range in ranges {
        let start = range.start.min(text.len());
        let end = range.end.min(text.len());
        if start > cursor {
            if let Some(seg) = text.get(cursor..start) {
                row = row.child(seg.to_string());
            }
        }
        if end > start {
            if let Some(seg) = text.get(start..end) {
                row = row.child(div().bg(highlight_bg).rounded_sm().child(seg.to_string()));
            }
        }
        cursor = end.max(cursor);
    }
    if cursor < text.len() {
        if let Some(seg) = text.get(cursor..) {
            row = row.child(seg.to_string());
        }
    }
    row.into_any_element()
}

fn normalize_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl EventEmitter<ItemEvent> for SideBySideDiffView {}

impl Focusable for SideBySideDiffView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for SideBySideDiffView {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.current_request().title.clone()
    }

    fn tab_tooltip_text(&self, _cx: &App) -> Option<SharedString> {
        let request = self.current_request();
        Some(format!("{} ↔ {}", request.left_label, request.right_label).into())
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::FileDiff).size(IconSize::Small))
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event);
    }

    fn clone_on_split(
        &self,
        _workspace_id: Option<workspace::WorkspaceId>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>> {
        Task::ready(None)
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        None
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.current_request().is_right_editable && self.right_buffer.read(cx).is_dirty()
    }

    fn has_conflict(&self, _cx: &App) -> bool {
        false
    }

    fn can_save(&self, _cx: &App) -> bool {
        self.current_request().is_right_editable
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.right_editor.save(options, project, window, cx)
    }

    fn set_nav_history(
        &mut self,
        _nav_history: ItemNavHistory,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

impl Render for SideBySideDiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((target_is_left, target_point)) = self.pending_scroll_sync.take() {
            self.syncing_scroll = true;
            let tgt = if target_is_left {
                &self.left_editor
            } else {
                &self.right_editor
            };
            tgt.update(cx, |editor, cx| {
                editor.set_scroll_position(target_point, window, cx);
            });
            self.syncing_scroll = false;
        }

        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("MergeEditorDiff");

        let colors = cx.theme().colors();
        let border_color = colors.border;
        let band_bg = colors.surface_background;
        let editor_bg = colors.editor_background;

        let content = if self.view_mode == DiffViewMode::Unified {
            self.render_unified(cx).into_any_element()
        } else {
            let bands = self.build_connector_bands(window, cx);
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(editor_bg)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.left_editor.clone()),
                )
                .child(render_connector_bands(
                    px(BAND_WIDTH),
                    bands,
                    border_color,
                    band_bg,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.right_editor.clone()),
                )
                .into_any_element()
        };

        v_flex()
            .id("side-by-side-diff-view")
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(editor_bg)
            .on_action(cx.listener(|this, _: &NextDifference, window, cx| {
                this.step_difference(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousDifference, window, cx| {
                this.step_difference(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.close(window, cx);
            }))
            .child(self.render_toolbar(cx))
            .child(self.render_labels(cx))
            .child(content)
    }
}

/// Computes `line_count` helper re-exported for tests/helpers.
pub fn diff_line_count(text: &str) -> u32 {
    line_count(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::SettingsStore;

    #[gpui::test]
    async fn test_both_diff_panes_get_the_file_language(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", json!({ "main.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs, ["/project".as_ref()], cx).await;
        project.read_with(cx, |project, _| {
            project.languages().add(language::rust_lang());
        });
        let worktree_buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/project/main.rs", cx)
            })
            .await
            .expect("open file");
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));

        let view = workspace.update_in(cx, |workspace, window, cx| {
            let request = |right_buffer| DiffRequest {
                title: "main.rs".into(),
                repo_path: None,
                left_label: "HEAD".into(),
                right_label: "Working Copy".into(),
                left_text: "fn old() {}\n".into(),
                right_buffer,
                is_right_editable: true,
                left_path: None,
            };
            let historical = DiffRequest::from_texts(
                "other.rs",
                Some(RepoPath::new("other.rs").expect("repo path")),
                "abc^",
                "abc",
                "fn before() {}\n".into(),
                "fn after() {}\n".into(),
                cx,
            );
            SideBySideDiffView::open_chain(
                vec![request(worktree_buffer), historical],
                0,
                workspace,
                window,
                cx,
            )
            .expect("diff view")
        });
        cx.run_until_parked();

        let language_names = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, cx| {
                [&view.left_buffer, &view.right_buffer].map(|buffer| {
                    buffer
                        .read(cx)
                        .language()
                        .map(|language| language.name().to_string())
                })
            })
        };
        let rust = [Some("Rust".to_string()), Some("Rust".to_string())];
        assert_eq!(language_names(cx), rust);
        view.read_with(cx, |view, cx| {
            assert!(!view.left_editor.read(cx).runnables_enabled());
            assert!(view.right_editor.read(cx).runnables_enabled());
        });

        view.update_in(cx, |view, window, cx| view.select_file(1, window, cx));
        cx.run_until_parked();
        assert_eq!(language_names(cx), rust);
        view.read_with(cx, |view, cx| {
            assert!(!view.left_editor.read(cx).runnables_enabled());
            assert!(!view.right_editor.read(cx).runnables_enabled());
        });
    }

    #[gpui::test]
    async fn test_scrollbars_mark_the_changes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));

        let lines = |range: std::ops::Range<u32>| {
            range.map(|row| format!("line {row}\n")).collect::<String>()
        };
        let left = lines(0..1000);
        let right = format!(
            "{}added 1\nadded 2\n{}{}",
            lines(0..500),
            lines(500..800),
            lines(801..1000)
        );
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let request =
                DiffRequest::from_texts("a.txt", None, "HEAD", "Working Copy", left, right, cx);
            SideBySideDiffView::open_chain(vec![request], 0, workspace, window, cx)
                .expect("diff view")
        });
        cx.run_until_parked();

        let (added, deleted) = cx.update(|_, cx| {
            let colors = cx.theme().colors();
            (colors.version_control_added, colors.version_control_deleted)
        });
        for is_left in [true, false] {
            let quads = view.read_with(cx, |view, cx| {
                let editor = if is_left {
                    &view.left_editor
                } else {
                    &view.right_editor
                };
                editor.read(cx).scrollbar_marker_quads()
            });
            let colors = quads.iter().map(|quad| quad.background).collect::<Vec<_>>();
            assert_eq!(colors, [added.into(), deleted.into()], "left: {is_left}");
            assert!(quads[0].bounds.origin.y < quads[1].bounds.origin.y);
            assert!(quads[0].bounds.origin.y > px(0.));
        }

        view.update_in(cx, |view, _, cx| {
            view.highlight_mode = HighlightMode::None;
            view.apply_highlights(cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            for editor in [&view.left_editor, &view.right_editor] {
                assert!(editor.read(cx).scrollbar_marker_quads().is_empty());
            }
        });
    }
}
