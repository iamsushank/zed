use std::{pin::pin, sync::Arc, time::Duration};

use anyhow::Result;
use buffer_diff::DiffHunkStatusKind;
use editor::{Editor, EditorEvent, RowHighlightOptions, ScrollbarChangeMarker};
use futures::{FutureExt as _, select_biased};
use git::repository::RepoPath;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    IntoElement, KeyContext, Render, SharedString, Subscription, Task, WeakEntity, Window, point,
    px,
};
use language::{Buffer, BufferEvent, Capability};
use menu::Cancel;
use project::{Project, git_store::Repository};
use theme::ActiveTheme as _;
use ui::{Divider, IconButton, Tooltip, prelude::*};
use workspace::{
    Item, ItemNavHistory, SaveIntent, Toast, Workspace,
    item::{ItemEvent, SaveOptions},
    notifications::NotificationId,
    searchable::SearchableItemHandle,
};

use crate::{
    NextDifference, PreviousDifference, anchor_range_for_rows,
    connector_band::{ConnectorBand, render_connector_bands},
    diff3::ChangeKind,
    git_ops::{ConflictBlobs, ConflictSide, load_conflict_blobs, write_and_stage_file},
    merge_model::{MergeChange, MergeModel, MergeSide},
};

const BAND_WIDTH: f32 = 44.0;
const RESULT_SYNC_DEBOUNCE: Duration = Duration::from_millis(120);

struct MergeConflictHighlight;
struct MergeLeftHighlight;
struct MergeRightHighlight;
struct MergeBothHighlight;
struct MergeResolvedHighlight;

pub type OnResolvedCallback =
    Arc<dyn Fn(RepoPath, WeakEntity<Workspace>, &mut Window, &mut App) + Send + Sync>;

