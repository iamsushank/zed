use std::{
    cmp::Ordering,
    collections::BTreeMap,
    path::Path,
    pin::pin,
    sync::{Arc, LazyLock},
};

use anyhow::Context as _;
use collections::HashSet;
use db::kvp::KeyValueStore;
use editor::Editor;
use file_icons::FileIcons;
use futures::StreamExt as _;
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Pixels, ScrollHandle, Subscription, Task, WeakEntity, Window, actions, px,
};
use language::{Buffer, BufferSnapshot, Language, Point};
use project::{
    Project, ProjectPath,
    search::{SearchQuery, SearchResult, SearchScope},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use text::ToPoint as _;
use ui::{
    Icon, IconButton, IconName, IconSize, Label, LabelCommon, LabelSize, ListItem, ListItemSpacing,
    Tooltip, prelude::*,
};
use util::{ResultExt as _, paths::PathMatcher};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    todo_panel,
    [
        /// Toggles focus on the TODO tool window.
        ToggleFocus,
    ]
);

const TODO_PANEL_KEY: &str = "TodoPanel";
const TODO_SEARCH_REGEX: &str = r"\b(TODO|FIXME)\b";
const MAX_TODO_ITEMS: usize = 10_000;
const MAX_PREVIEW_CHARS: usize = 500;
const CHUNK_SIZE: usize = 256;

