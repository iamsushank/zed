use std::{collections::BTreeMap, ops::Range, rc::Rc, sync::Arc};

use clock::Global;
use collections::{HashMap, HashSet, hash_map::Entry};
use gpui::{
    App, AppContext as _, AsyncWindowContext, ClickEvent, Context, Entity, Focusable as _,
    MouseButton, SharedString, Task, Window,
};
use language::{Buffer, BufferRow, BufferSnapshot, Language};
use lsp::LanguageServerName;
use multi_buffer::{Anchor, BufferOffset, MultiBufferRow, MultiBufferSnapshot, ToPoint as _};
use project::{Location, Project, TaskSourceKind, project_settings::ProjectSettings};
use settings::Settings as _;
use smallvec::SmallVec;
use task::{ResolvedTask, RunnableTag, TaskContext, TaskTemplate, TaskVariables, VariableName};
use text::{BufferId, OffsetRangeExt as _, Point, ToOffset as _, ToPoint as _};
use ui::{
    ButtonCommon as _, Clickable as _, Color, IconButton, IconSize, Toggleable as _, Tooltip,
};

use crate::{
    CodeActionSource, Editor, EditorSettings, EditorSnapshot, EditorStyle, RangeToAnchorExt,
    SpawnNearestTask, ToggleCodeActions, UPDATE_DEBOUNCE,
    display_map::{DisplayPoint, DisplayRow},
};

#[derive(Debug)]
pub(super) struct RunnableData {
    runnables: HashMap<BufferId, (Global, BTreeMap<BufferRow, RunnableTasks>)>,
    task_statuses: HashMap<(BufferId, BufferRow), RunnableTaskStatus>,
    invalidate_buffer_data: HashSet<BufferId>,
    runnables_update_task: Task<()>,
    gutter_run_buttons: Vec<GutterRunButton>,
}

impl RunnableData {
    pub(super) fn runnable_rows_of(
        &self,
        buffer_id: BufferId,
    ) -> Option<&BTreeMap<BufferRow, RunnableTasks>> {
        self.runnables.get(&buffer_id).map(|(_, rows)| rows)
    }
}

/// A run button in the gutter that is not backed by a task.
#[derive(Clone)]
pub struct GutterRunButton {
    pub position: Anchor,
    pub status: Option<RunnableTaskStatus>,
    pub tooltip: SharedString,
    pub on_click: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl std::fmt::Debug for GutterRunButton {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GutterRunButton")
            .field("position", &self.position)
            .field("status", &self.status)
            .field("tooltip", &self.tooltip)
            .finish_non_exhaustive()
    }
}

impl RunnableData {
    pub fn new() -> Self {
        Self {
            runnables: HashMap::default(),
            task_statuses: HashMap::default(),
            invalidate_buffer_data: HashSet::default(),
            runnables_update_task: Task::ready(()),
            gutter_run_buttons: Vec::new(),
        }
    }

    pub fn runnables(
        &self,
        (buffer_id, buffer_row): (BufferId, BufferRow),
    ) -> Option<&RunnableTasks> {
        self.runnables.get(&buffer_id)?.1.get(&buffer_row)
    }