pub struct MergeEditorView {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    repo_path: RepoPath,
    ours_title: SharedString,
    theirs_title: SharedString,
    yours_buffer: Entity<Buffer>,
    result_buffer: Entity<Buffer>,
    theirs_buffer: Entity<Buffer>,
    yours_editor: Entity<Editor>,
    result_editor: Entity<Editor>,
    theirs_editor: Entity<Editor>,
    model: MergeModel,
    active_change: Option<usize>,
    syncing_scroll: bool,
    suppress_result_sync: bool,
    pending_scroll_sync: Option<(ScrollOrigin, f64)>,
    result_changes_tx: watch::Sender<()>,
    _result_sync_task: Task<()>,
    _subscriptions: Vec<Subscription>,
    on_resolved: Option<OnResolvedCallback>,
    saving: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollOrigin {
    Yours,
    Result,
    Theirs,
}

/// Names the two sides after the current branch and the branch or commit being brought in, using
/// only what the repository snapshot already holds. `merge_heads` are in the order the git store
/// records them: merge, cherry-pick, rebase, revert, apply.
fn pane_titles(
    branch: Option<&str>,
    merge_heads: &[Option<SharedString>],
    merge_message: Option<&str>,
) -> (SharedString, SharedString) {
    let merged_branch = merge_heads
        .first()
        .and_then(Option::as_ref)
        .and_then(|_| merge_message)
        .and_then(|message| message.lines().next())
        .filter(|subject| subject.starts_with("Merge "))
        .and_then(|subject| subject.split('\'').nth(1));
    let incoming = merged_branch.or_else(|| {
        let head = merge_heads.iter().flatten().next()?;
        Some(head.get(..7).unwrap_or(head))
    });
    let title = |side: &str, name: Option<&str>| match name {
        Some(name) => format!("{side} ({name})").into(),
        None => SharedString::from(side.to_string()),
    };
    (title("Yours", branch), title("Theirs", incoming))
}

impl MergeEditorView {
    /// Opens a 3-pane merge editor for `repo_path` in `repository`, loading `:1:` (base),
    /// `:2:` (ours), and `:3:` (theirs) blobs on the background executor.
    pub fn open(
        repository: Entity<Repository>,
        repo_path: RepoPath,
        workspace: WeakEntity<Workspace>,
        on_resolved: Option<OnResolvedCallback>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let blobs_task = load_conflict_blobs(&repository, repo_path.clone(), cx);

        window.spawn(cx, async move |cx| {
            let blobs = blobs_task.await?;
            let Some(workspace) = workspace.upgrade() else {
                anyhow::bail!("workspace was dropped");
            };
            workspace.update_in(cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let workspace_weak = workspace.weak_handle();
                let view = cx.new(|cx| {
                    Self::new_from_blobs(
                        repository,
                        repo_path,
                        blobs,
                        project,
                        workspace_weak,
                        on_resolved,
                        window,
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
                view
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_from_blobs(
        repository: Entity<Repository>,
        repo_path: RepoPath,
        blobs: ConflictBlobs,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        on_resolved: Option<OnResolvedCallback>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let base = blobs.base.unwrap_or_default();
        let ours = blobs.ours.unwrap_or_default();
        let theirs = blobs.theirs.unwrap_or_default();
        let model = MergeModel::start(&ours, &base, &theirs);
        let (ours_title, theirs_title) = {
            let repository = repository.read(cx);
            pane_titles(
                repository.branch.as_ref().map(|branch| branch.name()),
                repository
                    .merge
                    .merge_heads_by_conflicted_path
                    .get(&repo_path)
                    .map_or(&[], Vec::as_slice),
                repository.merge.message.as_deref(),
            )
        };

        let yours_buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(model.left_text.clone(), cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let result_buffer = cx.new(|cx| Buffer::local(model.result_text.clone(), cx));
        let theirs_buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(model.right_text.clone(), cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });

        for buffer in [&yours_buffer, &result_buffer, &theirs_buffer] {
            crate::assign_language(buffer, repo_path.as_std_path(), &project, cx);
        }

        let yours_editor = cx.new(|cx| {
            let mut editor =
                Editor::for_buffer(yours_buffer.clone(), Some(project.clone()), window, cx);
            editor.set_read_only(true);
            editor.disable_runnables();
            editor.set_show_runnables(false, cx);
            editor.set_should_serialize(false, cx);
            editor
        });
        let result_editor = cx.new(|cx| {
            let mut editor =
                Editor::for_buffer(result_buffer.clone(), Some(project.clone()), window, cx);
            editor.set_read_only(false);
            editor.set_should_serialize(false, cx);
            editor
        });
        let theirs_editor = cx.new(|cx| {
            let mut editor =
                Editor::for_buffer(theirs_buffer.clone(), Some(project.clone()), window, cx);
            editor.set_read_only(true);
            editor.disable_runnables();
            editor.set_show_runnables(false, cx);
            editor.set_should_serialize(false, cx);
            editor
        });

        let (result_changes_tx, mut result_changes_rx) = watch::channel(());
        let buf_sub = cx.subscribe(&result_buffer, move |this, _, event, _| {
            if !this.suppress_result_sync
                && matches!(event, BufferEvent::Edited { .. })
                && this.result_changes_tx.send(()).is_err()
            {
                log::debug!("merge result sync channel closed");
            }
        });

        let scroll_subs = vec![
            cx.subscribe(&yours_editor, |this, editor, event, cx| {
                if matches!(
                    event,
                    EditorEvent::ScrollPositionChanged { local: true, .. }
                ) {
                    let y = editor.update(cx, |editor, cx| editor.scroll_position(cx)).y;
                    this.request_scroll_sync(ScrollOrigin::Yours, y, cx);
                }
            }),
            cx.subscribe(&result_editor, |this, editor, event, cx| {
                if matches!(
                    event,
                    EditorEvent::ScrollPositionChanged { local: true, .. }
                ) {
                    let y = editor.update(cx, |editor, cx| editor.scroll_position(cx)).y;
                    this.request_scroll_sync(ScrollOrigin::Result, y, cx);
                }
            }),
            cx.subscribe(&theirs_editor, |this, editor, event, cx| {
                if matches!(
                    event,
                    EditorEvent::ScrollPositionChanged { local: true, .. }
                ) {
                    let y = editor.update(cx, |editor, cx| editor.scroll_position(cx)).y;
                    this.request_scroll_sync(ScrollOrigin::Theirs, y, cx);
                }
            }),
            buf_sub,
        ];

        let result_sync_task = cx.spawn_in(window, async move |this, cx| {
            while result_changes_rx.recv().await.is_ok() {
                loop {
                    let mut timer = cx.background_executor().timer(RESULT_SYNC_DEBOUNCE).fuse();
                    let mut recv = pin!(result_changes_rx.recv().fuse());
                    select_biased! {
                        _ = timer => break,
                        _ = recv => continue,
                    }
                }
                let ok = this
                    .update_in(cx, |this, _window, cx| {
                        let new_text = this.result_buffer.read(cx).text();
                        this.model.sync_result_text(new_text);
                        this.apply_highlights(cx);
                        cx.notify();
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        });

        let active_change = model.step_unresolved(None, true);

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            workspace,
            repository,
            repo_path,
            ours_title,
            theirs_title,
            yours_buffer,
            result_buffer,
            theirs_buffer,
            yours_editor,
            result_editor,
            theirs_editor,
            model,
            active_change,
            syncing_scroll: false,
            suppress_result_sync: false,
            pending_scroll_sync: None,
            result_changes_tx,
            _result_sync_task: result_sync_task,
            _subscriptions: scroll_subs,
            on_resolved,
            saving: false,
        };
        this.apply_highlights(cx);
        this
    }

    fn request_scroll_sync(&mut self, origin: ScrollOrigin, y: f64, cx: &mut Context<Self>) {
        if self.syncing_scroll {
            return;
        }
        self.pending_scroll_sync = Some((origin, y));
        cx.notify();
    }

    fn apply_pending_scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((origin, y)) = self.pending_scroll_sync.take() else {
            return;
        };
        self.syncing_scroll = true;
        let target = point(0.0, y);
        if origin != ScrollOrigin::Yours {
            self.yours_editor.update(cx, |editor, cx| {
                editor.set_scroll_position(target, window, cx);
            });
        }
        if origin != ScrollOrigin::Result {
            self.result_editor.update(cx, |editor, cx| {
                editor.set_scroll_position(target, window, cx);
            });
        }
        if origin != ScrollOrigin::Theirs {
            self.theirs_editor.update(cx, |editor, cx| {
                editor.set_scroll_position(target, window, cx);
            });
        }
        self.syncing_scroll = false;
    }

    fn flush_result_buffer_to_model(&mut self, cx: &mut Context<Self>) {
        let text = self.result_buffer.read(cx).text();
        self.model.sync_result_text(text);
    }

    fn sync_model_to_result_buffer(&mut self, cx: &mut Context<Self>) {
        self.suppress_result_sync = true;
        let new_text = self.model.result_text.clone();
        self.result_buffer.update(cx, |buffer, cx| {
            let len = buffer.len();
            buffer.edit([(0..len, new_text)], None, cx);
        });
        self.suppress_result_sync = false;
    }

    fn apply_chunk(&mut self, index: usize, side: MergeSide, cx: &mut Context<Self>) {
        self.flush_result_buffer_to_model(cx);
        self.model.accept_chunk(index, side, false);
        self.sync_model_to_result_buffer(cx);
        self.apply_highlights(cx);
        cx.notify();
    }

    fn ignore_chunk(&mut self, index: usize, side: MergeSide, cx: &mut Context<Self>) {
        self.flush_result_buffer_to_model(cx);
        self.model.ignore_chunk(index, Some(side));
        self.apply_highlights(cx);
        cx.notify();
    }

    fn apply_non_conflicting(&mut self, side: Option<MergeSide>, cx: &mut Context<Self>) {
        self.flush_result_buffer_to_model(cx);
        self.model.apply_non_conflicting(side);
        self.sync_model_to_result_buffer(cx);
        self.apply_highlights(cx);
        cx.notify();
    }

    fn resolve_simple(&mut self, cx: &mut Context<Self>) {
        self.flush_result_buffer_to_model(cx);
        self.model.resolve_simple();
        self.sync_model_to_result_buffer(cx);
        self.apply_highlights(cx);
        cx.notify();
    }

    fn revert_resolved(&mut self, cx: &mut Context<Self>) {
        self.flush_result_buffer_to_model(cx);
        self.model.revert_resolved();
        self.sync_model_to_result_buffer(cx);
        self.apply_highlights(cx);
        cx.notify();
    }

    fn accept_whole_side(&mut self, side: ConflictSide, cx: &mut Context<Self>) {
        let replacement = match side {
            ConflictSide::Ours => self.model.left_text.clone(),
            ConflictSide::Theirs => self.model.right_text.clone(),
        };
        self.model.result_text = replacement;
        for change in &mut self.model.changes {
            change.settle();
        }
        self.sync_model_to_result_buffer(cx);
        self.apply_highlights(cx);
        cx.notify();
    }

    fn reload_from_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = load_conflict_blobs(&self.repository, self.repo_path.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(blobs) = task.await {
                this.update_in(cx, |this, _window, cx| {
                    let base = blobs.base.unwrap_or_default();
                    let ours = blobs.ours.unwrap_or_default();
                    let theirs = blobs.theirs.unwrap_or_default();
                    this.model = MergeModel::start(&ours, &base, &theirs);
                    this.yours_buffer.update(cx, |b, cx| {
                        let len = b.len();
                        b.edit([(0..len, this.model.left_text.clone())], None, cx);
                    });
                    this.theirs_buffer.update(cx, |b, cx| {
                        let len = b.len();
                        b.edit([(0..len, this.model.right_text.clone())], None, cx);
                    });
                    this.sync_model_to_result_buffer(cx);
                    this.active_change = this.model.step_unresolved(None, true);
                    this.apply_highlights(cx);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn step_change(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next) = self.model.step_unresolved(self.active_change, forward) else {
            return;
        };
        self.active_change = Some(next);
        let change = &self.model.changes[next];
        let left_row =
            MergeModel::byte_range_to_rows(&self.model.left_text, &change.left_range).start;
        let result_row =
            MergeModel::byte_range_to_rows(&self.model.result_text, &change.result_range).start;
        let right_row =
            MergeModel::byte_range_to_rows(&self.model.right_text, &change.right_range).start;

        self.syncing_scroll = true;
        self.yours_editor.update(cx, |editor, cx| {
            editor.set_scroll_position(point(0.0, (left_row as f64 - 2.0).max(0.0)), window, cx);
        });
        self.result_editor.update(cx, |editor, cx| {
            editor.set_scroll_position(point(0.0, (result_row as f64 - 2.0).max(0.0)), window, cx);
        });
        self.theirs_editor.update(cx, |editor, cx| {
            editor.set_scroll_position(point(0.0, (right_row as f64 - 2.0).max(0.0)), window, cx);
        });
        self.syncing_scroll = false;
        cx.notify();
    }

    fn apply_and_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        let content = self.result_buffer.read(cx).text();
        let repo_path = self.repo_path.clone();
        let workspace = self.workspace.clone();
        let on_resolved = self.on_resolved.clone();
        let task = write_and_stage_file(&self.repository, repo_path.clone(), content, cx);

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        let resolved_path = repo_path.clone();
                        this.close(window, cx);
                        if let Some(cb) = on_resolved {
                            cb(resolved_path, workspace.clone(), window, cx);
                        }
                    }
                    Err(err) => {
                        if let Some(ws) = workspace.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.show_toast(
                                    Toast::new(
                                        NotificationId::unique::<MergeEditorView>(),
                                        format!("Failed to apply merge: {err}"),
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

    fn color_fn_for_change(change: &MergeChange) -> fn(&App) -> Hsla {
        if change.is_resolved() {
            return |cx| cx.theme().colors().version_control_added.opacity(0.06);
        }
        match change.kind {
            ChangeKind::Conflict => |cx| cx.theme().status().error.opacity(0.18),
            ChangeKind::Left => |cx| cx.theme().colors().version_control_modified.opacity(0.15),
            ChangeKind::Right => |cx| cx.theme().colors().version_control_added.opacity(0.15),
            ChangeKind::Both => |cx| cx.theme().colors().version_control_added.opacity(0.12),
        }
    }

    fn band_color_for_change(change: &MergeChange, cx: &App) -> Hsla {
        if change.is_resolved() {
            return cx.theme().colors().border_variant;
        }
        match change.kind {
            ChangeKind::Conflict => cx.theme().status().error,
            ChangeKind::Left => cx.theme().colors().version_control_modified,
            ChangeKind::Right => cx.theme().colors().version_control_added,
            ChangeKind::Both => cx.theme().colors().version_control_added,
        }
    }

    fn marker_kind_for_change(change: &MergeChange) -> DiffHunkStatusKind {
        match change.kind {
            // Scrollbar marks only come in the diff colours; "deleted" is the red one.
            ChangeKind::Conflict => DiffHunkStatusKind::Deleted,
            ChangeKind::Left => DiffHunkStatusKind::Modified,
            ChangeKind::Right | ChangeKind::Both => DiffHunkStatusKind::Added,
        }
    }

    fn highlight_editor_range(
        editor: &Entity<Editor>,
        buffer: &Entity<Buffer>,
        text: &str,
        byte_range: &std::ops::Range<usize>,
        change: &MergeChange,
        cx: &mut Context<Self>,
    ) -> Option<ScrollbarChangeMarker> {
        let rows = MergeModel::byte_range_to_rows(text, byte_range);
        if rows.is_empty() && change.is_resolved() {
            return None;
        }
        let multibuffer = editor.read(cx).buffer().read(cx);
        let range = anchor_range_for_rows(multibuffer, buffer, &rows, cx)?;
        // The scrollbar shows only what is left to do, unlike the highlights.
        let marker = (!change.is_resolved()).then(|| ScrollbarChangeMarker {
            range: range.clone(),
            kind: Self::marker_kind_for_change(change),
        });
        if rows.is_empty() {
            return marker;
        }
        let color = Self::color_fn_for_change(change);
        let opts = RowHighlightOptions {
            autoscroll: false,
            include_gutter: true,
        };
        editor.update(cx, |editor, cx| {
            if change.is_resolved() {
                editor.highlight_rows::<MergeResolvedHighlight>(range, color, opts, cx);
            } else {
                match change.kind {
                    ChangeKind::Conflict => {
                        editor.highlight_rows::<MergeConflictHighlight>(range, color, opts, cx);
                    }
                    ChangeKind::Left => {
                        editor.highlight_rows::<MergeLeftHighlight>(range, color, opts, cx);
                    }
                    ChangeKind::Right => {
                        editor.highlight_rows::<MergeRightHighlight>(range, color, opts, cx);
                    }
                    ChangeKind::Both => {
                        editor.highlight_rows::<MergeBothHighlight>(range, color, opts, cx);
                    }
                }
            }
        });
        marker
    }

    fn apply_highlights(&mut self, cx: &mut Context<Self>) {
        for editor in [&self.yours_editor, &self.result_editor, &self.theirs_editor] {
            editor.update(cx, |editor, _cx| {
                editor.clear_row_highlights::<MergeConflictHighlight>();
                editor.clear_row_highlights::<MergeLeftHighlight>();
                editor.clear_row_highlights::<MergeRightHighlight>();
                editor.clear_row_highlights::<MergeBothHighlight>();
                editor.clear_row_highlights::<MergeResolvedHighlight>();
            });
        }

        let changes = self.model.changes.clone();
        let left_text = self.model.left_text.clone();
        let result_text = self.model.result_text.clone();
        let right_text = self.model.right_text.clone();
        let yours_buf = self.yours_buffer.clone();
        let result_buf = self.result_buffer.clone();
        let theirs_buf = self.theirs_buffer.clone();
        let yours_ed = self.yours_editor.clone();
        let result_ed = self.result_editor.clone();
        let theirs_ed = self.theirs_editor.clone();

        let mut yours_markers = Vec::new();
        let mut result_markers = Vec::new();
        let mut theirs_markers = Vec::new();

        for change in &changes {
            let yours_marker = Self::highlight_editor_range(
                &yours_ed,
                &yours_buf,
                &left_text,
                &change.left_range,
                change,
                cx,
            );
            yours_markers.extend(yours_marker.filter(|_| change.changes_side(MergeSide::Left)));
            result_markers.extend(Self::highlight_editor_range(
                &result_ed,
                &result_buf,
                &result_text,
                &change.result_range,
                change,
                cx,
            ));
            let theirs_marker = Self::highlight_editor_range(
                &theirs_ed,
                &theirs_buf,
                &right_text,
                &change.right_range,
                change,
                cx,
            );
            theirs_markers.extend(theirs_marker.filter(|_| change.changes_side(MergeSide::Right)));
        }

        for (editor, markers) in [
            (yours_ed, yours_markers),
            (result_ed, result_markers),
            (theirs_ed, theirs_markers),
        ] {
            editor.update(cx, |editor, cx| {
                editor.set_scrollbar_change_markers(markers, cx)
            });
        }
    }

    fn render_band_with_actions(
        &mut self,
        side: MergeSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left_scroll = self
            .yours_editor
            .update(cx, |editor, cx| editor.scroll_position(cx))
            .y as f32;
        let result_scroll = self
            .result_editor
            .update(cx, |editor, cx| editor.scroll_position(cx))
            .y as f32;
        let right_scroll = self
            .theirs_editor
            .update(cx, |editor, cx| editor.scroll_position(cx))
            .y as f32;
        let line_height = f32::from(self.result_editor.update(cx, |editor, cx| {
            editor
                .style(cx)
                .text
                .line_height_in_pixels(window.rem_size())
        }));
        let colors = cx.theme().colors();
        let border_color = colors.border;
        let bg = colors.surface_background;

        let mut bands = Vec::new();
        let mut buttons: Vec<AnyElement> = Vec::new();

        for (index, change) in self.model.changes.iter().enumerate() {
            let color = Self::band_color_for_change(change, cx);
            let res_rows =
                MergeModel::byte_range_to_rows(&self.model.result_text, &change.result_range);
            let res_top = (res_rows.start as f32 - result_scroll) * line_height;
            let res_bottom = (res_rows.end as f32 - result_scroll) * line_height;

            let (side_rows, side_scroll) = match side {
                MergeSide::Left => (
                    MergeModel::byte_range_to_rows(&self.model.left_text, &change.left_range),
                    left_scroll,
                ),
                MergeSide::Right => (
                    MergeModel::byte_range_to_rows(&self.model.right_text, &change.right_range),
                    right_scroll,
                ),
            };
            let side_top = (side_rows.start as f32 - side_scroll) * line_height;
            let side_bottom = (side_rows.end as f32 - side_scroll) * line_height;

            match side {
                MergeSide::Left => {
                    bands.push(ConnectorBand::new(
                        side_top,
                        side_bottom,
                        res_top,
                        res_bottom,
                        color,
                    ));
                }
                MergeSide::Right => {
                    bands.push(ConnectorBand::new(
                        res_top,
                        res_bottom,
                        side_top,
                        side_bottom,
                        color,
                    ));
                }
            }

            if change.is_done(side) || !change.changes_side(side) {
                continue;
            }

            let button_y = side_top.max(0.0);
            let apply_label = match side {
                MergeSide::Left => ">>",
                MergeSide::Right => "<<",
            };
            let apply_tooltip = match side {
                MergeSide::Left => "Accept Left Change (>>)",
                MergeSide::Right => "Accept Right Change (<<)",
            };

            let controls = h_flex()
                .absolute()
                .top(px(button_y))
                .left(px(2.))
                .right(px(2.))
                .justify_center()
                .gap_0p5()
                .items_center()
                .child(
                    Button::new(
                        (
                            "merge-apply",
                            index * 2 + usize::from(side == MergeSide::Right),
                        ),
                        apply_label,
                    )
                    .label_size(LabelSize::XSmall)
                    .tooltip(Tooltip::text(apply_tooltip))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_chunk(index, side, cx);
                    })),
                )
                .child(
                    IconButton::new(
                        (
                            "merge-ignore",
                            index * 2 + usize::from(side == MergeSide::Right),
                        ),
                        IconName::Close,
                    )
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Ignore Change"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ignore_chunk(index, side, cx);
                    })),
                );
            buttons.push(controls.into_any_element());
        }

        div()
            .relative()
            .flex_none()
            .w(px(BAND_WIDTH))
            .h_full()
            .overflow_hidden()
            .child(render_connector_bands(
                px(BAND_WIDTH),
                bands,
                border_color,
                bg,
            ))
            .children(buttons)
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let summary = self.model.summarize();
        let status_color = if summary.pending == 0 {
            Color::Muted
        } else if summary.conflicts > 0 {
            Color::Error
        } else {
            Color::Default
        };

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
                IconButton::new("merge-prev-change", IconName::ArrowUp)
                    .icon_size(IconSize::Small)
                    .disabled(summary.pending == 0)
                    .tooltip(Tooltip::text("Previous Change (Shift+F7)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_change(false, window, cx);
                    })),
            )
            .child(
                IconButton::new("merge-next-change", IconName::ArrowDown)
                    .icon_size(IconSize::Small)
                    .disabled(summary.pending == 0)
                    .tooltip(Tooltip::text("Next Change (F7)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_change(true, window, cx);
                    })),
            )
            .child(Divider::vertical().h(px(14.)).mx_1())
            .child(
                IconButton::new("merge-apply-left", IconName::ArrowRight)
                    .icon_size(IconSize::Small)
                    .disabled(!summary.can_apply_left)
                    .tooltip(Tooltip::text("Apply Non-Conflicting Changes from Left"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_non_conflicting(Some(MergeSide::Left), cx);
                    })),
            )
            .child(
                IconButton::new("merge-apply-all", IconName::CheckDouble)
                    .icon_size(IconSize::Small)
                    .disabled(!summary.can_apply_all)
                    .tooltip(Tooltip::text("Apply All Non-Conflicting Changes"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_non_conflicting(None, cx);
                    })),
            )
            .child(
                IconButton::new("merge-apply-right", IconName::ArrowLeft)
                    .icon_size(IconSize::Small)
                    .disabled(!summary.can_apply_right)
                    .tooltip(Tooltip::text("Apply Non-Conflicting Changes from Right"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_non_conflicting(Some(MergeSide::Right), cx);
                    })),
            )
            .child(
                IconButton::new("merge-resolve-simple", IconName::Sparkle)
                    .icon_size(IconSize::Small)
                    .disabled(!summary.can_resolve_simple)
                    .tooltip(Tooltip::text("Resolve Simple Conflicts"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.resolve_simple(cx);
                    })),
            )
            .child(
                IconButton::new("merge-revert", IconName::RotateCcw)
                    .icon_size(IconSize::Small)
                    .disabled(!summary.can_revert)
                    .tooltip(Tooltip::text("Revert Conflict Resolution"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.revert_resolved(cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Label::new(summary.status_text())
                    .size(LabelSize::Small)
                    .color(status_color),
            )
            .child(
                IconButton::new("merge-reload", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Reload from Git"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reload_from_git(window, cx);
                    })),
            )
    }

    fn render_processed_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.model.summarize().pending > 0 {
            return None;
        }
        let status = cx.theme().status();
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_4()
                .bg(status.success_background)
                .border_b_1()
                .border_color(status.success_border)
                .child(Label::new("All changes have been processed.").size(LabelSize::Small))
                .child(
                    Button::new("merge-finish-link", "Save changes and finish merging")
                        .label_size(LabelSize::Small)
                        .color(Color::Accent)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.apply_and_stage(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_pane_titles(&self, cx: &App) -> impl IntoElement {
        let colors = cx.theme().colors();
        h_flex()
            .flex_none()
            .h(px(24.))
            .w_full()
            .border_b_1()
            .border_color(colors.border)
            .child(
                h_flex().flex_1().min_w_0().px_2().child(
                    Label::new(self.ours_title.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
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
                h_flex().flex_1().min_w_0().justify_center().px_2().child(
                    Label::new("Result")
                        .size(LabelSize::Small)
                        .weight(gpui::FontWeight::MEDIUM),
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
                h_flex().flex_1().min_w_0().justify_center().px_2().child(
                    Label::new("Result")
                        .size(LabelSize::Small)
                        .weight(gpui::FontWeight::MEDIUM),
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
                h_flex().flex_1().min_w_0().px_2().child(
                    Label::new(self.theirs_title.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        h_flex()
            .flex_none()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .justify_between()
            .bg(colors.surface_background)
            .border_t_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("merge-accept-left-all", "Accept Left")
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.accept_whole_side(ConflictSide::Ours, cx);
                            })),
                    )
                    .child(
                        Button::new("merge-accept-right-all", "Accept Right")
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.accept_whole_side(ConflictSide::Theirs, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("merge-cancel", "Cancel")
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close(window, cx);
                            })),
                    )
                    .child(
                        Button::new("merge-apply", "Apply")
                            .style(ButtonStyle::Filled)
                            .disabled(self.saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_and_stage(window, cx);
                            })),
                    ),
            )
    }
}

impl EventEmitter<ItemEvent> for MergeEditorView {}

impl Focusable for MergeEditorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for MergeEditorView {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        let name = self
            .repo_path
            .as_std_path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.repo_path.as_unix_str().to_string());
        format!("Merge: {name}").into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitMergeConflict).size(IconSize::Small))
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
        self.result_buffer.read(cx).is_dirty()
    }

    fn has_conflict(&self, _cx: &App) -> bool {
        self.model.summarize().conflicts > 0
    }

    fn can_save(&self, _cx: &App) -> bool {
        true
    }

    fn save(
        &mut self,
        _options: SaveOptions,
        _project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.apply_and_stage(window, cx);
        Task::ready(Ok(()))
    }

    fn set_nav_history(
        &mut self,
        _nav_history: ItemNavHistory,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

impl Render for MergeEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending_scroll(window, cx);

        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("MergeEditor");

        let editor_bg = cx.theme().colors().editor_background;
        let left_band = self.render_band_with_actions(MergeSide::Left, window, cx);
        let right_band = self.render_band_with_actions(MergeSide::Right, window, cx);
        let banner = self.render_processed_banner(cx);

        v_flex()
            .id("merge-editor-view")
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(editor_bg)
            .on_action(cx.listener(|this, _: &NextDifference, window, cx| {
                this.step_change(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousDifference, window, cx| {
                this.step_change(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.close(window, cx);
            }))
            .child(self.render_toolbar(cx))
            .children(banner)
            .child(self.render_pane_titles(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.yours_editor.clone()),
                    )
                    .child(left_band)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.result_editor.clone()),
                    )
                    .child(right_band)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.theirs_editor.clone()),
                    ),
            )
            .child(self.render_footer(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_ops::conflicted_repo_paths;
    use git::status::{FileStatus, UnmergedStatus, UnmergedStatusCode};
    use gpui::{TestAppContext, VisualTestContext};
    use language::Point;
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::Path;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    #[gpui::test]
    async fn test_merge_editor_loads_conflict_blobs_and_applies(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/project",
            json!({
                ".git": {},
                "conflict.txt": "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n",
            }),
        )
        .await;
        fs.set_status_for_repo(
            Path::new("/project/.git"),
            &[(
                "conflict.txt",
                FileStatus::Unmerged(UnmergedStatus {
                    first_head: UnmergedStatusCode::Updated,
                    second_head: UnmergedStatusCode::Updated,
                }),
            )],
        );
        fs.set_head_for_repo(
            Path::new("/project/.git"),
            &[("conflict.txt", "ours\n".to_string())],
            "deadbeef",
        );

        let project = Project::test(fs, ["/project".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let repo = workspace
            .read_with(cx, |ws, cx| {
                ws.project()
                    .read(cx)
                    .git_store()
                    .read(cx)
                    .active_repository()
            })
            .expect("repository should exist");
        let repo_path = RepoPath::new("conflict.txt").expect("repo path");

        let blobs = cx
            .update(|_, cx| load_conflict_blobs(&repo, repo_path.clone(), cx))
            .await
            .expect("load conflict blobs");
        assert_eq!(blobs.ours.as_deref(), Some("ours\n"));
        assert_eq!(blobs.theirs.as_deref(), Some("theirs\n"));

        let view = cx
            .update(|window, cx| {
                MergeEditorView::open(
                    repo.clone(),
                    repo_path.clone(),
                    workspace.downgrade(),
                    None,
                    window,
                    cx,
                )
            })
            .await
            .expect("open merge editor");

        view.update(cx, |view, cx| {
            assert_eq!(view.model.summarize().conflicts, 1);
            view.accept_whole_side(ConflictSide::Ours, cx);
            assert_eq!(view.model.result_text, "ours\n");
        });

        view.update_in(cx, |view, window, cx| {
            view.apply_and_stage(window, cx);
        });
        cx.run_until_parked();

        let remaining = cx.update(|_, cx| conflicted_repo_paths(&repo, cx));
        assert!(
            remaining.is_empty(),
            "conflict should be resolved after apply, remaining={remaining:?}"
        );
    }

    #[gpui::test]
    async fn test_merge_editor_panes_get_the_file_language(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/project",
            json!({
                ".git": {},
                "main.rs": "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n",
            }),
        )
        .await;
        fs.set_status_for_repo(
            Path::new("/project/.git"),
            &[(
                "main.rs",
                FileStatus::Unmerged(UnmergedStatus {
                    first_head: UnmergedStatusCode::Updated,
                    second_head: UnmergedStatusCode::Updated,
                }),
            )],
        );

        let project = Project::test(fs, ["/project".as_ref()], cx).await;
        project.read_with(cx, |project, _| {
            project.languages().add(language::rust_lang());
        });
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let repo = workspace
            .read_with(cx, |ws, cx| {
                ws.project()
                    .read(cx)
                    .git_store()
                    .read(cx)
                    .active_repository()
            })
            .expect("repository should exist");

        let view = cx
            .update(|window, cx| {
                MergeEditorView::open(
                    repo,
                    RepoPath::new("main.rs").expect("repo path"),
                    workspace.downgrade(),
                    None,
                    window,
                    cx,
                )
            })
            .await
            .expect("open merge editor");
        cx.run_until_parked();

        view.read_with(cx, |view, cx| {
            for buffer in [&view.yours_buffer, &view.result_buffer, &view.theirs_buffer] {
                assert_eq!(
                    buffer.read(cx).language().map(|language| language.name()),
                    Some("Rust".into())
                );
            }
            assert!(!view.yours_editor.read(cx).runnables_enabled());
            assert!(view.result_editor.read(cx).runnables_enabled());
            assert!(!view.theirs_editor.read(cx).runnables_enabled());
        });
    }

    #[test]
    fn test_pane_titles_name_only_what_is_known() {
        let titles = |branch, heads: &[Option<SharedString>], message| {
            let (ours, theirs) = pane_titles(branch, heads, message);
            (ours.to_string(), theirs.to_string())
        };
        let head = |sha: &'static str| Some(SharedString::from(sha));
        let plain = ("Yours".to_string(), "Theirs".to_string());

        assert_eq!(titles(None, &[], None), plain);
        assert_eq!(
            titles(None, &[None, None], Some("Merge branch 'stale'")),
            plain
        );
        assert_eq!(
            titles(
                Some("main"),
                &[head("0123456789")],
                Some("Merge branch 'feature' into main\n\nConflicts:\n\ta.txt")
            ),
            ("Yours (main)".to_string(), "Theirs (feature)".to_string())
        );
        assert_eq!(
            titles(
                Some("main"),
                &[None, head("0123456789")],
                Some("Fix the 'parser'")
            ),
            ("Yours (main)".to_string(), "Theirs (0123456)".to_string())
        );
    }

    fn lines(rows: std::ops::Range<u32>) -> String {
        rows.map(|row| format!("line {row}\n")).collect()
    }

    // Left changes row 100 and inserts 50 rows, right changes row 300 and deletes row 900, both
    // change row 500 alike, and they conflict on row 700.
    fn conflicting_texts() -> (String, String, String) {
        let base = lines(0..1000);
        let inserted = (0..50)
            .map(|row| format!("inserted {row}\n"))
            .collect::<String>();
        let ours = base
            .replace("line 100\n", "ours 100\n")
            .replace("line 500\n", "both 500\n")
            .replace("line 700\n", "ours 700\n")
            .replace("line 800\n", &format!("{inserted}line 800\n"));
        let theirs = base
            .replace("line 300\n", "theirs 300\n")
            .replace("line 500\n", "both 500\n")
            .replace("line 700\n", "theirs 700\n")
            .replace("line 900\n", "");
        (ours, base, theirs)
    }

    async fn open_view(
        ours: String,
        base: String,
        theirs: String,
        cx: &mut TestAppContext,
    ) -> (Entity<MergeEditorView>, &mut VisualTestContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", json!({ ".git": {} })).await;
        let project = Project::test(fs, ["/project".as_ref()], cx).await;
        cx.run_until_parked();
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let repository = project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("repository should exist");
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let workspace_handle = workspace.weak_handle();
            let view = cx.new(|cx| {
                MergeEditorView::new_from_blobs(
                    repository,
                    RepoPath::new("a.txt").expect("repo path"),
                    ConflictBlobs {
                        base: Some(base),
                        ours: Some(ours),
                        theirs: Some(theirs),
                    },
                    project.clone(),
                    workspace_handle,
                    None,
                    window,
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[derive(Clone, Copy, Debug)]
    enum Pane {
        Yours,
        Result,
        Theirs,
    }

    #[derive(Clone, Copy, Debug)]
    enum Mark {
        Added,
        Modified,
        Conflict,
    }

    #[track_caller]
    fn assert_marks(
        view: &Entity<MergeEditorView>,
        pane: Pane,
        expected: &[(Mark, u32)],
        cx: &mut VisualTestContext,
    ) {
        cx.run_until_parked();
        let quads = view.read_with(cx, |view, cx| {
            let editor = match pane {
                Pane::Yours => &view.yours_editor,
                Pane::Result => &view.result_editor,
                Pane::Theirs => &view.theirs_editor,
            };
            editor.read(cx).scrollbar_marker_quads()
        });
        let colors = cx.update(|_, cx| {
            let colors = cx.theme().colors();
            expected
                .iter()
                .map(|(mark, _)| {
                    gpui::Background::from(match mark {
                        Mark::Added => colors.version_control_added,
                        Mark::Modified => colors.version_control_modified,
                        Mark::Conflict => colors.version_control_deleted,
                    })
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(
            quads.iter().map(|quad| quad.background).collect::<Vec<_>>(),
            colors,
            "{pane:?}"
        );

        // The height of the scrollbar is unknown here, so compare the spacing of the marks.
        let (Some(first), Some(last)) = (quads.first(), quads.last()) else {
            return;
        };
        let (Some((_, first_row)), Some((_, last_row))) = (expected.first(), expected.last())
        else {
            return;
        };
        if first_row == last_row {
            return;
        }
        let pixels_per_row =
            (last.bounds.origin.y - first.bounds.origin.y).as_f32() / (last_row - first_row) as f32;
        for (quad, (_, row)) in quads.iter().zip(expected) {
            let expected_y =
                first.bounds.origin.y.as_f32() + (row - first_row) as f32 * pixels_per_row;
            assert!(
                (quad.bounds.origin.y.as_f32() - expected_y).abs() <= 2.,
                "{pane:?} row {row}: {:?} instead of {expected_y}",
                quad.bounds.origin.y
            );
        }
    }

    fn change_index(view: &Entity<MergeEditorView>, row: u32, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |view, _| {
            view.model
                .changes
                .iter()
                .position(|change| {
                    MergeModel::byte_range_to_rows(&view.model.base_text, &change.result_range)
                        .start
                        == row
                })
                .expect("change at row")
        })
    }

    fn wait_for_result_sync(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(RESULT_SYNC_DEBOUNCE);
        cx.run_until_parked();
    }

    use Mark::{Added, Conflict, Modified};

    const YOURS_MARKS: [(Mark, u32); 4] = [
        (Modified, 100),
        (Added, 500),
        (Conflict, 700),
        (Modified, 800),
    ];
    const RESULT_MARKS: [(Mark, u32); 6] = [
        (Modified, 100),
        (Added, 300),
        (Added, 500),
        (Conflict, 700),
        (Modified, 800),
        (Added, 900),
    ];
    const THEIRS_MARKS: [(Mark, u32); 4] =
        [(Added, 300), (Added, 500), (Conflict, 700), (Added, 900)];

    #[gpui::test]
    async fn test_scrollbars_mark_the_changes_of_each_pane(cx: &mut TestAppContext) {
        let (ours, base, theirs) = conflicting_texts();
        let (view, cx) = open_view(ours, base, theirs, cx).await;

        assert_marks(&view, Pane::Yours, &YOURS_MARKS, cx);
        assert_marks(&view, Pane::Result, &RESULT_MARKS, cx);
        assert_marks(&view, Pane::Theirs, &THEIRS_MARKS, cx);
    }

    #[gpui::test]
    async fn test_scrollbars_have_no_marks_without_changes(cx: &mut TestAppContext) {
        let text = lines(0..1000);
        let (view, cx) = open_view(text.clone(), text.clone(), text, cx).await;

        for pane in [Pane::Yours, Pane::Result, Pane::Theirs] {
            assert_marks(&view, pane, &[], cx);
        }
    }

    #[gpui::test]
    async fn test_scrollbar_marks_follow_accept_and_ignore(cx: &mut TestAppContext) {
        let (ours, base, theirs) = conflicting_texts();
        let (view, cx) = open_view(ours, base, theirs, cx).await;
        let conflict = change_index(&view, 700, cx);
        let insertion = change_index(&view, 800, cx);

        view.update(cx, |view, cx| {
            view.apply_chunk(conflict, MergeSide::Left, cx)
        });
        assert_marks(&view, Pane::Result, &RESULT_MARKS, cx);

        view.update(cx, |view, cx| {
            view.apply_chunk(conflict, MergeSide::Right, cx)
        });
        // The accepted conflict is now two rows tall, which moves the marks below it.
        assert_marks(
            &view,
            Pane::Result,
            &[
                (Modified, 100),
                (Added, 300),
                (Added, 500),
                (Modified, 801),
                (Added, 901),
            ],
            cx,
        );
        assert_marks(
            &view,
            Pane::Yours,
            &[(Modified, 100), (Added, 500), (Modified, 800)],
            cx,
        );
        assert_marks(
            &view,
            Pane::Theirs,
            &[(Added, 300), (Added, 500), (Added, 900)],
            cx,
        );

        view.update(cx, |view, cx| {
            view.ignore_chunk(insertion, MergeSide::Left, cx)
        });
        assert_marks(
            &view,
            Pane::Result,
            &[(Modified, 100), (Added, 300), (Added, 500), (Added, 901)],
            cx,
        );
        assert_marks(&view, Pane::Yours, &[(Modified, 100), (Added, 500)], cx);

        view.update(cx, |view, cx| view.apply_non_conflicting(None, cx));
        for pane in [Pane::Yours, Pane::Result, Pane::Theirs] {
            assert_marks(&view, pane, &[], cx);
        }

        view.update(cx, |view, cx| view.revert_resolved(cx));
        assert_marks(&view, Pane::Yours, &YOURS_MARKS, cx);
        assert_marks(&view, Pane::Result, &RESULT_MARKS, cx);
        assert_marks(&view, Pane::Theirs, &THEIRS_MARKS, cx);

        view.update(cx, |view, cx| {
            view.accept_whole_side(ConflictSide::Ours, cx)
        });
        for pane in [Pane::Yours, Pane::Result, Pane::Theirs] {
            assert_marks(&view, pane, &[], cx);
        }
    }

    #[gpui::test]
    async fn test_scrollbar_marks_follow_edits_and_undo(cx: &mut TestAppContext) {
        let (ours, base, theirs) = conflicting_texts();
        let (view, cx) = open_view(ours, base, theirs, cx).await;
        let insertion = change_index(&view, 800, cx);
        let result_editor = view.read_with(cx, |view, _| view.result_editor.clone());
        let shifted = RESULT_MARKS.map(|(mark, row)| (mark, row + 100));

        result_editor.update_in(cx, |editor, window, cx| {
            let typed = "typed\n".repeat(100);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([Point::zero()..Point::zero()])
            });
            editor.insert(&typed, window, cx);
        });
        wait_for_result_sync(cx);
        assert_marks(&view, Pane::Result, &shifted, cx);

        result_editor.update_in(cx, |editor, window, cx| {
            editor.undo(&Default::default(), window, cx)
        });
        wait_for_result_sync(cx);
        assert_marks(&view, Pane::Result, &RESULT_MARKS, cx);

        view.update(cx, |view, cx| {
            view.apply_chunk(insertion, MergeSide::Left, cx)
        });
        wait_for_result_sync(cx);
        assert_marks(
            &view,
            Pane::Result,
            &[
                (Modified, 100),
                (Added, 300),
                (Added, 500),
                (Conflict, 700),
                (Added, 950),
            ],
            cx,
        );

        // Undo takes the text back but not the decision, so the insertion stays unmarked.
        result_editor.update_in(cx, |editor, window, cx| {
            editor.undo(&Default::default(), window, cx)
        });
        wait_for_result_sync(cx);
        assert_marks(
            &view,
            Pane::Result,
            &[
                (Modified, 100),
                (Added, 300),
                (Added, 500),
                (Conflict, 700),
                (Added, 900),
            ],
            cx,
        );
    }
}