static TODO_REGEX: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\b(TODO|FIXME)\b").log_err());

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<TodoPanel>(window, cx);
        });
    })
    .detach();
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoTab {
    #[default]
    Project,
    CurrentFile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoKind {
    Todo,
    Fixme,
}

impl TodoKind {
    fn from_matched_text(text: &str) -> Option<Self> {
        if text.eq_ignore_ascii_case("TODO") {
            Some(Self::Todo)
        } else if text.eq_ignore_ascii_case("FIXME") {
            Some(Self::Fixme)
        } else {
            None
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Todo => Color::Info,
            Self::Fixme => Color::Error,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItem {
    pub project_path: ProjectPath,
    pub dir_label: String,
    pub file_name: String,
    pub row: u32,
    pub column: u32,
    pub keyword: String,
    pub kind: TodoKind,
    pub rest_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoFileGroup {
    pub key: String,
    pub dir_label: String,
    pub relative_dir: String,
    pub file_name: String,
    pub project_path: ProjectPath,
    pub items: Vec<TodoItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoDirGroup {
    pub dir_label: String,
    pub files: Vec<TodoFileGroup>,
    pub item_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockCommentMarkers {
    start: Arc<str>,
    end: Arc<str>,
    continuation_prefix: Arc<str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CommentSyntax {
    line_prefixes: Vec<Arc<str>>,
    block_comments: Vec<BlockCommentMarkers>,
}

impl CommentSyntax {
    fn from_language(language: &Language) -> Option<Self> {
        let config = language.config();
        let line_prefixes = config.line_comments.clone();
        let mut block_comments = Vec::new();
        for block in [&config.block_comment, &config.documentation_comment]
            .into_iter()
            .flatten()
        {
            if !block.start.is_empty() {
                block_comments.push(BlockCommentMarkers {
                    start: block.start.clone(),
                    end: block.end.clone(),
                    continuation_prefix: block.prefix.clone(),
                });
            }
        }
        if line_prefixes.is_empty() && block_comments.is_empty() {
            None
        } else {
            Some(Self {
                line_prefixes,
                block_comments,
            })
        }
    }
}

fn has_comment_opener(line_prefix: &str, opener: &str) -> bool {
    if opener.is_empty() {
        return false;
    }
    line_prefix.match_indices(opener).any(|(byte_index, _)| {
        // Require start-of-line or preceding whitespace to avoid matching `//` inside URLs.
        line_prefix[..byte_index]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
    })
}

fn is_in_comment(line_prefix: &str, syntax: Option<&CommentSyntax>) -> bool {
    let Some(syntax) = syntax else {
        return true;
    };
    if syntax
        .line_prefixes
        .iter()
        .any(|prefix| has_comment_opener(line_prefix, prefix))
    {
        return true;
    }
    for block in &syntax.block_comments {
        if let Some(open_index) = line_prefix.rfind(block.start.as_ref()) {
            let preceded_by_boundary = line_prefix[..open_index]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace);
            let after_open = &line_prefix[open_index + block.start.len()..];
            let closed_before_match =
                !block.end.is_empty() && after_open.contains(block.end.as_ref());
            if preceded_by_boundary && !closed_before_match {
                return true;
            }
        }
        let trimmed_continuation = block.continuation_prefix.trim();
        if !trimmed_continuation.is_empty()
            && line_prefix.trim_start().starts_with(trimmed_continuation)
        {
            return true;
        }
    }
    false
}

fn clean_todo_text(text: &str) -> String {
    let trimmed = text.trim_end();
    let without_close = ["*/", "-->", "-}", "*)", "\"\"\"", "'''"]
        .into_iter()
        .find_map(|closer| trimmed.strip_suffix(closer))
        .unwrap_or(trimmed)
        .trim_end();
    let mut char_indices = without_close.char_indices();
    if let Some((cutoff, _)) = char_indices.nth(MAX_PREVIEW_CHARS) {
        without_close[..cutoff].to_string()
    } else {
        without_close.to_string()
    }
}

fn item_count_label(count: usize) -> String {
    if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

fn file_group_key(project_path: &ProjectPath) -> String {
    format!(
        "{}:{}",
        project_path.worktree_id.to_usize(),
        project_path.path.as_unix_str()
    )
}

fn split_dir_and_file(
    project_path: &ProjectPath,
    worktree_root_name: Option<&str>,
    include_root_prefix: bool,
) -> (String, String, String) {
    let file_name = project_path
        .path
        .file_name()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| project_path.path.as_unix_str().to_string());
    let relative_dir = project_path
        .path
        .parent()
        .map(|parent| parent.as_unix_str().to_string())
        .unwrap_or_default();
    let dir_label = match (
        include_root_prefix,
        worktree_root_name,
        relative_dir.is_empty(),
    ) {
        (true, Some(root), false) => format!("{root}/{relative_dir}"),
        (true, Some(root), true) | (false, Some(root), true) => root.to_string(),
        (_, None, true) => ".".to_string(),
        (_, _, false) => relative_dir.clone(),
    };
    (dir_label, relative_dir, file_name)
}

fn sort_items(items: &mut [TodoItem]) {
    items.sort_by(|left, right| {
        left.row
            .cmp(&right.row)
            .then_with(|| left.column.cmp(&right.column))
            .then_with(|| left.keyword.cmp(&right.keyword))
    });
}

fn group_items(
    items: Vec<TodoItem>,
    relative_dirs: &BTreeMap<String, String>,
) -> Vec<TodoDirGroup> {
    let mut dirs: BTreeMap<String, BTreeMap<String, TodoFileGroup>> = BTreeMap::new();
    for item in items {
        let key = file_group_key(&item.project_path);
        let dir_entry = dirs.entry(item.dir_label.clone()).or_default();
        let file_entry = dir_entry
            .entry(key.clone())
            .or_insert_with(|| TodoFileGroup {
                relative_dir: relative_dirs.get(&key).cloned().unwrap_or_default(),
                key,
                dir_label: item.dir_label.clone(),
                file_name: item.file_name.clone(),
                project_path: item.project_path.clone(),
                items: Vec::new(),
            });
        file_entry.items.push(item);
    }

    let mut groups = Vec::with_capacity(dirs.len());
    for (dir_label, files_map) in dirs {
        let mut files: Vec<TodoFileGroup> = files_map
            .into_values()
            .map(|mut file_group| {
                sort_items(&mut file_group.items);
                file_group
            })
            .collect();
        files.sort_by(|left, right| {
            left.file_name
                .cmp(&right.file_name)
                .then_with(|| left.key.cmp(&right.key))
        });
        let item_count = files.iter().map(|file_group| file_group.items.len()).sum();
        groups.push(TodoDirGroup {
            dir_label,
            files,
            item_count,
        });
    }
    groups.sort_by(|left, right| left.dir_label.cmp(&right.dir_label));
    groups
}

fn flatten_files(dir_groups: &[TodoDirGroup]) -> Vec<&TodoFileGroup> {
    let mut files: Vec<&TodoFileGroup> = dir_groups
        .iter()
        .flat_map(|dir_group| dir_group.files.iter())
        .collect();
    files.sort_by(|left, right| match left.file_name.cmp(&right.file_name) {
        Ordering::Equal => left.dir_label.cmp(&right.dir_label),
        other => other,
    });
    files
}

fn line_text(snapshot: &BufferSnapshot, row: u32) -> String {
    let line_end = snapshot.line_len(row);
    snapshot
        .text_for_range(Point::new(row, 0)..Point::new(row, line_end))
        .collect()
}

fn extract_items_from_ranges(
    project_path: &ProjectPath,
    dir_label: &str,
    file_name: &str,
    snapshot: &BufferSnapshot,
    ranges: &[std::ops::Range<text::Anchor>],
    remaining_limit: usize,
) -> (Vec<TodoItem>, bool) {
    let mut items = Vec::new();
    let mut limit_hit = false;
    let mut cached_row: Option<(u32, String)> = None;

    for range in ranges {
        if items.len() >= remaining_limit {
            limit_hit = true;
            break;
        }
        let start = range.start.to_point(snapshot);
        let end = range.end.to_point(snapshot);
        if start.row != end.row {
            continue;
        }
        let row = start.row;
        let line = match &cached_row {
            Some((cached, text)) if *cached == row => text.as_str(),
            _ => {
                cached_row = Some((row, line_text(snapshot, row)));
                cached_row.as_ref().map_or("", |(_, text)| text.as_str())
            }
        };
        let start_col = start.column as usize;
        let end_col = end.column as usize;
        let (Some(prefix), Some(matched), Some(suffix)) = (
            line.get(..start_col),
            line.get(start_col..end_col),
            line.get(end_col..),
        ) else {
            continue;
        };
        let Some(kind) = TodoKind::from_matched_text(matched) else {
            continue;
        };
        let syntax = snapshot
            .language_at(start)
            .and_then(|language| CommentSyntax::from_language(language));
        if !is_in_comment(prefix, syntax.as_ref()) {
            continue;
        }
        items.push(TodoItem {
            project_path: project_path.clone(),
            dir_label: dir_label.to_string(),
            file_name: file_name.to_string(),
            row,
            column: start.column,
            keyword: matched.to_string(),
            kind,
            rest_text: clean_todo_text(suffix),
        });
    }
    (items, limit_hit)
}

fn scan_snapshot_in_memory(
    project_path: &ProjectPath,
    dir_label: &str,
    file_name: &str,
    snapshot: &BufferSnapshot,
    max_items: usize,
) -> (Vec<TodoItem>, bool) {
    let Some(regex) = TODO_REGEX.as_ref() else {
        return (Vec::new(), false);
    };
    let mut items = Vec::new();
    let mut limit_hit = false;
    let last_row = snapshot.max_point().row;
    for row in 0..=last_row {
        let line = line_text(snapshot, row);
        for found in regex.find_iter(&line) {
            if items.len() >= max_items {
                limit_hit = true;
                return (items, limit_hit);
            }
            let start_col = found.start();
            let end_col = found.end();
            let (Some(prefix), Some(matched), Some(suffix)) = (
                line.get(..start_col),
                line.get(start_col..end_col),
                line.get(end_col..),
            ) else {
                continue;
            };
            let Some(kind) = TodoKind::from_matched_text(matched) else {
                continue;
            };
            let point = Point::new(row, start_col as u32);
            let syntax = snapshot
                .language_at(point)
                .and_then(|language| CommentSyntax::from_language(language));
            if !is_in_comment(prefix, syntax.as_ref()) {
                continue;
            }
            items.push(TodoItem {
                project_path: project_path.clone(),
                dir_label: dir_label.to_string(),
                file_name: file_name.to_string(),
                row,
                column: point.column,
                keyword: matched.to_string(),
                kind,
                rest_text: clean_todo_text(suffix),
            });
        }
    }
    (items, limit_hit)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SerializedTodoPanel {
    tab: Option<TodoTab>,
    group_by_directory: Option<bool>,
}

pub struct TodoPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    tab: TodoTab,
    group_by_directory: bool,
    is_visible: bool,
    height: Pixels,
    scroll_handle: ScrollHandle,
    project_groups: Vec<TodoDirGroup>,
    project_item_count: usize,
    project_limit_hit: bool,
    has_scanned_project: bool,
    is_scanning_project: bool,
    project_scan_generation: u64,
    project_scan_task: Option<Task<()>>,
    current_file_path: Option<ProjectPath>,
    current_file_name: Option<String>,
    current_file_groups: Vec<TodoDirGroup>,
    current_file_item_count: usize,
    current_file_limit_hit: bool,
    collapsed_dirs: HashSet<String>,
    collapsed_files: HashSet<String>,
    pending_serialization: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl TodoPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        let serialized_panel = match workspace
            .read_with(&cx, |workspace, _| Self::serialization_key(workspace))
            .ok()
            .flatten()
        {
            Some(serialization_key) => {
                let kvp = cx.update(|_, cx| KeyValueStore::global(cx))?;
                cx.background_spawn(async move { kvp.read_kvp(&serialization_key) })
                    .await
                    .context("loading todo panel")
                    .log_err()
                    .flatten()
                    .map(|panel| serde_json::from_str::<SerializedTodoPanel>(&panel))
                    .transpose()
                    .log_err()
                    .flatten()
            }
            None => None,
        };

        workspace.update_in(&mut cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let workspace_handle = workspace.weak_handle();
            cx.new(|cx| {
                Self::new(
                    workspace_handle,
                    project,
                    serialized_panel.as_ref(),
                    window,
                    cx,
                )
            })
        })
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        serialized: Option<&SerializedTodoPanel>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let workspace_subscription = workspace
            .upgrade()
            .map(|workspace| {
                cx.subscribe(&workspace, |this, _, event, cx| {
                    if matches!(event, workspace::Event::ActiveItemChanged)
                        && this.is_visible
                        && this.tab == TodoTab::CurrentFile
                    {
                        this.scan_current_file(cx);
                    }
                })
            })
            .into_iter()
            .collect();

        Self {
            focus_handle,
            workspace,
            project,
            tab: serialized.and_then(|state| state.tab).unwrap_or_default(),
            group_by_directory: serialized
                .and_then(|state| state.group_by_directory)
                .unwrap_or(true),
            is_visible: false,
            height: px(240.),
            scroll_handle: ScrollHandle::new(),
            project_groups: Vec::new(),
            project_item_count: 0,
            project_limit_hit: false,
            has_scanned_project: false,
            is_scanning_project: false,
            project_scan_generation: 0,
            project_scan_task: None,
            current_file_path: None,
            current_file_name: None,
            current_file_groups: Vec::new(),
            current_file_item_count: 0,
            current_file_limit_hit: false,
            collapsed_dirs: HashSet::default(),
            collapsed_files: HashSet::default(),
            pending_serialization: Task::ready(()),
            _subscriptions: workspace_subscription,
        }
    }

    fn serialization_key(workspace: &Workspace) -> Option<String> {
        workspace
            .database_id()
            .map(|id| i64::from(id).to_string())
            .or_else(|| workspace.session_id())
            .map(|id| format!("{TODO_PANEL_KEY}-{id:?}"))
    }

    fn serialize(&mut self, cx: &mut Context<Self>) {
        let Some(serialization_key) = self
            .workspace
            .read_with(cx, |workspace, _| Self::serialization_key(workspace))
            .ok()
            .flatten()
        else {
            return;
        };
        let state = SerializedTodoPanel {
            tab: Some(self.tab),
            group_by_directory: Some(self.group_by_directory),
        };
        let kvp = KeyValueStore::global(cx);
        self.pending_serialization = cx.background_spawn(async move {
            let result: anyhow::Result<()> = async {
                kvp.write_kvp(serialization_key, serde_json::to_string(&state)?)
                    .await?;
                Ok(())
            }
            .await;
            result.log_err();
        });
    }

    pub fn tab(&self) -> TodoTab {
        self.tab
    }

    pub fn group_by_directory(&self) -> bool {
        self.group_by_directory
    }

    pub fn is_scanning_project(&self) -> bool {
        self.is_scanning_project
    }

    pub fn project_scan_generation(&self) -> u64 {
        self.project_scan_generation
    }

    pub fn project_groups(&self) -> &[TodoDirGroup] {
        &self.project_groups
    }

    pub fn current_file_groups(&self) -> &[TodoDirGroup] {
        &self.current_file_groups
    }

    pub fn set_tab(&mut self, tab: TodoTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.serialize(cx);
        if self.is_visible {
            match tab {
                TodoTab::Project => {
                    if !self.has_scanned_project && !self.is_scanning_project {
                        self.scan_project(cx);
                    }
                }
                TodoTab::CurrentFile => {
                    self.scan_current_file(cx);
                }
            }
        }
        cx.notify();
    }

    pub fn toggle_group_by_directory(&mut self, cx: &mut Context<Self>) {
        self.group_by_directory = !self.group_by_directory;
        self.serialize(cx);
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            TodoTab::Project => self.scan_project(cx),
            TodoTab::CurrentFile => self.scan_current_file(cx),
        }
    }

    pub fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed_dirs.clear();
        self.collapsed_files.clear();
        cx.notify();
    }

    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let groups = match self.tab {
            TodoTab::Project => &self.project_groups,
            TodoTab::CurrentFile => &self.current_file_groups,
        };
        self.collapsed_dirs.clear();
        self.collapsed_files.clear();
        for dir_group in groups {
            self.collapsed_dirs.insert(dir_group.dir_label.clone());
            for file_group in &dir_group.files {
                self.collapsed_files.insert(file_group.key.clone());
            }
        }
        cx.notify();
    }

    fn toggle_dir(&mut self, dir_label: &str, cx: &mut Context<Self>) {
        if !self.collapsed_dirs.remove(dir_label) {
            self.collapsed_dirs.insert(dir_label.to_string());
        }
        cx.notify();
    }

    fn toggle_file(&mut self, file_key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_files.remove(file_key) {
            self.collapsed_files.insert(file_key.to_string());
        }
        cx.notify();
    }

    fn project_path_metadata(
        project: &Entity<Project>,
        project_path: &ProjectPath,
        cx: &App,
    ) -> (String, String, String) {
        let project_ref = project.read(cx);
        let include_root_prefix = project_ref.visible_worktrees(cx).count() > 1;
        let root_name = project_ref
            .worktree_for_id(project_path.worktree_id, cx)
            .map(|worktree| worktree.read(cx).root_name_str().to_string());
        split_dir_and_file(project_path, root_name.as_deref(), include_root_prefix)
    }

    fn active_buffer_and_path(&self, cx: &App) -> Option<(Entity<Buffer>, ProjectPath)> {
        let workspace = self.workspace.upgrade()?;
        let editor = workspace.read(cx).active_item_as::<Editor>(cx)?;
        let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
        let project_path = {
            let file = buffer.read(cx).file()?;
            ProjectPath {
                worktree_id: file.worktree_id(cx),
                path: file.path().clone(),
            }
        };
        Some((buffer, project_path))
    }

    pub fn scan_current_file(&mut self, cx: &mut Context<Self>) {
        let Some((buffer, project_path)) = self.active_buffer_and_path(cx) else {
            self.current_file_path = None;
            self.current_file_name = None;
            self.current_file_groups.clear();
            self.current_file_item_count = 0;
            self.current_file_limit_hit = false;
            cx.notify();
            return;
        };

        let (dir_label, relative_dir, file_name) =
            Self::project_path_metadata(&self.project, &project_path, cx);
        let snapshot = buffer.read(cx).snapshot();
        let (items, limit_hit) = scan_snapshot_in_memory(
            &project_path,
            &dir_label,
            &file_name,
            &snapshot,
            MAX_TODO_ITEMS,
        );
        let mut relative_dirs = BTreeMap::new();
        relative_dirs.insert(file_group_key(&project_path), relative_dir);
        self.current_file_item_count = items.len();
        self.current_file_groups = group_items(items, &relative_dirs);
        self.current_file_limit_hit = limit_hit;
        self.current_file_path = Some(project_path);
        self.current_file_name = Some(file_name);
        cx.notify();
    }

    pub fn scan_project(&mut self, cx: &mut Context<Self>) {
        self.project_scan_generation = self.project_scan_generation.wrapping_add(1);
        let generation = self.project_scan_generation;
        // Drop any previous scan task immediately so its SearchResults handle is cancelled.
        self.project_scan_task = None;

        let query = match SearchQuery::regex(
            TODO_SEARCH_REGEX,
            false,
            false,
            false,
            false,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            SearchScope::Project {
                skip_symlinks: false,
            },
        ) {
            Ok(query) => query,
            Err(error) => {
                log::error!("failed to build TODO search query: {error}");
                self.is_scanning_project = false;
                cx.notify();
                return;
            }
        };

        let search_results = self
            .project
            .update(cx, |project, cx| project.search(query, cx));
        let project = self.project.clone();
        self.is_scanning_project = true;
        cx.notify();

        self.project_scan_task = Some(cx.spawn(async move |this, cx| {
            let task_handle = search_results.task_handle;
            let mut stream = pin!(search_results.rx.ready_chunks(CHUNK_SIZE));
            let mut items = Vec::new();
            let mut relative_dirs = BTreeMap::new();
            let mut limit_hit = false;

            while let Some(chunk) = stream.next().await {
                if limit_hit {
                    break;
                }
                let mut buffers_with_ranges = Vec::new();
                for result in chunk {
                    match result {
                        SearchResult::Buffer { buffer, ranges } => {
                            buffers_with_ranges.push((buffer, ranges));
                        }
                        SearchResult::LimitReached => {
                            limit_hit = true;
                        }
                        SearchResult::WaitingForScan | SearchResult::Searching => {}
                    }
                }
                if buffers_with_ranges.is_empty() {
                    continue;
                }

                let project_for_chunk = project.clone();
                let extracted = cx.update(|cx| {
                    let mut chunk_items = Vec::new();
                    let mut chunk_dirs = Vec::new();
                    let mut chunk_limit_hit = false;
                    let mut remaining = MAX_TODO_ITEMS.saturating_sub(items.len());
                    for (buffer, ranges) in buffers_with_ranges {
                        if remaining == 0 {
                            chunk_limit_hit = true;
                            break;
                        }
                        let Some(file) = buffer.read(cx).file() else {
                            continue;
                        };
                        let project_path = ProjectPath {
                            worktree_id: file.worktree_id(cx),
                            path: file.path().clone(),
                        };
                        let (dir_label, relative_dir, file_name) =
                            Self::project_path_metadata(&project_for_chunk, &project_path, cx);
                        let snapshot = buffer.read(cx).snapshot();
                        let (file_items, hit_limit) = extract_items_from_ranges(
                            &project_path,
                            &dir_label,
                            &file_name,
                            &snapshot,
                            &ranges,
                            remaining,
                        );
                        remaining = remaining.saturating_sub(file_items.len());
                        if hit_limit {
                            chunk_limit_hit = true;
                        }
                        if !file_items.is_empty() {
                            chunk_dirs.push((file_group_key(&project_path), relative_dir));
                            chunk_items.extend(file_items);
                        }
                    }
                    (chunk_items, chunk_dirs, chunk_limit_hit)
                });

                let (chunk_items, chunk_dirs, chunk_limit_hit) = extracted;
                for (key, relative_dir) in chunk_dirs {
                    relative_dirs.insert(key, relative_dir);
                }
                items.extend(chunk_items);
                limit_hit |= chunk_limit_hit;
            }

            drop(task_handle);
            let grouped = group_items(items, &relative_dirs);
            let total_count: usize = grouped.iter().map(|group| group.item_count).sum();

            this.update(cx, |this, cx| {
                if this.project_scan_generation != generation {
                    return;
                }
                this.project_groups = grouped;
                this.project_item_count = total_count;
                this.project_limit_hit = limit_hit;
                this.has_scanned_project = true;
                this.is_scanning_project = false;
                this.project_scan_task = None;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn open_todo(&mut self, item: TodoItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let point = Point::new(item.row, item.column);
        let open_task = workspace.update(cx, |workspace, cx| {
            workspace.open_path(item.project_path, None, true, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let opened_item = open_task.await?;
            if let Some(editor) = opened_item.downcast::<Editor>() {
                editor
                    .downgrade()
                    .update_in(cx, |editor, window, cx| {
                        editor.go_to_singleton_buffer_point(point, window, cx);
                    })
                    .log_err();
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let group_by_directory = self.group_by_directory;
        v_flex()
            .id("todo-panel-toolbar")
            .flex_none()
            .h_full()
            .px_1()
            .py_1()
            .gap_1()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .child(
                IconButton::new("todo-refresh", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .aria_label("Refresh TODOs")
                    .tooltip(Tooltip::text("Refresh"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh(cx);
                    })),
            )
            .child(
                IconButton::new("todo-expand-all", IconName::ExpandVertical)
                    .icon_size(IconSize::Small)
                    .aria_label("Expand All")
                    .tooltip(Tooltip::text("Expand All"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expand_all(cx);
                    })),
            )
            .child(
                IconButton::new("todo-collapse-all", IconName::ListCollapse)
                    .icon_size(IconSize::Small)
                    .aria_label("Collapse All")
                    .tooltip(Tooltip::text("Collapse All"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.collapse_all(cx);
                    })),
            )
            .child(
                IconButton::new("todo-group-by-directory", IconName::ListTree)
                    .icon_size(IconSize::Small)
                    .toggle_state(group_by_directory)
                    .aria_label("Group by Directory")
                    .tooltip(Tooltip::text("Group by Directory"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_group_by_directory(cx);
                    })),
            )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.tab;
        let project_count = (self.project_item_count > 0).then_some(self.project_item_count);
        let file_count = (self.current_file_item_count > 0).then_some(self.current_file_item_count);
        let current_file_name = self.current_file_name.as_deref();

        h_flex()
            .h(px(32.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(self.render_tab(
                "todo-tab-project",
                "Project",
                None,
                project_count,
                TodoTab::Project,
                active_tab,
                cx,
            ))
            .child(self.render_tab(
                "todo-tab-current-file",
                "Current File",
                current_file_name,
                file_count,
                TodoTab::CurrentFile,
                active_tab,
                cx,
            ))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tab(
        &self,
        id: &'static str,
        label: &'static str,
        detail: Option<&str>,
        count: Option<usize>,
        tab: TodoTab,
        active_tab: TodoTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = tab == active_tab;
        h_flex()
            .id(id)
            .cursor_pointer()
            .px_2()
            .py_0p5()
            .gap_1()
            .rounded_md()
            .when(active, |this| this.bg(cx.theme().colors().element_selected))
            .when(!active, |this| {
                this.hover(|style| style.bg(cx.theme().colors().element_hover))
            })
            .child(Label::new(label).color(if active { Color::Default } else { Color::Muted }))
            .when_some(detail, |this, detail| {
                this.child(
                    Label::new(detail.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .when_some(count, |this, count| {
                this.child(
                    Label::new(count.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_tab(tab, cx);
            }))
    }

    fn render_file_group(
        &self,
        file_group: &TodoFileGroup,
        indent_level: usize,
        show_relative_dir: bool,
        index_prefix: usize,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let mut elements = Vec::new();
        let is_collapsed = self.collapsed_files.contains(&file_group.key);
        let chevron = if is_collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        let file_icon = FileIcons::get_icon(Path::new(&file_group.file_name), cx)
            .map(|icon_path| {
                Icon::from_path(icon_path)
                    .size(IconSize::Small)
                    .into_any_element()
            })
            .unwrap_or_else(|| {
                Icon::new(IconName::File)
                    .size(IconSize::Small)
                    .color(Color::Muted)
                    .into_any_element()
            });
        let file_key_for_click = file_group.key.clone();

        elements.push(
            ListItem::new(("todo-file", index_prefix))
                .inset(true)
                .spacing(ListItemSpacing::Dense)
                .indent_level(indent_level)
                .start_slot(
                    h_flex()
                        .gap_1()
                        .child(
                            Icon::new(chevron)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(file_icon),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .overflow_hidden()
                        .child(Label::new(file_group.file_name.clone()))
                        .when(
                            show_relative_dir && !file_group.relative_dir.is_empty(),
                            |this| {
                                this.child(
                                    Label::new(file_group.relative_dir.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                            },
                        )
                        .child(
                            Label::new(item_count_label(file_group.items.len()))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_file(&file_key_for_click, cx);
                }))
                .into_any_element(),
        );

        if is_collapsed {
            return elements;
        }

        let item_indent = indent_level + 1;
        let indent_px = px(item_indent as f32 * 12.);
        for (item_index, item) in file_group.items.iter().enumerate() {
            let item_for_click = item.clone();
            let keyword_color = item.kind.color().color(cx);
            let location = format!("{}:{}", item.row + 1, item.column + 1);
            elements.push(
                h_flex()
                    .id(("todo-item", index_prefix * 10_000 + item_index))
                    .w_full()
                    .min_w_0()
                    .pl(indent_px + px(4.))
                    .pr_2()
                    .py_0p5()
                    .gap_2()
                    .rounded_sm()
                    .overflow_hidden()
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
                    .active(|style| style.bg(cx.theme().colors().ghost_element_active))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(keyword_color)
                                    .child(item.keyword.clone()),
                            )
                            .when(!item.rest_text.is_empty(), |this| {
                                this.child(
                                    div()
                                        .debug_selector(|| "todo-item-text".to_string())
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_color(cx.theme().colors().text)
                                        .child(item.rest_text.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(|| "todo-item-location".to_string())
                            .flex_none()
                            .child(
                                Label::new(location)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_todo(item_for_click.clone(), window, cx);
                    }))
                    .into_any_element(),
            );
        }

        elements
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let groups = match self.tab {
            TodoTab::Project => &self.project_groups,
            TodoTab::CurrentFile => &self.current_file_groups,
        };
        if groups.is_empty() {
            return Vec::new();
        }

        let mut elements = Vec::new();
        if self.group_by_directory {
            let mut file_counter = 0usize;
            for (dir_index, dir_group) in groups.iter().enumerate() {
                let is_collapsed = self.collapsed_dirs.contains(&dir_group.dir_label);
                let chevron = if is_collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                };
                let folder_icon = if is_collapsed {
                    IconName::Folder
                } else {
                    IconName::FolderOpen
                };
                let dir_label_for_click = dir_group.dir_label.clone();

                elements.push(
                    ListItem::new(("todo-dir", dir_index))
                        .inset(true)
                        .spacing(ListItemSpacing::Dense)
                        .start_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Icon::new(chevron)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Icon::new(folder_icon)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .overflow_hidden()
                                .child(Label::new(dir_group.dir_label.clone()).truncate())
                                .child(
                                    Label::new(item_count_label(dir_group.item_count))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_dir(&dir_label_for_click, cx);
                        }))
                        .into_any_element(),
                );

                if !is_collapsed {
                    for file_group in &dir_group.files {
                        elements.extend(self.render_file_group(
                            file_group,
                            1,
                            false,
                            file_counter,
                            cx,
                        ));
                        file_counter += 1;
                    }
                }
            }
        } else {
            for (file_index, file_group) in flatten_files(groups).into_iter().enumerate() {
                elements.extend(self.render_file_group(file_group, 0, true, file_index, cx));
            }
        }
        elements
    }
}

impl Focusable for TodoPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for TodoPanel {}

impl Render for TodoPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let limit_hit = match self.tab {
            TodoTab::Project => self.project_limit_hit,
            TodoTab::CurrentFile => self.current_file_limit_hit,
        };
        let tree_rows = self.render_tree(cx);
        let empty_message = match self.tab {
            TodoTab::Project if self.is_scanning_project => Some("Scanning for TODO items…"),
            TodoTab::Project if !self.has_scanned_project => Some("No TODO items found"),
            TodoTab::Project => Some("No TODO items found"),
            TodoTab::CurrentFile if self.current_file_path.is_none() => Some("No file is open"),
            TodoTab::CurrentFile => Some("No TODO items in the current file"),
        };

        h_flex()
            .id("todo-panel")
            .debug_selector(|| "todo-panel-root".to_string())
            .key_context("TodoPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.render_tabs(cx))
                    .when(limit_hit, |this| {
                        this.child(
                            div()
                                .px_3()
                                .py_1()
                                .border_b_1()
                                .border_color(cx.theme().colors().border)
                                .child(
                                    Label::new("Too many matches; showing the first 10,000.")
                                        .size(LabelSize::Small)
                                        .color(Color::Warning),
                                ),
                        )
                    })
                    .child(
                        v_flex()
                            .id("todo-panel-list")
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .when(tree_rows.is_empty(), |this| {
                                this.when_some(empty_message, |this, message| {
                                    this.child(
                                        div().px_3().py_2().child(
                                            Label::new(message)
                                                .color(Color::Muted)
                                                .size(LabelSize::Small),
                                        ),
                                    )
                                })
                            })
                            .children(tree_rows),
                    ),
            )
    }
}

impl Panel for TodoPanel {
    fn persistent_name() -> &'static str {
        "TodoPanel"
    }

    fn panel_key() -> &'static str {
        "todo_panel"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        self.height
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.is_visible = active;
        if active {
            match self.tab {
                TodoTab::Project => {
                    if !self.has_scanned_project && !self.is_scanning_project {
                        self.scan_project(cx);
                    }
                }
                TodoTab::CurrentFile => self.scan_current_file(cx),
            }
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::ListTodo)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("TODO")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn activation_priority(&self) -> u32 {
        13
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};
    use project::Fs as _;
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::Path;
    use util::{path, rel_path::rel_path};
    use workspace::AppState;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            init(cx);
        });
    }

    async fn create_panel(
        project: &Entity<Project>,
        cx: &mut TestAppContext,
    ) -> (WindowHandle<Workspace>, Entity<TodoPanel>) {
        let app_state = cx.update(AppState::test);
        let window = cx.add_window(|window, cx| {
            Workspace::new(None, project.clone(), app_state.clone(), window, cx)
        });
        let panel = window
            .update(cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let workspace_handle = workspace.weak_handle();
                let panel =
                    cx.new(|cx| TodoPanel::new(workspace_handle, project, None, window, cx));
                workspace.add_panel(panel.clone(), window, cx);
                panel
            })
            .expect("failed to create todo panel");
        (window, panel)
    }

    fn rust_comment_syntax() -> CommentSyntax {
        CommentSyntax {
            line_prefixes: vec![Arc::from("//")],
            block_comments: vec![BlockCommentMarkers {
                start: Arc::from("/*"),
                end: Arc::from("*/"),
                continuation_prefix: Arc::from("*"),
            }],
        }
    }

    #[test]
    fn test_todo_regex_case_insensitive_and_word_boundary() {
        let regex = TODO_REGEX.as_ref().expect("regex compiles");
        let find_all = |line: &str| -> Vec<String> {
            regex
                .find_iter(line)
                .map(|found| found.as_str().to_string())
                .collect()
        };

        assert_eq!(find_all("// TODO fix this"), vec!["TODO"]);
        assert_eq!(find_all("// todo lowercase"), vec!["todo"]);
        assert_eq!(find_all("// FIXME broken"), vec!["FIXME"]);
        assert_eq!(find_all("// fixme and FixMe"), vec!["fixme", "FixMe"]);
        assert_eq!(find_all("// TODOS XTODO FIXME_FOO"), Vec::<String>::new());
        assert_eq!(find_all("// TODO: item, FIXME!"), vec!["TODO", "FIXME"]);
    }

    #[test]
    fn test_comment_syntax_filtering() {
        let syntax = rust_comment_syntax();
        assert!(is_in_comment("// ", Some(&syntax)));
        assert!(is_in_comment("let x = 1; // ", Some(&syntax)));
        assert!(is_in_comment("/* ", Some(&syntax)));
        assert!(is_in_comment(" * ", Some(&syntax)));
        assert!(!is_in_comment("let ", Some(&syntax)));
        assert!(!is_in_comment(
            "let url = \"http://example.com\"; ",
            Some(&syntax)
        ));
        assert!(!is_in_comment("/* done */ let ", Some(&syntax)));
        assert!(is_in_comment("let ", None));
    }

    #[test]
    fn test_clean_todo_text_trims_closers() {
        assert_eq!(clean_todo_text(" fix later */   "), " fix later");
        assert_eq!(clean_todo_text(" html note -->"), " html note");
        assert_eq!(clean_todo_text(" plain note  "), " plain note");
    }

    #[test]
    fn test_grouping_and_counts() {
        let main_path = ProjectPath {
            worktree_id: project::WorktreeId::from_usize(1),
            path: rel_path("src/main.rs").into_arc(),
        };
        let lib_path = ProjectPath {
            worktree_id: project::WorktreeId::from_usize(1),
            path: rel_path("src/lib.rs").into_arc(),
        };
        let items = vec![
            TodoItem {
                project_path: main_path.clone(),
                dir_label: "src".to_string(),
                file_name: "main.rs".to_string(),
                row: 10,
                column: 3,
                keyword: "FIXME".to_string(),
                kind: TodoKind::Fixme,
                rest_text: " second".to_string(),
            },
            TodoItem {
                project_path: main_path.clone(),
                dir_label: "src".to_string(),
                file_name: "main.rs".to_string(),
                row: 2,
                column: 3,
                keyword: "TODO".to_string(),
                kind: TodoKind::Todo,
                rest_text: " first".to_string(),
            },
            TodoItem {
                project_path: lib_path,
                dir_label: "src".to_string(),
                file_name: "lib.rs".to_string(),
                row: 1,
                column: 3,
                keyword: "TODO".to_string(),
                kind: TodoKind::Todo,
                rest_text: " third".to_string(),
            },
        ];
        let mut relative_dirs = BTreeMap::new();
        relative_dirs.insert(file_group_key(&main_path), "src".to_string());
        let grouped = group_items(items, &relative_dirs);

        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].dir_label, "src");
        assert_eq!(grouped[0].item_count, 3);
        assert_eq!(grouped[0].files.len(), 2);
        assert_eq!(grouped[0].files[0].file_name, "lib.rs");
        assert_eq!(grouped[0].files[1].file_name, "main.rs");
        assert_eq!(grouped[0].files[1].items[0].row, 2);
        assert_eq!(grouped[0].files[1].items[1].row, 10);
        assert_eq!(item_count_label(1), "1 item");
        assert_eq!(item_count_label(3), "3 items");
    }

    #[test]
    fn test_serialization_roundtrip() {
        let state = SerializedTodoPanel {
            tab: Some(TodoTab::CurrentFile),
            group_by_directory: Some(false),
        };
        let encoded = serde_json::to_string(&state).expect("serialize");
        let decoded: SerializedTodoPanel = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, state);
    }

    #[gpui::test]
    async fn test_serialized_state_restores_tab_and_grouping(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        fs.insert_tree(root, json!({ "main.rs": "// TODO one\n" }))
            .await;

        let project = Project::test(fs, [Path::new(root)], cx).await;
        let app_state = cx.update(AppState::test);
        let serialized = SerializedTodoPanel {
            tab: Some(TodoTab::CurrentFile),
            group_by_directory: Some(false),
        };
        let window = cx.add_window(|window, cx| {
            Workspace::new(None, project.clone(), app_state.clone(), window, cx)
        });
        let panel = window
            .update(cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let workspace_handle = workspace.weak_handle();
                cx.new(|cx| {
                    TodoPanel::new(workspace_handle, project, Some(&serialized), window, cx)
                })
            })
            .expect("failed to create todo panel");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.tab(), TodoTab::CurrentFile);
            assert!(!panel.group_by_directory());
            assert!(!panel.has_scanned_project);
        });
    }

    #[gpui::test]
    async fn test_project_scan_with_fake_fs_and_gitignore(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        fs.insert_tree(
            root,
            json!({
                ".gitignore": "ignored.rs\n",
                "main.go": "// TODO root item\nfunc main() {}\n",
                "src": {
                    "main.rs": "// TODO first\n// fixme second\nlet TODOS = 1;\n",
                    "lib.rs": "/* FIXME block */\n",
                    "clean.rs": "fn ok() {}\n",
                },
                "ignored.rs": "// TODO should be ignored\n",
            }),
        )
        .await;

        let project = Project::test(fs, [Path::new(root)], cx).await;
        let (window, panel) = create_panel(&project, cx).await;
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        panel.read_with(cx, |panel, _| {
            assert!(!panel.has_scanned_project);
            assert!(panel.project_groups().is_empty());
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert!(panel.has_scanned_project);
            assert!(!panel.is_scanning_project());
            assert_eq!(panel.project_item_count, 4);
            let dir_labels: Vec<&str> = panel
                .project_groups()
                .iter()
                .map(|group| group.dir_label.as_str())
                .collect();
            assert_eq!(dir_labels, vec!["project", "src"]);
            let src_files: Vec<&str> = panel.project_groups()[1]
                .files
                .iter()
                .map(|file| file.file_name.as_str())
                .collect();
            assert_eq!(src_files, vec!["lib.rs", "main.rs"]);
            assert_eq!(panel.project_groups()[1].files[1].items.len(), 2);
        });
    }

    #[gpui::test]
    async fn test_current_file_tab_scans_active_buffer_only(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        fs.insert_tree(
            root,
            json!({
                "a.rs": "// TODO in a\n",
                "b.rs": "// FIXME in b\n",
            }),
        )
        .await;

        let project = Project::test(fs, [Path::new(root)], cx).await;
        let (window, panel) = create_panel(&project, cx).await;
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        let workspace =
            panel.read_with(cx, |panel, _| panel.workspace.upgrade().expect("workspace"));
        let path_a = project.read_with(cx, |project, cx| {
            let worktree = project.visible_worktrees(cx).next().expect("worktree");
            ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: rel_path("a.rs").into_arc(),
            }
        });
        let open_task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_path(path_a, None, true, window, cx)
        });
        let item = open_task.await.expect("open a.rs");
        let editor = item.downcast::<Editor>().expect("editor");
        editor.update(cx, |editor, cx| {
            editor.buffer().update(cx, |multi_buffer, cx| {
                let buffer = multi_buffer.as_singleton().expect("singleton buffer");
                buffer.update(cx, |buffer, cx| {
                    buffer.edit([(0..0, "// FIXME unsaved\n")], None, cx);
                });
            });
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.set_tab(TodoTab::CurrentFile, cx);
            panel.set_active(true, window, cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert!(!panel.has_scanned_project);
            assert_eq!(panel.current_file_item_count, 2);
            assert_eq!(panel.current_file_groups().len(), 1);
            assert_eq!(panel.current_file_groups()[0].files[0].file_name, "a.rs");
            assert_eq!(
                panel.current_file_groups()[0].files[0].items[0].keyword,
                "FIXME"
            );
            assert_eq!(
                panel.current_file_groups()[0].files[0].items[1].keyword,
                "TODO"
            );
        });
    }

    #[gpui::test]
    async fn test_refresh_cancels_inflight_scan_and_updates_results(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        fs.insert_tree(
            root,
            json!({
                "main.rs": "// TODO initial\n",
            }),
        )
        .await;

        let project = Project::test(fs.clone(), [Path::new(root)], cx).await;
        let (window, panel) = create_panel(&project, cx).await;
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        let first_generation = panel.read_with(cx, |panel, _| panel.project_scan_generation());

        fs.save(
            Path::new(path!("/project/main.rs")),
            &"// TODO initial\n// FIXME added\n".into(),
            language::LineEnding::Unix,
        )
        .await
        .expect("save updated file");
        panel.update(cx, |panel, cx| {
            panel.refresh(cx);
        });
        let second_generation = panel.read_with(cx, |panel, _| panel.project_scan_generation());
        assert!(second_generation > first_generation);

        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(!panel.is_scanning_project());
            assert_eq!(panel.project_item_count, 2);
        });
    }

    #[gpui::test]
    async fn test_project_scan_runs_once_until_refresh(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        fs.insert_tree(
            root,
            json!({
                "main.rs": "// TODO initial\n",
            }),
        )
        .await;

        let project = Project::test(fs.clone(), [Path::new(root)], cx).await;
        let (window, panel) = create_panel(&project, cx).await;
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        cx.run_until_parked();

        let first_generation = panel.read_with(cx, |panel, _| {
            assert!(panel.has_scanned_project);
            assert!(!panel.is_scanning_project());
            assert_eq!(panel.project_item_count, 1);
            panel.project_scan_generation()
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(false, window, cx);
        });
        fs.save(
            Path::new(path!("/project/main.rs")),
            &"// TODO initial\n// FIXME added\n".into(),
            language::LineEnding::Unix,
        )
        .await
        .expect("save updated file");
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.project_scan_generation(), first_generation);
            assert!(panel.has_scanned_project);
            assert_eq!(panel.project_item_count, 1);
        });

        panel.update(cx, |panel, cx| {
            panel.refresh(cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert!(panel.project_scan_generation() > first_generation);
            assert_eq!(panel.project_item_count, 2);
        });
    }

    #[gpui::test]
    async fn test_toggle_grouping_and_collapse_expand(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        fs.insert_tree(
            root,
            json!({
                "src": {
                    "main.rs": "// TODO one\n",
                },
            }),
        )
        .await;

        let project = Project::test(fs, [Path::new(root)], cx).await;
        let (window, panel) = create_panel(&project, cx).await;
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            assert!(panel.group_by_directory());
            panel.collapse_all(cx);
            assert_eq!(panel.collapsed_dirs.len(), 1);
            assert_eq!(panel.collapsed_files.len(), 1);
            panel.expand_all(cx);
            assert!(panel.collapsed_dirs.is_empty());
            assert!(panel.collapsed_files.is_empty());
            panel.toggle_group_by_directory(cx);
            assert!(!panel.group_by_directory());
        });
    }

    #[gpui::test]
    async fn test_location_stays_within_narrow_panel_bounds(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let root = path!("/project");
        let long_comment = "this is a very long todo comment that must be truncated with an ellipsis instead of pushing the line and column label past the right edge of the panel";
        fs.insert_tree(
            root,
            json!({
                "src": {
                    "main.rs": format!("// TODO {long_comment}\n"),
                },
            }),
        )
        .await;

        let project = Project::test(fs, [Path::new(root)], cx).await;
        let (window, panel) = create_panel(&project, cx).await;
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        let workspace =
            panel.read_with(cx, |panel, _| panel.workspace.upgrade().expect("workspace"));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<TodoPanel>(window, cx);
        });
        cx.simulate_resize(gpui::size(px(280.), px(240.)));
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let panel_bounds = cx
            .debug_bounds("todo-panel-root")
            .expect("todo panel root should be rendered");
        let text_bounds = cx
            .debug_bounds("todo-item-text")
            .expect("todo item text should be rendered");
        let location_bounds = cx
            .debug_bounds("todo-item-location")
            .expect("todo item location label should be rendered");
        assert!(location_bounds.size.width > px(0.));
        assert!(
            location_bounds.right() <= panel_bounds.right(),
            "location right edge ({:?}) must stay within panel right edge ({:?}, panel_width={:?}, text_width={:?})",
            location_bounds.right(),
            panel_bounds.right(),
            panel_bounds.size.width,
            text_bounds.size.width,
        );
    }
}