    /// Returns the runnables in `rows` of `buffer`, or all of them, once per `scanned_buffers`, if
    /// the buffer has changed: rows match the buffer only at the version they were computed for.
    pub fn runnables_in_rows<'a>(
        &'a self,
        buffer: &BufferSnapshot,
        rows: std::ops::RangeInclusive<BufferRow>,
        scanned_buffers: &mut HashSet<BufferId>,
    ) -> impl Iterator<Item = &'a RunnableTasks> + use<'a> {
        let buffer_id = buffer.remote_id();
        let entry = self.runnables.get(&buffer_id);
        let rows = match entry {
            Some((version, _)) if buffer.version().changed_since(version) => scanned_buffers
                .insert(buffer_id)
                .then_some(0..=BufferRow::MAX),
            _ => Some(rows),
        };
        entry
            .zip(rows)
            .into_iter()
            .flat_map(|((_, tasks), rows)| tasks.range(rows).map(|(_, tasks)| tasks))
    }

    pub fn task_status(
        &self,
        (buffer_id, buffer_row): (BufferId, BufferRow),
    ) -> Option<RunnableTaskStatus> {
        self.task_statuses.get(&(buffer_id, buffer_row)).copied()
    }

    pub fn set_task_status(
        &mut self,
        (buffer_id, buffer_row): (BufferId, BufferRow),
        status: RunnableTaskStatus,
    ) {
        self.task_statuses.insert((buffer_id, buffer_row), status);
    }

    pub fn clear_task_status(&mut self, (buffer_id, buffer_row): (BufferId, BufferRow)) {
        self.task_statuses.remove(&(buffer_id, buffer_row));
    }

    pub fn task_key_for_offset(
        &self,
        buffer_id: BufferId,
        offset: BufferOffset,
    ) -> Option<(BufferId, BufferRow)> {
        let (_, tasks_by_row) = self.runnables.get(&buffer_id)?;
        tasks_by_row
            .iter()
            .find(|(_, tasks)| tasks.context_range.contains(&offset))
            .or_else(|| {
                tasks_by_row
                    .iter()
                    .find(|(_, tasks)| tasks.context_range.start >= offset)
            })
            .map(|(row, _)| (buffer_id, *row))
    }

    pub fn has_cached(&self, buffer_id: BufferId, version: &Global) -> bool {
        self.runnables
            .get(&buffer_id)
            .is_some_and(|(cached_version, _)| !version.changed_since(cached_version))
    }

    #[cfg(test)]
    pub fn insert(
        &mut self,
        buffer_id: BufferId,
        buffer_row: BufferRow,
        version: Global,
        tasks: RunnableTasks,
    ) {
        self.runnables
            .entry(buffer_id)
            .or_insert_with(|| (version, BTreeMap::default()))
            .1
            .insert(buffer_row, tasks);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnableTaskStatus {
    Running,
    Passed,
    Failed,
}

impl From<workspace::tasks::ScheduledTaskResult> for RunnableTaskStatus {
    fn from(result: workspace::tasks::ScheduledTaskResult) -> Self {
        match result {
            workspace::tasks::ScheduledTaskResult::Success => Self::Passed,
            workspace::tasks::ScheduledTaskResult::Failure
            | workspace::tasks::ScheduledTaskResult::SpawnFailed
            | workspace::tasks::ScheduledTaskResult::Cancelled => Self::Failed,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunnableTasks {
    pub templates: Vec<(TaskSourceKind, TaskTemplate)>,
    pub offset: multi_buffer::Anchor,
    // We need the column at which the task context evaluation should take place (when we're spawning it via gutter).
    pub column: u32,
    // Values of all named captures, including those starting with '_'
    pub extra_variables: HashMap<String, String>,
    // Full range of the tagged region. We use it to determine which `extra_variables` to grab for context resolution in e.g. a modal.
    pub context_range: Range<BufferOffset>,
}

impl RunnableTasks {
    pub fn resolve<'a>(
        &'a self,
        cx: &'a task::TaskContext,
    ) -> impl Iterator<Item = (TaskSourceKind, ResolvedTask)> + 'a {
        self.templates.iter().filter_map(|(kind, template)| {
            template
                .resolve_task(&kind.to_id_base(), cx)
                .map(|task| (kind.clone(), task))
        })
    }
}

#[derive(Clone)]
pub struct ResolvedTasks {
    pub templates: SmallVec<[(TaskSourceKind, ResolvedTask); 1]>,
    pub position: Anchor,
}

impl Editor {
    pub fn refresh_runnables(
        &mut self,
        invalidate_buffer_data: Option<BufferId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.mode().is_full()
            || !EditorSettings::get_global(cx).gutter.runnables
            || !self.enable_runnables
        {
            self.clear_runnables(None);
            return;
        }
        if let Some(buffer) = self.buffer().read(cx).as_singleton() {
            let buffer_read = buffer.read(cx);
            if buffer_read.file().is_none() {
                self.clear_runnables(None);
                return;
            }
            let buffer_id = buffer_read.remote_id();
            if invalidate_buffer_data != Some(buffer_id)
                && self.runnables.has_cached(buffer_id, &buffer_read.version())
            {
                return;
            }
        }
        if let Some(buffer_id) = invalidate_buffer_data {
            self.runnables.invalidate_buffer_data.insert(buffer_id);
        }

        let project = self.project().map(Entity::downgrade);
        let lsp_task_sources = self.lsp_task_sources(true, true, cx);
        let multi_buffer = self.buffer.downgrade();
        self.runnables.runnables_update_task = cx.spawn_in(window, async move |editor, cx| {
            cx.background_executor().timer(UPDATE_DEBOUNCE).await;
            let Some(project) = project.and_then(|p| p.upgrade()) else {
                return;
            };

            let hide_runnables = project.update(cx, |project, _| project.is_via_collab());
            if hide_runnables {
                return;
            }
            let lsp_tasks = if lsp_task_sources.is_empty() {
                Vec::new()
            } else {
                let Ok(lsp_tasks) = cx
                    .update(|_, cx| crate::lsp_tasks(project.clone(), &lsp_task_sources, None, cx))
                else {
                    return;
                };
                lsp_tasks.await
            };
            let new_rows = {
                let Some((multi_buffer_snapshot, multi_buffer_query_range)) = editor
                    .update(cx, |editor, cx| {
                        let multi_buffer = editor.buffer().read(cx);
                        if multi_buffer.is_singleton() {
                            Some((multi_buffer.snapshot(cx), Anchor::Min..Anchor::Max))
                        } else {
                            let display_snapshot =
                                editor.display_map.update(cx, |map, cx| map.snapshot(cx));
                            let multi_buffer_query_range =
                                editor.multi_buffer_visible_range(&display_snapshot, cx);
                            let multi_buffer_snapshot = display_snapshot.buffer();
                            Some((
                                multi_buffer_snapshot.clone(),
                                multi_buffer_query_range.to_anchors(&multi_buffer_snapshot),
                            ))
                        }
                    })
                    .ok()
                    .flatten()
                else {
                    return;
                };
                cx.background_spawn({
                    async move {
                        multi_buffer_snapshot
                            .runnable_ranges(multi_buffer_query_range)
                            .collect()
                    }
                })
                .await
            };

            let Ok(multi_buffer_snapshot) =
                editor.update(cx, |editor, cx| editor.buffer().read(cx).snapshot(cx))
            else {
                return;
            };
            let Ok(mut lsp_tasks_by_rows) = cx.update(|_, cx| {
                lsp_tasks
                    .into_iter()
                    .flat_map(|(kind, tasks)| {
                        tasks.into_iter().filter_map(move |(location, task)| {
                            Some((kind.clone(), location?, task))
                        })
                    })
                    .fold(HashMap::default(), |mut acc, (kind, location, task)| {
                        let buffer = location.target.buffer;
                        let buffer_snapshot = buffer.read(cx).snapshot();
                        let offset =
                            multi_buffer_snapshot.anchor_in_excerpt(location.target.range.start);
                        if let Some(offset) = offset {
                            let task_buffer_range =
                                location.target.range.to_point(&buffer_snapshot);
                            let context_buffer_range =
                                task_buffer_range.to_offset(&buffer_snapshot);
                            let context_range = BufferOffset(context_buffer_range.start)
                                ..BufferOffset(context_buffer_range.end);

                            acc.entry((buffer_snapshot.remote_id(), task_buffer_range.start.row))
                                .or_insert_with(|| RunnableTasks {
                                    templates: Vec::new(),
                                    offset,
                                    column: task_buffer_range.start.column,
                                    extra_variables: HashMap::default(),
                                    context_range,
                                })
                                .templates
                                .push((kind, task.original_task().clone()));
                        }

                        acc
                    })
            }) else {
                return;
            };

            let Ok(prefer_lsp) = multi_buffer.update(cx, |buffer, cx| {
                buffer.language_settings(cx).tasks.prefer_lsp
            }) else {
                return;
            };

            let rows = Self::runnable_rows(
                project,
                multi_buffer_snapshot.clone(),
                prefer_lsp && !lsp_tasks_by_rows.is_empty(),
                new_rows,
                cx.clone(),
            )
            .await;
            editor
                .update(cx, |editor, cx| {
                    for buffer_id in std::mem::take(&mut editor.runnables.invalidate_buffer_data) {
                        editor.clear_runnables(Some(buffer_id));
                    }

                    for (key, mut new_tasks) in rows {
                        if let Some(lsp_tasks) = lsp_tasks_by_rows.remove(&key) {
                            new_tasks.templates.extend(lsp_tasks.templates);
                        }
                        editor.insert_runnables(&multi_buffer_snapshot, key, new_tasks, cx);
                    }
                    for (key, new_tasks) in lsp_tasks_by_rows {
                        editor.insert_runnables(&multi_buffer_snapshot, key, new_tasks, cx);
                    }
                    // A run icon in front of other icons widens the icon column.
                    editor.update_icon_slots(cx);
                })
                .ok();
        });
    }

    pub fn spawn_nearest_task(
        &mut self,
        action: &SpawnNearestTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((workspace, _)) = self.workspace.clone() else {
            return;
        };
        let Some(project) = self.project.clone() else {
            return;
        };

        // Try to find a closest, enclosing node using tree-sitter that has a task
        let Some((buffer, buffer_row, tasks)) = self
            .find_enclosing_node_task(cx)
            // Or find the task that's closest in row-distance.
            .or_else(|| self.find_closest_task(cx))
        else {
            return;
        };

        let buffer_id = buffer.read(cx).remote_id();
        let editor = cx.weak_entity();
        let reveal_strategy = action.reveal;
        let task_context = Self::build_tasks_context(&project, &buffer, buffer_row, &tasks, cx);
        cx.spawn_in(window, async move |_, cx| {
            let context = task_context.await.ok().flatten()?;
            let (task_source_kind, mut resolved_task) = tasks.resolve(&context).next()?;

            let resolved = &mut resolved_task.resolved;
            resolved.reveal = reveal_strategy;

            editor
                .update(cx, |editor, cx| {
                    editor.set_runnable_task_status(
                        buffer_id,
                        buffer_row,
                        RunnableTaskStatus::Running,
                        cx,
                    );
                })
                .ok();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.schedule_resolved_task_with_completion(
                        task_source_kind,
                        resolved_task,
                        false,
                        move |result, cx| {
                            editor
                                .update(cx, |editor, cx| {
                                    editor.set_runnable_task_status(
                                        buffer_id,
                                        buffer_row,
                                        RunnableTaskStatus::from(result),
                                        cx,
                                    );
                                })
                                .ok();
                        },
                        window,
                        cx,
                    );
                })
                .ok()
        })
        .detach();
    }

    pub fn clear_runnables(&mut self, for_buffer: Option<BufferId>) {
        if let Some(buffer_id) = for_buffer {
            self.runnables.runnables.remove(&buffer_id);
            self.runnables
                .task_statuses
                .retain(|(status_buffer_id, _), _| *status_buffer_id != buffer_id);
        } else {
            self.runnables.runnables.clear();
            self.runnables.task_statuses.clear();
        }
        self.runnables.invalidate_buffer_data.clear();
        self.runnables.runnables_update_task = Task::ready(());
    }

    /// Replaces the run buttons that are not backed by a task. A click runs the callback of the
    /// button, outside of an update of this editor.
    pub fn set_gutter_run_buttons(
        &mut self,
        buttons: Vec<GutterRunButton>,
        cx: &mut Context<Self>,
    ) {
        self.runnables.gutter_run_buttons = buttons;
        cx.notify();
    }

    pub fn gutter_run_buttons(&self) -> &[GutterRunButton] {
        &self.runnables.gutter_run_buttons
    }

    pub(crate) fn gutter_run_buttons_in<'a>(
        &'a self,
        range: Range<Point>,
        snapshot: &'a EditorSnapshot,
    ) -> impl Iterator<Item = (DisplayRow, &'a GutterRunButton)> + 'a {
        self.runnables
            .gutter_run_buttons
            .iter()
            .filter_map(move |button| {
                let point = button.position.to_point(snapshot.buffer_snapshot());
                if point < range.start
                    || point > range.end
                    || snapshot.is_line_folded(MultiBufferRow(point.row))
                {
                    return None;
                }
                let row = crate::ToDisplayPoint::to_display_point(&point, snapshot).row();
                Some((row, button))
            })
    }

    fn gutter_run_button_at(
        &self,
        row: DisplayRow,
        cx: &mut Context<Self>,
    ) -> Option<GutterRunButton> {
        if self.runnables.gutter_run_buttons.is_empty() {
            return None;
        }
        let display_snapshot = self.display_snapshot(cx);
        self.runnables
            .gutter_run_buttons
            .iter()
            .find(|button| {
                let point = button.position.to_point(display_snapshot.buffer_snapshot());
                crate::ToDisplayPoint::to_display_point(&point, &display_snapshot).row() == row
            })
            .cloned()
    }

    pub(crate) fn runnable_task_status(
        &self,
        buffer_id: BufferId,
        buffer_row: BufferRow,
    ) -> Option<RunnableTaskStatus> {
        self.runnables.task_status((buffer_id, buffer_row))
    }

    pub(crate) fn set_runnable_task_status(
        &mut self,
        buffer_id: BufferId,
        buffer_row: BufferRow,
        status: RunnableTaskStatus,
        cx: &mut Context<Self>,
    ) {
        self.runnables
            .set_task_status((buffer_id, buffer_row), status);
        cx.notify();
    }

    pub(crate) fn clear_runnable_task_status(
        &mut self,
        buffer_id: BufferId,
        buffer_row: BufferRow,
        cx: &mut Context<Self>,
    ) {
        self.runnables.clear_task_status((buffer_id, buffer_row));
        cx.notify();
    }

    pub fn apply_test_statuses_by_name(
        &mut self,
        statuses: &HashMap<String, RunnableTaskStatus>,
        cx: &mut Context<Self>,
    ) {
        if statuses.is_empty() {
            return;
        }
        let has_subtests = statuses.keys().any(|name| name.contains('/'));
        let multi_buffer = self.buffer.read(cx);
        let mut updates = Vec::new();
        for (buffer_id, (_, rows)) in &self.runnables.runnables {
            let Some(buffer) = multi_buffer.buffer(*buffer_id) else {
                continue;
            };
            let snapshot = buffer.read(cx).snapshot();
            let max_row = snapshot.max_point().row;
            if has_subtests {
                let Some(last_row) = rows.keys().next_back().copied() else {
                    continue;
                };
                let scan_end = last_row.min(max_row);
                let mut stack: Vec<(i32, String)> = Vec::new();
                let mut depth: i32 = 0;
                let mut in_block_comment = false;
                let mut in_raw_string = false;
                for row in 0..=scan_end {
                    let line_start = text::Point::new(row, 0);
                    let line_end = text::Point::new(row, snapshot.line_len(row));
                    let line_text: String = snapshot.text_for_range(line_start..line_end).collect();
                    let delta =
                        count_go_brace_delta(&line_text, &mut in_block_comment, &mut in_raw_string);
                    let new_depth = depth + delta;

                    if let Some(name) = extract_test_fn_name(&line_text) {
                        stack.clear();
                        if rows.contains_key(&row)
                            && let Some(status) = statuses.get(name)
                        {
                            updates.push((*buffer_id, row, *status));
                        }
                        if new_depth > depth {
                            stack.push((depth, name.to_string()));
                        }
                    } else if let Some(subname) = extract_go_subtest_name(&line_text)
                        && !stack.is_empty()
                    {
                        let full_name = stack
                            .iter()
                            .map(|(_, segment)| segment.as_str())
                            .chain(std::iter::once(subname.as_str()))
                            .collect::<Vec<_>>()
                            .join("/");
                        if rows.contains_key(&row)
                            && let Some(status) = statuses.get(&full_name)
                        {
                            updates.push((*buffer_id, row, *status));
                        }
                        if new_depth > depth {
                            stack.push((depth, subname));
                        }
                    }

                    depth = new_depth;
                    while stack
                        .last()
                        .is_some_and(|(open_depth, _)| depth <= *open_depth)
                    {
                        stack.pop();
                    }
                }
                continue;
            }
            for row in rows.keys() {
                let line_start = text::Point::new(*row, 0);
                if line_start.row > max_row {
                    continue;
                }
                let line_len = snapshot.line_len(line_start.row);
                let line_end = text::Point::new(*row, line_len);
                let line_text: String = snapshot.text_for_range(line_start..line_end).collect();
                if let Some(name) = extract_test_fn_name(&line_text)
                    && let Some(status) = statuses.get(name)
                {
                    updates.push((*buffer_id, *row, *status));
                }
            }
        }
        if updates.is_empty() {
            return;
        }
        for (buffer_id, row, status) in updates {
            self.runnables.set_task_status((buffer_id, row), status);
        }
        cx.notify();
    }

    /// Sets the last result of the tests whose names nest by the calls around them, as in
    /// `describe("cart", () => { it("adds") })`. `status_for` gets the names from the outermost in.
    pub fn apply_test_statuses_by_titles(
        &mut self,
        status_for: impl Fn(&[String]) -> Option<RunnableTaskStatus>,
        cx: &mut Context<Self>,
    ) {
        let multi_buffer = self.buffer.read(cx);
        let mut updates = Vec::new();
        for (buffer_id, (version, rows)) in &self.runnables.runnables {
            let Some(buffer) = multi_buffer.buffer(*buffer_id) else {
                continue;
            };
            let snapshot = buffer.read(cx).snapshot();
            // Rows and columns are those of the version they were computed for.
            if snapshot.version().changed_since(version) {
                continue;
            }
            let mut ends = Vec::new();
            let mut names = Vec::new();
            for (row, tasks) in rows {
                while ends
                    .last()
                    .is_some_and(|end| *end <= tasks.context_range.start)
                {
                    ends.pop();
                    names.pop();
                }
                let line_end = text::Point::new(*row, snapshot.line_len(*row));
                let line: String = snapshot
                    .text_for_range(text::Point::new(*row, 0)..line_end)
                    .collect();
                let Some(title) = extract_quoted_title(&line, tasks.column as usize) else {
                    continue;
                };
                ends.push(tasks.context_range.end);
                names.push(title.to_string());
                if let Some(status) = status_for(&names) {
                    updates.push(((*buffer_id, *row), status));
                }
            }
        }
        if updates.is_empty() {
            return;
        }
        for (key, status) in updates {
            self.runnables.set_task_status(key, status);
        }
        cx.notify();
    }

    pub(crate) fn runnable_task_key_for_display_row(
        &self,
        display_row: DisplayRow,
        snapshot: &EditorSnapshot,
    ) -> Option<(BufferId, BufferRow)> {
        let multibuffer_row =
            MultiBufferRow(DisplayPoint::new(display_row, 0).to_point(&snapshot).row);
        let (buffer_snapshot, range) = snapshot
            .buffer_snapshot()
            .buffer_line_for_row(multibuffer_row)?;
        Some((buffer_snapshot.remote_id(), range.start.row))
    }

    pub(crate) fn runnable_task_key_for_offset(
        &self,
        buffer_id: BufferId,
        offset: BufferOffset,
    ) -> Option<(BufferId, BufferRow)> {
        self.runnables.task_key_for_offset(buffer_id, offset)
    }

    pub fn task_context(&self, window: &mut Window, cx: &mut App) -> Task<Option<TaskContext>> {
        let Some(project) = self.project.clone() else {
            return Task::ready(None);
        };
        let (selection, buffer, editor_snapshot) = {
            let selection = self.selections.newest_adjusted(&self.display_snapshot(cx));
            let Some((buffer, _)) = self
                .buffer()
                .read(cx)
                .point_to_buffer_offset(selection.start, cx)
            else {
                return Task::ready(None);
            };
            let snapshot = self.snapshot(window, cx);
            (selection, buffer, snapshot)
        };
        let selection_range = selection.range();
        let Some((_, range)) = editor_snapshot
            .display_snapshot
            .buffer_snapshot()
            .anchor_range_to_buffer_anchor_range(
                editor_snapshot
                    .display_snapshot
                    .buffer_snapshot()
                    .anchor_after(selection_range.start)
                    ..editor_snapshot
                        .display_snapshot
                        .buffer_snapshot()
                        .anchor_before(selection_range.end),
            )
        else {
            return Task::ready(None);
        };
        let location = Location { buffer, range };
        let captured_variables = {
            let mut variables = TaskVariables::default();
            let buffer = location.buffer.read(cx);
            let buffer_id = buffer.remote_id();
            let snapshot = buffer.snapshot();
            let starting_point = location.range.start.to_point(&snapshot);
            let starting_offset = starting_point.to_offset(&snapshot);
            for (_, tasks) in self
                .runnables
                .runnables
                .get(&buffer_id)
                .into_iter()
                .flat_map(|(_, tasks)| tasks.range(0..starting_point.row + 1))
            {
                if !tasks
                    .context_range
                    .contains(&crate::BufferOffset(starting_offset))
                {
                    continue;
                }
                for (capture_name, value) in tasks.extra_variables.iter() {
                    variables.insert(
                        VariableName::Custom(capture_name.to_owned().into()),
                        value.clone(),
                    );
                }
            }
            variables
        };

        let task = project.update(cx, |project, cx| {
            project.task_store().update(cx, |task_store, cx| {
                task_store.task_context_for_location(captured_variables, location, cx)
            })
        });
        cx.background_spawn(async move { task.await.ok().flatten() })
    }

    pub fn lsp_task_sources(
        &self,
        visible_only: bool,
        skip_cached: bool,
        cx: &mut Context<Self>,
    ) -> HashMap<LanguageServerName, Vec<BufferId>> {
        if !self.lsp_data_enabled() {
            return HashMap::default();
        }
        let buffers = if visible_only {
            self.visible_buffers(cx)
                .into_iter()
                .filter(|buffer| self.is_lsp_relevant(buffer.read(cx).file(), cx))
                .collect()
        } else {
            self.buffer().read(cx).all_buffers()
        };

        let lsp_settings = &ProjectSettings::get_global(cx).lsp;

        buffers
            .into_iter()
            .filter_map(|buffer| {
                let lsp_tasks_source = buffer
                    .read(cx)
                    .language()?
                    .context_provider()?
                    .lsp_task_source()?;
                if lsp_settings
                    .get(&lsp_tasks_source)
                    .is_none_or(|s| s.enable_lsp_tasks)
                {
                    let buffer_id = buffer.read(cx).remote_id();
                    if skip_cached
                        && self
                            .runnables
                            .has_cached(buffer_id, &buffer.read(cx).version())
                    {
                        None
                    } else {
                        Some((lsp_tasks_source, buffer_id))
                    }
                } else {
                    None
                }
            })
            .fold(
                HashMap::default(),
                |mut acc, (lsp_task_source, buffer_id)| {
                    acc.entry(lsp_task_source)
                        .or_insert_with(Vec::new)
                        .push(buffer_id);
                    acc
                },
            )
    }

    pub fn find_enclosing_node_task(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<Buffer>, u32, Arc<RunnableTasks>)> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let anchor = self.selections.newest_anchor().head();
        let (anchor, buffer_snapshot) = snapshot.anchor_to_buffer_anchor(anchor)?;
        let offset = anchor.to_offset(buffer_snapshot);

        let layer = buffer_snapshot.syntax_layer_at(offset)?;
        let mut cursor = layer.node().walk();

        while cursor.goto_first_child_for_byte(offset).is_some() {
            if cursor.node().end_byte() == offset {
                cursor.goto_next_sibling();
            }
        }

        // Ascend to the smallest ancestor that contains the range and has a task.
        loop {
            let node = cursor.node();
            let node_range = node.byte_range();
            let symbol_start_row = buffer_snapshot.offset_to_point(node.start_byte()).row;

            // Check if this node contains our offset
            if node_range.start <= offset && node_range.end >= offset {
                // If it contains offset, check for task
                if let Some(tasks) = self
                    .runnables
                    .runnables
                    .get(&buffer_snapshot.remote_id())
                    .and_then(|(_, tasks)| tasks.get(&symbol_start_row))
                {
                    let buffer = self.buffer.read(cx).buffer(buffer_snapshot.remote_id())?;
                    return Some((buffer, symbol_start_row, Arc::new(tasks.to_owned())));
                }
            }

            if !cursor.goto_parent() {
                break;
            }
        }
        None
    }

    pub(crate) fn render_run_indicator(
        &self,
        _style: &EditorStyle,
        is_active: bool,
        active_breakpoint: Option<Anchor>,
        task_status: Option<RunnableTaskStatus>,
        row: DisplayRow,
        cx: &mut Context<Self>,
    ) -> IconButton {
        let custom_button = self.gutter_run_button_at(row, cx);
        let task_status = custom_button
            .as_ref()
            .map_or(task_status, |button| button.status);
        let (icon, color) = match task_status {
            Some(RunnableTaskStatus::Running) => (ui::IconName::PlayFilled, Color::Accent),
            Some(RunnableTaskStatus::Passed) => (ui::IconName::Check, Color::Success),
            Some(RunnableTaskStatus::Failed) => (ui::IconName::XCircle, Color::Error),
            None => (ui::IconName::PlayFilled, Color::Success),
        };

        let button = IconButton::new(("run_indicator", row.0 as usize), icon)
            .shape(ui::IconButtonShape::Square)
            .icon_size(IconSize::XSmall)
            .icon_color(color)
            .toggle_state(is_active);
        let button = match custom_button {
            Some(custom_button) => button
                .aria_label(custom_button.tooltip.clone())
                .tooltip(Tooltip::text(custom_button.tooltip))
                .on_click(move |_, window, cx| (custom_button.on_click)(window, cx)),
            None => button.on_click(cx.listener(move |editor, e: &ClickEvent, window, cx| {
                let quick_launch = match e {
                    ClickEvent::Keyboard(_) => true,
                    ClickEvent::Mouse(e) => e.down.button == MouseButton::Left,
                    ClickEvent::Touch(_) => true,
                };

                window.focus(&editor.focus_handle(cx), cx);
                editor.toggle_code_actions(
                    &ToggleCodeActions {
                        deployed_from: Some(CodeActionSource::RunMenu(row)),
                        quick_launch,
                    },
                    window,
                    cx,
                );
            })),
        };
        button.on_right_click(cx.listener(move |editor, event: &ClickEvent, window, cx| {
            editor.set_gutter_context_menu(row, active_breakpoint, event.position(), window, cx);
        }))
    }

    /// Inserts tasks keyed by a row of `snapshot`, the snapshot the row was computed against.
    pub(crate) fn insert_runnables(
        &mut self,
        snapshot: &MultiBufferSnapshot,
        (buffer_id, row): (BufferId, BufferRow),
        new_tasks: RunnableTasks,
        cx: &App,
    ) {
        if self.buffer.read(cx).buffer(buffer_id).is_none() {
            return;
        }
        // The buffer may have changed since the row was computed.
        let Some(buffer) = snapshot.buffer_for_id(buffer_id) else {
            return;
        };
        let (version, tasks) = self.runnables.runnables.entry(buffer_id).or_default();
        if version.changed_since(buffer.version()) {
            return;
        }
        // Stored rows share one version: rows computed before an edit give way to newer ones.
        if !tasks.is_empty() && buffer.has_edits_since(version) {
            tasks.clear();
        }
        *version = buffer.version().clone();
        tasks.insert(row, new_tasks);
    }

    fn runnable_rows(
        project: Entity<Project>,
        snapshot: MultiBufferSnapshot,
        prefer_lsp: bool,
        runnable_ranges: Vec<(Range<Anchor>, language::RunnableRange)>,
        cx: AsyncWindowContext,
    ) -> Task<Vec<((BufferId, BufferRow), RunnableTasks)>> {
        cx.spawn(async move |cx| {
            let mut runnable_rows = Vec::with_capacity(runnable_ranges.len());
            let mut listed_tasks = HashMap::default();
            for (run_range, runnable) in runnable_ranges {
                // Injections give one buffer runnables of several languages.
                let (buffer_id, language) = (runnable.buffer_id, &runnable.runnable.language);
                let listed_tasks = match listed_tasks.entry((buffer_id, language.id())) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let Ok(tasks) =
                            cx.update(|_, cx| Self::list_tasks(&project, buffer_id, language, cx))
                        else {
                            continue;
                        };
                        entry.insert(tasks.await)
                    }
                };
                let mut tasks = Self::templates_with_tags(listed_tasks, &runnable.runnable.tags);

                if prefer_lsp {
                    tasks.retain(|(task_kind, _)| {
                        !matches!(task_kind, TaskSourceKind::Language { .. })
                    });
                }
                if tasks.is_empty() {
                    continue;
                }

                let point = run_range.start.to_point(&snapshot);
                let Some(row) = snapshot
                    .buffer_line_for_row(MultiBufferRow(point.row))
                    .map(|(_, range)| range.start.row)
                else {
                    continue;
                };

                let context_range =
                    BufferOffset(runnable.full_range.start)..BufferOffset(runnable.full_range.end);
                runnable_rows.push((
                    (runnable.buffer_id, row),
                    RunnableTasks {
                        templates: tasks,
                        offset: run_range.start,
                        context_range,
                        column: point.column,
                        extra_variables: runnable.extra_captures,
                    },
                ));
            }
            runnable_rows
        })
    }

    fn list_tasks(
        project: &Entity<Project>,
        buffer_id: BufferId,
        language: &Arc<Language>,
        cx: &mut App,
    ) -> Task<Vec<(TaskSourceKind, TaskTemplate)>> {
        let (inventory, worktree_id, buffer) = project.read_with(cx, |project, cx| {
            let buffer = project.buffer_for_id(buffer_id, cx);
            let worktree_id = buffer
                .as_ref()
                .and_then(|buffer| buffer.read(cx).file())
                .map(|file| file.worktree_id(cx));

            (
                project.task_store().read(cx).task_inventory().cloned(),
                worktree_id,
                buffer,
            )
        });
        let Some(inventory) = inventory else {
            return Task::ready(Vec::new());
        };
        let language = Some(language.clone());
        inventory.update(cx, |inventory, cx| {
            inventory.list_tasks(buffer, language, worktree_id, cx)
        })
    }

    fn templates_with_tags(
        listed_tasks: &[(TaskSourceKind, TaskTemplate)],
        tags: &[RunnableTag],
    ) -> Vec<(TaskSourceKind, TaskTemplate)> {
        let mut templates_with_tags = tags
            .iter()
            .flat_map(|RunnableTag(tag)| {
                listed_tasks.iter().filter(move |(_, template)| {
                    template.tags.iter().any(|source_tag| source_tag == tag)
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        templates_with_tags.sort_by_key(|(kind, _)| kind.to_owned());

        if let Some((leading_tag_source, _)) = templates_with_tags.first() {
            // Strongest source wins; if we have worktree tag binding, prefer that to
            // global and language bindings;
            // if we have a global binding, prefer that to language binding.
            let first_mismatch = templates_with_tags
                .iter()
                .position(|(tag_source, _)| tag_source != leading_tag_source);
            if let Some(index) = first_mismatch {
                templates_with_tags.truncate(index);
            }
        }

        templates_with_tags
    }

    fn find_closest_task(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<Buffer>, u32, Arc<RunnableTasks>)> {
        let cursor_row = self
            .selections
            .newest_adjusted(&self.display_snapshot(cx))
            .head()
            .row;

        let ((buffer_id, row), tasks) = self
            .runnables
            .runnables
            .iter()
            .flat_map(|(buffer_id, (_, tasks))| {
                tasks.iter().map(|(row, tasks)| ((*buffer_id, *row), tasks))
            })
            .min_by_key(|((_, row), _)| cursor_row.abs_diff(*row))?;

        let buffer = self.buffer.read(cx).buffer(buffer_id)?;
        let tasks = Arc::new(tasks.to_owned());
        Some((buffer, row, tasks))
    }
}

fn go_rewrite_subtest_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_whitespace() {
            out.push('_');
        } else if ch.is_control() {
            let quoted = format!("{ch:?}");
            if let Some(inner) = quoted
                .strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
            {
                out.push_str(inner);
            } else {
                out.push_str(&quoted);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unescape_go_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn extract_go_subtest_name(line: &str) -> Option<String> {
    let run_idx = line.find(".Run(")?;
    let prefix = line[..run_idx].trim();
    if prefix.is_empty() || prefix.contains("//") {
        return None;
    }
    let after = line[run_idx + ".Run(".len()..].trim_start();
    let mut chars = after.char_indices();
    let (_, quote) = chars.next()?;
    let raw = match quote {
        '"' => {
            let mut escaped = false;
            let mut end = None;
            for (idx, ch) in chars {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    end = Some(idx);
                    break;
                }
            }
            unescape_go_string(&after[1..end?])
        }
        '`' => {
            let end = after[1..].find('`')?;
            after[1..1 + end].to_string()
        }
        _ => return None,
    };
    Some(go_rewrite_subtest_name(&raw))
}

fn count_go_brace_delta(line: &str, in_block_comment: &mut bool, in_raw_string: &mut bool) -> i32 {
    let mut delta = 0;
    let mut chars = line.chars().peekable();
    let mut in_string = false;
    let mut in_rune = false;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if *in_block_comment {
            if ch == '*' && chars.peek() == Some(&'/') {
                chars.next();
                *in_block_comment = false;
            }
            continue;
        }
        if *in_raw_string {
            if ch == '`' {
                *in_raw_string = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if in_rune {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '\'' {
                in_rune = false;
            }
            continue;
        }
        match ch {
            '/' if chars.peek() == Some(&'/') => break,
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                *in_block_comment = true;
            }
            '`' => *in_raw_string = true,
            '"' => in_string = true,
            '\'' => in_rune = true,
            '{' => delta += 1,
            '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

/// The text of the string literal whose content starts at `column`.
fn extract_quoted_title(line: &str, column: usize) -> Option<&str> {
    let quote = line.get(..column)?.chars().next_back()?;
    if !matches!(quote, '"' | '\'' | '`') {
        return None;
    }
    let text = line.get(column..)?;
    let mut escaped = false;
    let end = text.find(|character| {
        let ends = character == quote && !escaped;
        escaped = character == '\\' && !escaped;
        ends
    })?;
    text.get(..end)
}

fn extract_test_fn_name(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix("func ") {
        let end = rest.find(|ch: char| !ch.is_alphanumeric() && ch != '_')?;
        let name = &rest[..end];
        if !name.is_empty() && rest[end..].trim_start().starts_with('(') {
            return Some(name);
        }
    }
    let rust_rest = trimmed
        .strip_prefix("pub fn ")
        .or_else(|| trimmed.strip_prefix("async fn "))
        .or_else(|| trimmed.strip_prefix("fn "));
    if let Some(rest) = rust_rest {
        let end = rest.find(|ch: char| !ch.is_alphanumeric() && ch != '_')?;
        let name = &rest[..end];
        if !name.is_empty() && rest[end..].trim_start().starts_with('(') {
            return Some(name);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::{sync::Arc, time::Duration};

    use futures::StreamExt as _;
    use gpui::{AppContext as _, Entity, Task, TestAppContext};
    use indoc::indoc;
    use language::{ContextProvider, FakeLspAdapter, markdown_lang};
    use languages::rust_lang;
    use lsp::LanguageServerName;
    use multi_buffer::{MultiBuffer, PathKey};
    use project::{
        FakeFs, Project, ProjectPath,
        lsp_store::lsp_ext_command::{
            CargoRunnableArgs, Runnable, RunnableArgs, ShellRunnableArgs,
        },
    };
    use serde_json::json;
    use task::{TaskTemplate, TaskTemplates};
    use text::Point;
    use util::path;
    use util::rel_path::rel_path;

    use crate::{
        Editor, UPDATE_DEBOUNCE, editor_tests::init_test, scroll::scroll_amount::ScrollAmount,
        test::build_editor_with_project,
    };

    const FAKE_LSP_NAME: &str = "the-fake-language-server";

    struct TestRustContextProvider;

    impl ContextProvider for TestRustContextProvider {
        fn associated_tasks(
            &self,
            _: Option<Entity<language::Buffer>>,
            _: &gpui::App,
        ) -> Task<Option<TaskTemplates>> {
            Task::ready(Some(TaskTemplates(vec![
                TaskTemplate {
                    label: "Run main".into(),
                    command: "cargo".into(),
                    args: vec!["run".into()],
                    tags: vec!["rust-main".into()],
                    ..TaskTemplate::default()
                },
                TaskTemplate {
                    label: "Run test".into(),
                    command: "cargo".into(),
                    args: vec!["test".into()],
                    tags: vec!["rust-test".into()],
                    ..TaskTemplate::default()
                },
            ])))
        }
    }

    struct TestRustContextProviderWithLsp;

    impl ContextProvider for TestRustContextProviderWithLsp {
        fn associated_tasks(
            &self,
            _: Option<Entity<language::Buffer>>,
            _: &gpui::App,
        ) -> Task<Option<TaskTemplates>> {
            Task::ready(Some(TaskTemplates(vec![TaskTemplate {
                label: "Run test".into(),
                command: "cargo".into(),
                args: vec!["test".into()],
                tags: vec!["rust-test".into()],
                ..TaskTemplate::default()
            }])))
        }

        fn lsp_task_source(&self) -> Option<LanguageServerName> {
            Some(LanguageServerName::new_static(FAKE_LSP_NAME))
        }
    }

    struct PerFileContextProvider(&'static [&'static str], Arc<AtomicUsize>);

    impl ContextProvider for PerFileContextProvider {
        fn associated_tasks(
            &self,
            buffer: Option<Entity<language::Buffer>>,
            cx: &gpui::App,
        ) -> Task<Option<TaskTemplates>> {
            self.1.fetch_add(1, Ordering::Relaxed);
            let file = buffer.unwrap().read(cx).file().unwrap().file_name(cx);
            let templates = self.0.iter().map(|tag| TaskTemplate {
                label: format!("{tag} {file}"),
                command: "run".into(),
                tags: vec![tag.to_string()],
                ..TaskTemplate::default()
            });
            Task::ready(Some(TaskTemplates(templates.collect())))
        }
    }

    fn rust_lang_with_task_context() -> Arc<language::Language> {
        Arc::new(
            Arc::try_unwrap(rust_lang())
                .unwrap()
                .with_context_provider(Some(Arc::new(TestRustContextProvider))),
        )
    }

    fn rust_lang_with_lsp_task_context() -> Arc<language::Language> {
        Arc::new(
            Arc::try_unwrap(rust_lang())
                .unwrap()
                .with_context_provider(Some(Arc::new(TestRustContextProviderWithLsp))),
        )
    }

    fn collect_runnable_labels(
        editor: &Editor,
    ) -> Vec<(text::BufferId, language::BufferRow, Vec<String>)> {
        let mut result = editor
            .runnables
            .runnables
            .iter()
            .flat_map(|(buffer_id, (_, tasks))| {
                tasks.iter().map(move |(row, runnable_tasks)| {
                    let mut labels: Vec<String> = runnable_tasks
                        .templates
                        .iter()
                        .map(|(_, template)| template.label.clone())
                        .collect();
                    labels.sort();
                    (*buffer_id, *row, labels)
                })
            })
            .collect::<Vec<_>>();
        result.sort_by_key(|(id, row, _)| (*id, *row));
        result
    }

    #[gpui::test]
    async fn test_multi_buffer_runnables_on_scroll(cx: &mut TestAppContext) {
        init_test(cx, |_| {});

        let padding_lines = 50;
        let mut first_rs = String::from("fn main() {\n    println!(\"hello\");\n}\n");
        for _ in 0..padding_lines {
            first_rs.push_str("//\n");
        }
        let test_one_row = 3 + padding_lines as u32 + 1;
        first_rs.push_str("#[test]\nfn test_one() {\n    assert!(true);\n}\n");

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/project"),
            json!({
                "first.rs": first_rs,
                "second.rs": indoc! {"
                    #[test]
                    fn test_two() {
                        assert!(true);
                    }

                    #[test]
                    fn test_three() {
                        assert!(true);
                    }
                "},
            }),
        )
        .await;

        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(rust_lang_with_task_context());

        let buffer_1 = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/project/first.rs"), cx)
            })
            .await
            .unwrap();
        let buffer_2 = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/project/second.rs"), cx)
            })
            .await
            .unwrap();

        let buffer_1_id = buffer_1.read_with(cx, |buffer, _| buffer.remote_id());
        let buffer_2_id = buffer_2.read_with(cx, |buffer, _| buffer.remote_id());

        let multi_buffer = cx.new(|cx| {
            let mut multi_buffer = MultiBuffer::new(language::Capability::ReadWrite);
            let end = buffer_1.read(cx).max_point();
            multi_buffer.set_excerpts_for_path(
                PathKey::sorted(0),
                buffer_1.clone(),
                [Point::new(0, 0)..end],
                0,
                cx,
            );
            multi_buffer.set_excerpts_for_path(
                PathKey::sorted(1),
                buffer_2.clone(),
                [Point::new(0, 0)..Point::new(8, 1)],
                0,
                cx,
            );
            multi_buffer
        });

        let editor = cx.add_window(|window, cx| {
            Editor::for_multibuffer(multi_buffer, Some(project.clone()), window, cx)
        });
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.executor().run_until_parked();

        // Clear stale data from startup events, then refresh.
        // first.rs is long enough that second.rs is below the ~47-line viewport.
        editor
            .update(cx, |editor, window, cx| {
                editor.clear_runnables(None);
                editor.refresh_runnables(None, window, cx);
            })
            .unwrap();
        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();
        assert_eq!(
            editor
                .update(cx, |editor, _, _| collect_runnable_labels(editor))
                .unwrap(),
            vec![(buffer_1_id, 0, vec!["Run main".to_string()])],
            "Only fn main from first.rs should be visible before scrolling"
        );

        // Scroll down to bring second.rs excerpts into view.
        editor
            .update(cx, |editor, window, cx| {
                editor.scroll_screen(&ScrollAmount::Page(1.0), window, cx);
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.executor().run_until_parked();

        let after_scroll = editor
            .update(cx, |editor, _, _| collect_runnable_labels(editor))
            .unwrap();
        assert_eq!(
            after_scroll,
            vec![
                (buffer_1_id, 0, vec!["Run main".to_string()]),
                (buffer_1_id, test_one_row, vec!["Run test".to_string()]),
                (buffer_2_id, 1, vec!["Run test".to_string()]),
                (buffer_2_id, 6, vec!["Run test".to_string()]),
            ],
            "Tree-sitter should detect both #[test] fns in second.rs after scroll"
        );

        // Edit second.rs to invalidate its cache; first.rs data should persist.
        buffer_2.update(cx, |buffer, cx| {
            buffer.edit([(0..0, "// added comment\n")], None, cx);
        });
        editor
            .update(cx, |editor, window, cx| {
                editor.scroll_screen(&ScrollAmount::Page(-1.0), window, cx);
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.executor().run_until_parked();

        assert_eq!(
            editor
                .update(cx, |editor, _, _| collect_runnable_labels(editor))
                .unwrap(),
            vec![
                (buffer_1_id, 0, vec!["Run main".to_string()]),
                (buffer_1_id, test_one_row, vec!["Run test".to_string()]),
            ],
            "first.rs runnables should survive an edit to second.rs"
        );
    }

    #[gpui::test]
    async fn test_runnables_use_tasks_of_their_buffer_and_language(cx: &mut TestAppContext) {
        init_test(cx, |_| {});

        let text = "# Heading\n\n```rust\nfn main() {}\n#[test]\nfn test_one() {}\n```\n";
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), json!({ "a.md": text, "b.md": text }))
            .await;

        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        let listings = Arc::new(AtomicUsize::new(0));
        let rust_tasks = PerFileContextProvider(&["rust-main", "rust-test"], listings.clone());
        language_registry.add(Arc::new(
            Arc::try_unwrap(rust_lang())
                .unwrap()
                .with_context_provider(Some(Arc::new(rust_tasks))),
        ));
        let markdown_tasks = PerFileContextProvider(&["md-heading"], listings.clone());
        language_registry.add(Arc::new(
            Arc::try_unwrap(markdown_lang())
                .unwrap()
                .with_runnable_query("((atx_heading) @run (#set! tag md-heading))")
                .unwrap()
                .with_context_provider(Some(Arc::new(markdown_tasks))),
        ));

        let multi_buffer = cx.new(|_| MultiBuffer::new(language::Capability::ReadWrite));
        let mut expected = Vec::new();
        for (index, file) in ["a.md", "b.md"].into_iter().enumerate() {
            let path = format!("{}/{file}", path!("/project"));
            let buffer = project
                .update(cx, |project, cx| project.open_local_buffer(path, cx))
                .await
                .unwrap();
            let id = buffer.read_with(cx, |buffer, _| buffer.remote_id());
            expected.extend([
                (id, 0, vec![format!("md-heading {file}")]),
                (id, 3, vec![format!("rust-main {file}")]),
                (id, 5, vec![format!("rust-test {file}")]),
            ]);
            multi_buffer.update(cx, |multi_buffer, cx| {
                let range = Point::new(0, 0)..buffer.read(cx).max_point();
                let key = PathKey::sorted(index as u64);
                multi_buffer.set_excerpts_for_path(key, buffer, [range], 0, cx);
            });
        }

        let editor = cx.add_window(|window, cx| {
            Editor::for_multibuffer(multi_buffer, Some(project.clone()), window, cx)
        });
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.executor().run_until_parked();

        let labels = editor.update(cx, |editor, _, _| collect_runnable_labels(editor));
        assert_eq!(labels.unwrap(), expected);

        listings.store(0, Ordering::Relaxed);
        editor
            .update(cx, |editor, window, cx| {
                editor.refresh_runnables(None, window, cx)
            })
            .unwrap();
        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();
        assert_eq!(
            listings.load(Ordering::Relaxed),
            4,
            "tasks should be listed once per buffer and language"
        );
    }

    #[gpui::test]
    async fn test_lsp_runnables_removed_after_edit(cx: &mut TestAppContext) {
        init_test(cx, |_| {});

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/project"),
            json!({
                "main.rs": indoc! {"
                    #[test]
                    fn test_one() {
                        assert!(true);
                    }

                    fn helper() {}
                "},
            }),
        )
        .await;

        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(rust_lang_with_lsp_task_context());

        let mut fake_servers = language_registry.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                name: FAKE_LSP_NAME,
                ..FakeLspAdapter::default()
            },
        );

        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/project/main.rs"), cx)
            })
            .await
            .unwrap();

        let buffer_id = buffer.read_with(cx, |buffer, _| buffer.remote_id());

        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));
        let editor = cx.add_window(|window, cx| {
            build_editor_with_project(project.clone(), multi_buffer, window, cx)
        });

        let fake_server = fake_servers.next().await.expect("fake LSP server");

        use project::lsp_store::lsp_ext_command::Runnables;
        fake_server.set_request_handler::<Runnables, _, _>(move |params, _| async move {
            let text = params.text_document.uri.path().to_string();
            if text.contains("main.rs") {
                let uri = lsp::Uri::from_file_path(path!("/project/main.rs")).expect("valid uri");
                Ok(vec![Runnable {
                    label: "LSP test_one".into(),
                    location: Some(lsp::LocationLink {
                        origin_selection_range: None,
                        target_uri: uri,
                        target_range: lsp::Range::new(
                            lsp::Position::new(0, 0),
                            lsp::Position::new(3, 1),
                        ),
                        target_selection_range: lsp::Range::new(
                            lsp::Position::new(0, 0),
                            lsp::Position::new(3, 1),
                        ),
                    }),
                    args: RunnableArgs::Cargo(CargoRunnableArgs {
                        environment: Default::default(),
                        cwd: path!("/project").into(),
                        override_cargo: None,
                        workspace_root: None,
                        cargo_args: vec!["test".into(), "test_one".into()],
                        executable_args: Vec::new(),
                    }),
                }])
            } else {
                Ok(Vec::new())
            }
        });

        // Trigger a refresh to pick up both tree-sitter and LSP runnables.
        editor
            .update(cx, |editor, window, cx| {
                editor.refresh_runnables(None, window, cx);
            })
            .expect("editor update");
        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();

        let labels = editor
            .update(cx, |editor, _, _| collect_runnable_labels(editor))
            .expect("editor update");
        assert_eq!(
            labels,
            vec![(buffer_id, 0, vec!["LSP test_one".to_string()]),],
            "LSP runnables should appear for #[test] fn"
        );

        // Remove `#[test]` attribute so the function is no longer a test.
        buffer.update(cx, |buffer, cx| {
            let test_attr_end = buffer.text().find("\nfn test_one").expect("find fn");
            buffer.edit([(0..test_attr_end, "")], None, cx);
        });

        // Also update the LSP handler to return no runnables.
        fake_server
            .set_request_handler::<Runnables, _, _>(move |_, _| async move { Ok(Vec::new()) });

        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();

        let labels = editor
            .update(cx, |editor, _, _| collect_runnable_labels(editor))
            .expect("editor update");
        assert_eq!(
            labels,
            Vec::<(text::BufferId, language::BufferRow, Vec<String>)>::new(),
            "Runnables should be removed after #[test] is deleted and LSP returns empty"
        );
    }

    #[gpui::test]
    async fn test_no_runnables_for_unsaved_buffer(cx: &mut TestAppContext) {
        init_test(cx, |_| {});

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;

        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(rust_lang_with_task_context());

        let rust_language = language_registry.language_for_name("Rust").await.unwrap();
        let buffer = cx.new(|cx| {
            let mut buffer = language::Buffer::local(
                indoc! {"
                    fn main() {
                        println!(\"hello\");
                    }

                    #[test]
                    fn test_one() {
                        assert!(true);
                    }
                "},
                cx,
            );
            buffer.set_language(Some(rust_language), cx);
            buffer
        });

        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));
        let editor = cx.add_window(|window, cx| {
            build_editor_with_project(project.clone(), multi_buffer, window, cx)
        });

        editor
            .update(cx, |editor, window, cx| {
                editor.refresh_runnables(None, window, cx);
            })
            .expect("editor update");
        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();

        let labels = editor
            .update(cx, |editor, _, _| collect_runnable_labels(editor))
            .expect("editor update");
        assert_eq!(
            labels,
            Vec::<(text::BufferId, language::BufferRow, Vec<String>)>::new(),
            "No runnables should appear for an unsaved buffer without a file on disk"
        );

        let worktree_id = project.update(cx, |project, cx| {
            project
                .worktrees(cx)
                .next()
                .expect("worktree")
                .read(cx)
                .id()
        });
        project
            .update(cx, |project, cx| {
                project.save_buffer_as(
                    buffer.clone(),
                    ProjectPath {
                        worktree_id,
                        path: rel_path("main.rs").into(),
                    },
                    cx,
                )
            })
            .await
            .expect("save buffer as");

        editor
            .update(cx, |editor, window, cx| {
                editor.refresh_runnables(None, window, cx);
            })
            .expect("editor update");
        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();

        let labels = editor
            .update(cx, |editor, _, _| collect_runnable_labels(editor))
            .expect("editor update");
        assert!(
            !labels.is_empty(),
            "Runnables should appear after the buffer is saved to disk"
        );
    }

    // Verifies that a shell runnable from rust-analyzer produces
    // a task template that uses the shell program and args.
    #[gpui::test]
    async fn test_shell_runnable_produces_correct_task_template(cx: &mut TestAppContext) {
        init_test(cx, |_| {});

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/project"),
            json!({
                "main.rs": indoc! {"
                    #[test]
                    fn test_one() {
                        assert!(true);
                    }
                "},
            }),
        )
        .await;

        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(rust_lang_with_lsp_task_context());

        let mut fake_servers = language_registry.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                name: FAKE_LSP_NAME,
                ..FakeLspAdapter::default()
            },
        );

        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/project/main.rs"), cx)
            })
            .await
            .unwrap();

        let buffer_id = buffer.read_with(cx, |buffer, _| buffer.remote_id());

        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));
        let editor = cx.add_window(|window, cx| {
            build_editor_with_project(project.clone(), multi_buffer, window, cx)
        });

        let fake_server = fake_servers.next().await.expect("fake LSP server");

        use project::lsp_store::lsp_ext_command::Runnables;
        fake_server.set_request_handler::<Runnables, _, _>(move |params, _| async move {
            let text = params.text_document.uri.path().to_string();
            if text.contains("main.rs") {
                let uri = lsp::Uri::from_file_path(path!("/project/main.rs")).expect("valid uri");
                Ok(vec![Runnable {
                    label: "nextest test_one".into(),
                    location: Some(lsp::LocationLink {
                        origin_selection_range: None,
                        target_uri: uri,
                        target_range: lsp::Range::new(
                            lsp::Position::new(0, 0),
                            lsp::Position::new(3, 1),
                        ),
                        target_selection_range: lsp::Range::new(
                            lsp::Position::new(0, 0),
                            lsp::Position::new(3, 1),
                        ),
                    }),
                    args: RunnableArgs::Shell(ShellRunnableArgs {
                        environment: Default::default(),
                        cwd: path!("/project").into(),
                        program: "cargo".into(),
                        args: vec![
                            "nextest".into(),
                            "run".into(),
                            "--package".into(),
                            "my-crate".into(),
                            "--lib".into(),
                            "--".into(),
                            "test_one".into(),
                            "--exact".into(),
                        ],
                    }),
                }])
            } else {
                Ok(Vec::new())
            }
        });

        editor
            .update(cx, |editor, window, cx| {
                editor.refresh_runnables(None, window, cx);
            })
            .expect("editor update");
        cx.executor().advance_clock(UPDATE_DEBOUNCE);
        cx.executor().run_until_parked();

        let labels = editor
            .update(cx, |editor, _, _| collect_runnable_labels(editor))
            .expect("editor update");
        assert_eq!(
            labels,
            vec![(buffer_id, 0, vec!["nextest test_one".to_string()])],
            "shell runnable should appear for #[test] fn"
        );

        let templates = editor
            .update(cx, |editor, _, _| {
                editor
                    .runnables
                    .runnables
                    .iter()
                    .flat_map(|(_, (_, tasks))| {
                        tasks.values().flat_map(|runnable_tasks| {
                            runnable_tasks
                                .templates
                                .iter()
                                .map(|(_, template)| {
                                    (
                                        template.label.clone(),
                                        template.command.clone(),
                                        template.args.clone(),
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .expect("editor update");

        let (label, command, args) = templates
            .iter()
            .find(|(label, _, _)| label == "nextest test_one")
            .expect("shell runnable task template should exist");
        assert_eq!(label, "nextest test_one");
        assert_eq!(command, "cargo");
        assert_eq!(
            args,
            &[
                "nextest",
                "run",
                "--package",
                "my-crate",
                "--lib",
                "--",
                "test_one",
                "--exact",
            ],
            "shell runnable should preserve program args"
        );
    }

    #[test]
    fn extracts_go_and_rust_test_function_names() {
        assert_eq!(
            super::extract_test_fn_name("func TestAdd(t *testing.T) {"),
            Some("TestAdd")
        );
        assert_eq!(
            super::extract_test_fn_name("    fn my_test() {"),
            Some("my_test")
        );
        assert_eq!(
            super::extract_test_fn_name("    async fn my_async_test() {"),
            Some("my_async_test")
        );
        assert_eq!(super::extract_test_fn_name("let x = 1;"), None);
    }

    #[test]
    fn rewrites_and_extracts_go_subtest_names() {
        assert_eq!(
            super::extract_go_subtest_name(r#"    t.Run("plain label", func(t *testing.T) {"#),
            Some("plain_label".to_string())
        );
        assert_eq!(
            super::extract_go_subtest_name(
                r#"    t.Run("with \"quotes\" here", func(t *testing.T) {"#
            ),
            Some("with_\"quotes\"_here".to_string())
        );
        assert_eq!(
            super::extract_go_subtest_name("    t.Run(`raw subtest`, func(t *testing.T) {"),
            Some("raw_subtest".to_string())
        );
        assert_eq!(
            super::extract_go_subtest_name(r#"    // t.Run("commented", func(t *testing.T) {"#),
            None
        );
    }

    #[gpui::test]
    async fn applies_statuses_by_the_titles_of_nested_calls(cx: &mut TestAppContext) {
        use crate::{EditorMode, RunnableTaskStatus, RunnableTasks};
        use collections::HashMap;
        use gpui::VisualTestContext;
        use multi_buffer::BufferOffset;

        init_test(cx, |_| {});
        let text = indoc! {r#"
            describe('cart', () => {
              it("adds \"one\"", () => {});
            });
            it(`adds "one"`, () => {});
        "#};
        let end_of_suite = text.find("});\nit(").expect("suite") + 3;
        let test_start = text.find("it(").expect("test");
        let buffer = cx.new(|cx| language::Buffer::local(text, cx));
        let (buffer_id, version) =
            buffer.read_with(cx, |buffer, _| (buffer.remote_id(), buffer.version()));
        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
        let editor = cx.add_window(|window, cx| {
            Editor::new(EditorMode::full(), multi_buffer, None, window, cx)
        });
        let cx = &mut VisualTestContext::from_window(editor.into(), cx);

        editor
            .update(cx, |editor, _, cx| {
                for (row, column, range) in [
                    (0, 10, 0..end_of_suite),
                    (1, 6, test_start..test_start + 28),
                    (3, 4, end_of_suite + 1..text.len() - 1),
                ] {
                    editor.runnables.insert(
                        buffer_id,
                        row,
                        version.clone(),
                        RunnableTasks {
                            templates: Vec::new(),
                            offset: multi_buffer::Anchor::Min,
                            column,
                            extra_variables: HashMap::default(),
                            context_range: BufferOffset(range.start)..BufferOffset(range.end),
                        },
                    );
                }
                editor.apply_test_statuses_by_titles(
                    |names| match names {
                        [suite] if suite == "cart" => Some(RunnableTaskStatus::Failed),
                        [suite, test] if suite == "cart" && test == r#"adds \"one\""# => {
                            Some(RunnableTaskStatus::Failed)
                        }
                        [test] if test == r#"adds "one""# => Some(RunnableTaskStatus::Passed),
                        _ => None,
                    },
                    cx,
                );
                for (row, status) in [
                    (0, RunnableTaskStatus::Failed),
                    (1, RunnableTaskStatus::Failed),
                    (3, RunnableTaskStatus::Passed),
                ] {
                    assert_eq!(editor.runnable_task_status(buffer_id, row), Some(status));
                }
            })
            .expect("editor update");
    }

    #[gpui::test]
    async fn applies_go_subtest_statuses_to_parent_and_subtest_rows(cx: &mut TestAppContext) {
        use crate::{EditorMode, RunnableTaskStatus, RunnableTasks};
        use collections::HashMap;
        use gpui::VisualTestContext;
        use multi_buffer::BufferOffset;
        use std::collections::BTreeMap;

        init_test(cx, |_| {});
        let text = indoc! {r#"
            package main

            import "testing"

            func TestFormatLabel(t *testing.T) {
                t.Run("plain label", func(t *testing.T) {
                    if "a" != "a" {
                        t.Fatal("fail")
                    }
                })
                t.Run("with error", func(t *testing.T) {
                    t.Fatal("boom")
                })
            }
        "#};
        let buffer = cx.new(|cx| language::Buffer::local(text, cx));
        let buffer_id = buffer.read_with(cx, |buffer, _| buffer.remote_id());
        let buffer_version = buffer.read_with(cx, |buffer, _| buffer.version());
        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
        let editor = cx.add_window(|window, cx| {
            Editor::new(EditorMode::full(), multi_buffer, None, window, cx)
        });
        let cx = &mut VisualTestContext::from_window(editor.into(), cx);

        editor
            .update(cx, |editor, _, cx| {
                for row in [4, 5, 10] {
                    let tasks = RunnableTasks {
                        templates: Vec::new(),
                        offset: multi_buffer::Anchor::Min,
                        column: 0,
                        extra_variables: HashMap::default(),
                        context_range: BufferOffset(0)..BufferOffset(0),
                    };
                    editor
                        .runnables
                        .runnables
                        .entry(buffer_id)
                        .or_insert_with(|| (buffer_version.clone(), BTreeMap::new()))
                        .1
                        .insert(row, tasks);
                }

                let mut statuses = HashMap::default();
                statuses.insert("TestFormatLabel".to_string(), RunnableTaskStatus::Failed);
                statuses.insert(
                    "TestFormatLabel/plain_label".to_string(),
                    RunnableTaskStatus::Passed,
                );
                statuses.insert(
                    "TestFormatLabel/with_error".to_string(),
                    RunnableTaskStatus::Failed,
                );
                editor.apply_test_statuses_by_name(&statuses, cx);

                assert_eq!(
                    editor.runnable_task_status(buffer_id, 4),
                    Some(RunnableTaskStatus::Failed)
                );
                assert_eq!(
                    editor.runnable_task_status(buffer_id, 5),
                    Some(RunnableTaskStatus::Passed)
                );
                assert_eq!(
                    editor.runnable_task_status(buffer_id, 10),
                    Some(RunnableTaskStatus::Failed)
                );
            })
            .expect("editor update");
    }
}
