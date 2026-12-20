//! The text_finder is a minimal modal interface to the project_search. It is
//! targeted towards search for exploration. It can also be used as a filter
//! step to the project_search.
//!
//! Basic interaction:
//!
//! ```txt
//! Open text finder --- Open file ---> File tab
//!
//!                     (text_finder action)
//! Open text finder --- ToProjectSearch ---> Project search tab
//!
//! Can also have a little loop where the user uses the ProjectSearch filters etc
//! to refine the search:
//!
//!                     (project search tab)
//!                  (removes tab, opens modal)
//! Project search tab --- ToTextFinder ---> Text finder modal
//!                             ^                  |
//!                             |             ToProjectSearch (adds tab,
//!                             |                  |          closes modal)
//!                             |                  V
//!                             . --------  Project search tab
//! ```
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{ops::Range, time::Duration};

use collections::{HashMap, HashSet};
use editor::{Editor, MultiBufferSnapshot, PathKey, multibuffer_context_lines};
use futures::StreamExt;
use gpui::{
    AnyElement, App, AppContext, AsyncApp, DismissEvent, EntityId, HighlightStyle, PathPromptOptions,
    StyledText, Task, TextStyle, prelude::*,
};
use gpui::{Entity, FocusHandle, Focusable, WeakEntity};
use language::{Buffer, Language, LanguageAwareStyling};
use picker::{Picker, PickerDelegate};
use project::git_store::RepositorySnapshot;
use project::{Project, ProjectPath, Search, WorktreeId};
use project::{SearchResults, search::SearchQuery, search::SearchResult};
use settings::Settings;
use smol::future::yield_now;
use std::path::Path;
use text::Anchor;
use theme_settings::ThemeSettings;
use ui::{
    Checkbox, ContextMenu, Divider, DropdownMenu, DropdownStyle, FluentBuilder, KeyBinding, ListItem,
    ListItemSpacing, PopoverMenu, ToggleState, Toggleable, Tooltip, prelude::*,
};
use util::ResultExt;
use util::paths::{PathMatcher, PathStyle};
use util::rel_path::RelPath;
use workspace::SplitDirection;
use workspace::Workspace;
use workspace::pane::Pane;

use super::SearchMatch;
use crate::project_search::{ActiveSettings, ProjectSearch};
use crate::{ProjectSearchView, SearchOption, SearchOptions};

pub struct Delegate {
    pub(crate) project_search_view: Entity<ProjectSearchView>,
    pub(crate) focus_handle: FocusHandle,
    /// Flat list of every match, in result order. This is the canonical list
    /// handed off to the project search; [`Self::entries`] is a grouped view
    /// derived from it for rendering.
    pub(crate) matches: Vec<SearchMatch>,
    /// Display rows derived from [`Self::matches`]: a non-selectable header per
    /// file, its matches, and separators between groups. Rebuilt via
    /// [`Delegate::rebuild_entries`] whenever `matches` changes. `selected_index`
    /// indexes into this list.
    pub(crate) entries: Vec<Entry>,
    pub(crate) selected_index: usize,
    pub(crate) cancel_flag: Arc<AtomicBool>,
    pub(crate) text_finder_turning_into_project_search: Arc<AtomicBool>,
    pub(crate) last_selection_change_time: Option<std::time::Instant>,
    pub(crate) last_click: Option<(usize, std::time::Instant)>,
    pub(crate) search_options: SearchOptions,
    /// Kept around for switching to project search
    pub(crate) active_query: Option<SearchQuery>,
    pub(crate) imported_from_project_search: bool,
    /// When `is_ready` there is not a search in progress
    pub(crate) in_progress_search: InProgressSearch,
    pub(crate) unique_files: HashSet<ProjectPath>,
    /// Largest line number across [`Self::matches`], used to size the line-number
    /// column so every row's number right-aligns to the widest one. Recomputed in
    /// [`Delegate::rebuild_entries`].
    pub(crate) max_line_number: u32,
    pub(crate) selected_matches: Vec<SelectedMatch>,
    pub(crate) file_mask_enabled: bool,
    pub(crate) recent_file_masks: Vec<String>,
    pub(crate) open_results_in_new_tab: bool,
    pub(crate) query_editor: Option<Entity<Editor>>,
    pub(crate) directory_editor: Option<Entity<Editor>>,
    pub(crate) regex_language: Option<Arc<Language>>,
    pub(crate) scope: FindScopeTab,
    pub(crate) named_scope: NamedScope,
    pub(crate) selected_module: Option<WorktreeId>,
    pub(crate) directory_text: String,
    pub(crate) directory_recursive: bool,
    pub(crate) query_multiline: bool,
    pub(crate) active_directory: Option<ProjectPath>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindScopeTab {
    InProject,
    Module,
    Directory,
    Scope,
}

impl FindScopeTab {
    const ALL: [FindScopeTab; 4] = [
        FindScopeTab::InProject,
        FindScopeTab::Module,
        FindScopeTab::Directory,
        FindScopeTab::Scope,
    ];

    fn label(self) -> &'static str {
        match self {
            FindScopeTab::InProject => "In Project",
            FindScopeTab::Module => "Module",
            FindScopeTab::Directory => "Directory",
            FindScopeTab::Scope => "Scope",
        }
    }

    pub(crate) fn as_persisted(self) -> &'static str {
        match self {
            FindScopeTab::InProject => "project",
            FindScopeTab::Module => "module",
            FindScopeTab::Directory => "directory",
            FindScopeTab::Scope => "scope",
        }
    }

    pub(crate) fn from_persisted(value: &str) -> Self {
        match value {
            "module" => FindScopeTab::Module,
            "directory" => FindScopeTab::Directory,
            "scope" => FindScopeTab::Scope,
            _ => FindScopeTab::InProject,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NamedScope {
    ProjectFiles,
    OpenFiles,
    ChangedFiles,
    CurrentFile,
}

impl NamedScope {
    const ALL: [NamedScope; 4] = [
        NamedScope::ProjectFiles,
        NamedScope::OpenFiles,
        NamedScope::ChangedFiles,
        NamedScope::CurrentFile,
    ];

    fn label(self) -> &'static str {
        match self {
            NamedScope::ProjectFiles => "Project Files",
            NamedScope::OpenFiles => "Open Files",
            NamedScope::ChangedFiles => "Changed Files",
            NamedScope::CurrentFile => "Current File",
        }
    }

    pub(crate) fn as_persisted(self) -> &'static str {
        match self {
            NamedScope::ProjectFiles => "projectFiles",
            NamedScope::OpenFiles => "openFiles",
            NamedScope::ChangedFiles => "changedFiles",
            NamedScope::CurrentFile => "currentFile",
        }
    }

    pub(crate) fn from_persisted(value: &str) -> Self {
        match value {
            "openFiles" => NamedScope::OpenFiles,
            "changedFiles" => NamedScope::ChangedFiles,
            "currentFile" => NamedScope::CurrentFile,
            _ => NamedScope::ProjectFiles,
        }
    }
}

const EMPTY_SCOPE_PATTERN: &str = "__oneide_empty_find_scope__";

/// Wrapper with Eq is path + range equality
#[derive(Clone)]
pub(crate) struct SelectedMatch(pub SearchMatch);

impl PartialEq for SelectedMatch {
    fn eq(&self, other: &Self) -> bool {
        *self == other.0
    }
}

impl Eq for SelectedMatch {}

impl PartialEq<SearchMatch> for SelectedMatch {
    fn eq(&self, other: &SearchMatch) -> bool {
        self.0.path == other.path && self.0.range == other.range
    }
}

pub(crate) enum Entry {
    Match(usize),
}

async fn get_ongoing_search(
    project_search_view: &Entity<ProjectSearchView>,
    cx: &mut AsyncApp,
) -> Option<SearchResults<SearchResult>> {
    let ongoing_search = project_search_view.update(cx, |view, cx| {
        view.entity.update(cx, |search, _| {
            search.pending_search.take().inspect(|_| {
                search
                    .project_search_turning_into_text_finder
                    .store(true, Ordering::Relaxed);
            })
        })
    })?;

    ongoing_search.await
}

fn multibuffer_ranges_to_search_matches<'a>(
    match_ranges: &'a [Range<multi_buffer::Anchor>],
    multi_buffer: &'a editor::MultiBuffer,
    snapshot: MultiBufferSnapshot,
    cx: &'a App,
) -> impl Iterator<Item = SearchMatch> + 'a {
    match_ranges.iter().cloned().filter_map(move |mb_range| {
        let (buffer_snapshot, text_range) =
            snapshot.anchor_range_to_buffer_anchor_range(mb_range)?;

        let file = buffer_snapshot.file()?;
        let path = ProjectPath {
            worktree_id: file.worktree_id(cx),
            path: Arc::clone(file.path()),
        };
        let buffer = multi_buffer.buffer(buffer_snapshot.remote_id())?;

        let start_offset: usize = buffer_snapshot.summary_for_anchor(&text_range.start);
        let end_offset: usize = buffer_snapshot.summary_for_anchor(&text_range.end);
        let point = buffer_snapshot.offset_to_point(start_offset);

        Some(SearchMatch {
            path,
            buffer,
            anchor_range: text_range,
            range: start_offset..end_offset,
            match_start_byte_column: point.column,
            line_number: point.row + 1,
        })
    })
}

/// Stream the matches already sitting in the project search's multibuffer into
/// the picker, a chunk at a time. Inverse of [`matches_to_multibuffer`].
async fn stream_plunder_to_picker(
    project_search_view: Entity<ProjectSearchView>,
    cancel_flag: Arc<AtomicBool>,
    picker: gpui::WeakEntity<Picker<Delegate>>,
    cx: &mut AsyncApp,
) {
    let chunk_size = 1000;
    let mut n_read = 0;

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return; // user cancelled or changed the query
        }

        let res = picker.update(cx, |picker, cx| {
            let new_matches: Vec<SearchMatch> = {
                let ps = project_search_view.read(cx).entity.read(cx);
                let len = ps.match_ranges.len();
                if n_read >= len {
                    return ControlFlow::Break(());
                }
                let end = (n_read + chunk_size).min(len);
                let chunk = &ps.match_ranges[n_read..end];
                let multi_buffer = ps.excerpts.read(cx);
                let snapshot = multi_buffer.snapshot(cx);
                let matches =
                    multibuffer_ranges_to_search_matches(chunk, multi_buffer, snapshot, cx)
                        .collect();
                n_read = end;
                matches
            };

            let delegate = &mut picker.delegate;
            delegate
                .unique_files
                .extend(new_matches.iter().map(|m| m.path.clone()));
            delegate.matches.extend(new_matches);
            delegate.rebuild_entries();
            cx.notify();
            ControlFlow::Continue(())
        });

        match res {
            Ok(ControlFlow::Continue(())) => {}
            Ok(ControlFlow::Break(())) | Err(_) => break,
        }

        // Critical or the search transformation will hold the background thread for too long
        yield_now().await;
    }
}

pub(crate) enum InProgressSearch {
    Connected(Task<Option<SearchResults<SearchResult>>>),
    Disconnected(SearchResults<SearchResult>),
    None,
}

impl InProgressSearch {
    /// If this is in disconnected state set it to None and return the search results
    fn take_disconnected(&mut self) -> Option<SearchResults<SearchResult>> {
        if matches!(self, InProgressSearch::Disconnected(_)) {
            let mut placeholder = InProgressSearch::None;
            std::mem::swap(self, &mut placeholder);
            match placeholder {
                InProgressSearch::Disconnected(results_stream) => return Some(results_stream),
                _ => unreachable!("guarded with matches! above"),
            }
        } else {
            None
        }
    }

    /// If a search is currently streaming into the picker, take its task so it
    /// can be awaited to recover the underlying result stream.
    pub(crate) fn take_connected(&mut self) -> Option<Task<Option<SearchResults<SearchResult>>>> {
        if matches!(self, InProgressSearch::Connected(_)) {
            match std::mem::replace(self, InProgressSearch::None) {
                InProgressSearch::Connected(task) => Some(task),
                _ => unreachable!("guarded with matches! above"),
            }
        } else {
            None
        }
    }
}

impl Delegate {
    pub fn hook_up_any_ongoing_search(
        &mut self,
        picker: gpui::WeakEntity<Picker<Delegate>>,
        cx: &App,
    ) {
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let text_finder_turning_into_project_search =
            Arc::clone(&self.text_finder_turning_into_project_search);
        let project_search_view = self.project_search_view.clone();
        let ongoing = self.in_progress_search.take_disconnected();

        self.in_progress_search = InProgressSearch::Connected(cx.spawn(async move |cx| {
            stream_plunder_to_picker(project_search_view, cancel_flag.clone(), picker.clone(), cx)
                .await;

            if let Some(results_stream) = ongoing {
                return stream_results_to_picker(
                    cancel_flag,
                    text_finder_turning_into_project_search,
                    picker,
                    results_stream,
                    ImportedMatches::Yes,
                    cx,
                )
                .await;
            }
            None
        }));
    }

    pub fn new_from_project_search(
        project_search: Entity<ProjectSearchView>,
        cx: &mut AsyncApp,
    ) -> Task<Delegate> {
        cx.spawn(async move |cx| {
            let ongoing = get_ongoing_search(&project_search, cx).await;

            let in_progress_search = if let Some(results_stream) = ongoing {
                InProgressSearch::Disconnected(results_stream)
            } else {
                InProgressSearch::None
            };

            let (search_options, active_query, has_existing_matches) =
                cx.read_entity(&project_search, |ps, cx| {
                    let entity = ps.entity.read(cx);
                    (
                        ps.search_options,
                        entity.active_query.clone(),
                        !entity.match_ranges.is_empty(),
                    )
                });

            let imported_from_project_search =
                has_existing_matches || !matches!(in_progress_search, InProgressSearch::None);

            let this = cx.update(move |cx| Self {
                project_search_view: project_search,
                focus_handle: cx.focus_handle(),
                matches: Vec::new(),
                entries: Vec::new(),
                selected_index: 0,
                cancel_flag: Arc::new(AtomicBool::new(false)),
                text_finder_turning_into_project_search: Arc::new(AtomicBool::new(false)),
                last_selection_change_time: None,
                last_click: None,
                search_options,
                active_query,
                imported_from_project_search,
                in_progress_search,
                unique_files: HashSet::default(),
                max_line_number: 0,
                selected_matches: Vec::new(),
                file_mask_enabled: false,
                recent_file_masks: Vec::new(),
                open_results_in_new_tab: false,
                query_editor: None,
                directory_editor: None,
                regex_language: None,
                scope: FindScopeTab::InProject,
                named_scope: NamedScope::ProjectFiles,
                selected_module: None,
                directory_text: String::new(),
                directory_recursive: true,
                query_multiline: false,
                active_directory: None,
            });

            this
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<Self> {
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        let settings = cx
            .global::<ActiveSettings>()
            .0
            .get(&project.downgrade())
            .cloned();

        let search = cx.new(|cx| ProjectSearch::new(project, weak_workspace.clone(), cx));
        let project_search =
            cx.new(|cx| ProjectSearchView::new(weak_workspace, search, window, cx, settings));
        cx.spawn(async move |_, cx| Self::new_from_project_search(project_search, cx).await)
    }

    pub(crate) fn file_mask_text(&self, cx: &App) -> String {
        self.project_search_view
            .read(cx)
            .included_files_editor()
            .read(cx)
            .text(cx)
    }

    fn file_masks(&self, cx: &App) -> Vec<String> {
        if !self.file_mask_enabled {
            return Vec::new();
        }
        parse_file_mask(&self.file_mask_text(cx)).0
    }

    fn render_scope_tabs(
        &self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .gap_1()
                    .children(FindScopeTab::ALL.into_iter().map(|scope| {
                        let selected = scope == self.scope;
                        div()
                            .rounded_md()
                            .bg(if selected {
                                cx.theme().colors().element_selected
                            } else {
                                gpui::transparent_black()
                            })
                            .child(
                                Button::new(("find-in-files-scope", scope as usize), scope.label())
                                    .style(ButtonStyle::Transparent)
                                    .size(ButtonSize::Compact)
                                    .toggle_state(selected)
                                    .on_click(cx.listener(move |picker, _, window, cx| {
                                        picker.delegate.set_scope_tab(scope, window, cx);
                                        picker.refresh(window, cx);
                                    })),
                            )
                    })),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .gap_1()
                    .children(self.render_scope_detail(window, cx)),
            )
    }

    fn render_scope_detail(
        &self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        match self.scope {
            FindScopeTab::InProject => None,
            FindScopeTab::Module => Some(self.render_module_dropdown(window, cx)),
            FindScopeTab::Directory => Some(self.render_directory_controls(cx)),
            FindScopeTab::Scope => Some(self.render_named_scope_dropdown(window, cx)),
        }
    }

    fn render_module_dropdown(
        &self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> AnyElement {
        let path_style = self.project(cx).read(cx).path_style(cx);
        let modules = self
            .project(cx)
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (
                    worktree.id(),
                    worktree.root_name().display(path_style).into_owned(),
                )
            })
            .collect::<Vec<_>>();
        let selected_module = self.selected_module.or_else(|| modules.first().map(|(id, _)| *id));
        let label = modules
            .iter()
            .find(|(id, _)| Some(*id) == selected_module)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| "Module".to_string());
        let picker = cx.entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for (worktree_id, name) in modules {
                let picker = picker.clone();
                menu = menu.toggleable_entry(
                    name,
                    Some(worktree_id) == selected_module,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        picker.update(cx, |picker, cx| {
                            picker.delegate.selected_module = Some(worktree_id);
                            picker.refresh(window, cx);
                        });
                    },
                );
            }
            menu
        });
        DropdownMenu::new("find-in-files-module", label, menu)
            .style(DropdownStyle::Outlined)
            .trigger_size(ButtonSize::Compact)
            .into_any_element()
    }

    fn render_named_scope_dropdown(
        &self,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> AnyElement {
        let selected = self.named_scope;
        let picker = cx.entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            for named_scope in NamedScope::ALL {
                let picker = picker.clone();
                menu = menu.toggleable_entry(
                    named_scope.label(),
                    named_scope == selected,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        picker.update(cx, |picker, cx| {
                            picker.delegate.named_scope = named_scope;
                            picker.refresh(window, cx);
                        });
                    },
                );
            }
            menu
        });
        DropdownMenu::new("find-in-files-named-scope", selected.label(), menu)
            .style(DropdownStyle::Outlined)
            .trigger_size(ButtonSize::Compact)
            .into_any_element()
    }

    fn render_directory_controls(&self, cx: &mut Context<Picker<Self>>) -> AnyElement {
        let colors = cx.theme().colors();
        h_flex()
            .gap_1()
            .items_center()
            .when_some(self.directory_editor.clone(), |this, directory_editor| {
                this.child(
                    h_flex()
                        .w_64()
                        .h_6()
                        .px_1p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.editor_background)
                        .child(div().flex_1().child(crate::search_bar::render_text_input(
                            &directory_editor,
                            None,
                            cx,
                        ))),
                )
            })
            .child(
                Checkbox::new(
                    "text-finder-directory-recursive",
                    ToggleState::from(self.directory_recursive),
                )
                .label("Recursive")
                .label_size(LabelSize::Small)
                .on_click(cx.listener(|picker, state: &ToggleState, window, cx| {
                    picker.delegate.directory_recursive = state.selected();
                    picker.refresh(window, cx);
                })),
            )
            .child(
                IconButton::new("text-finder-browse-directory", IconName::FolderOpen)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Browse…"))
                    .on_click(cx.listener(|picker, _, window, cx| {
                        picker.delegate.browse_directory(window, cx);
                    })),
            )
            .into_any_element()
    }

    pub(crate) fn set_scope_tab(
        &mut self,
        scope: FindScopeTab,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.scope = scope;
        if scope == FindScopeTab::Directory && self.directory_text.is_empty() {
            self.seed_directory_from_active_file(cx);
            if let Some(directory_editor) = self.directory_editor.clone() {
                let directory_text = self.directory_text.clone();
                directory_editor.update(cx, |editor, cx| {
                    editor.set_text(directory_text, window, cx);
                });
            }
        }
        if scope == FindScopeTab::Module && self.selected_module.is_none() {
            self.selected_module = self.default_module(cx);
        }
        if scope == FindScopeTab::Directory
            && let Some(directory_editor) = self.directory_editor.clone()
        {
            window.focus(&directory_editor.read(cx).focus_handle(cx), cx);
        }
    }

    fn default_module(&self, cx: &App) -> Option<WorktreeId> {
        self.active_directory
            .as_ref()
            .map(|directory| directory.worktree_id)
            .or_else(|| {
                self.project(cx)
                    .read(cx)
                    .visible_worktrees(cx)
                    .next()
                    .map(|worktree| worktree.read(cx).id())
            })
    }

    pub(crate) fn seed_directory_from_active_file(&mut self, cx: &App) {
        let Some(directory) = self.active_directory.as_ref() else {
            return;
        };
        let path_style = self.project(cx).read(cx).path_style(cx);
        self.directory_text = directory.path.display(path_style).into_owned();
    }

    fn browse_directory(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select Search Directory".into()),
        });
        cx.spawn_in(window, async move |picker, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.apply_browsed_directory(&path, window, cx);
                    picker.refresh(window, cx);
                })
                .ok();
        })
        .detach();
    }

    fn apply_browsed_directory(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let project = self.project(cx).clone();
        let path_style = project.read(cx).path_style(cx);
        let relative = project
            .read(cx)
            .project_path_for_absolute_path(path, cx)
            .map(|project_path| {
                let first_worktree = project.read(cx).visible_worktrees(cx).next();
                if first_worktree
                    .as_ref()
                    .is_some_and(|worktree| worktree.read(cx).id() == project_path.worktree_id)
                {
                    project_path.path.display(path_style).into_owned()
                } else if let Some(worktree) =
                    project.read(cx).worktree_for_id(project_path.worktree_id, cx)
                {
                    worktree
                        .read(cx)
                        .root_name()
                        .join(&project_path.path)
                        .display(path_style)
                        .into_owned()
                } else {
                    project_path.path.display(path_style).into_owned()
                }
            })
            .unwrap_or_else(|| path.display().to_string());
        self.directory_text = relative.clone();
        if let Some(directory_editor) = self.directory_editor.clone() {
            directory_editor.update(cx, |editor, cx| {
                editor.set_text(relative, window, cx);
            });
        }
    }

    pub(crate) fn sync_directory_from_editor(&mut self, cx: &App) {
        if let Some(directory_editor) = self.directory_editor.as_ref() {
            self.directory_text = directory_editor.read(cx).text(cx);
        }
    }

    pub(crate) fn restore_persisted_scope(
        &mut self,
        persisted: &super::PersistedScope,
        cx: &App,
    ) {
        self.scope = FindScopeTab::from_persisted(&persisted.scope_tab);
        self.named_scope = NamedScope::from_persisted(&persisted.named_scope);
        if !persisted.directory.is_empty() {
            self.directory_text = persisted.directory.clone();
        }
        self.directory_recursive = persisted.directory_recursive;
        self.file_mask_enabled = persisted.file_mask_enabled;
        if !persisted.module_root.is_empty() {
            let path_style = self.project(cx).read(cx).path_style(cx);
            self.selected_module = self
                .project(cx)
                .read(cx)
                .visible_worktrees(cx)
                .find(|worktree| {
                    worktree.read(cx).root_name().display(path_style) == persisted.module_root
                })
                .map(|worktree| worktree.read(cx).id());
        }
        if self.selected_module.is_none() {
            self.selected_module = self.default_module(cx);
        }
    }

    pub(crate) fn persisted_scope(&self, cx: &App) -> super::PersistedScope {
        let path_style = self.project(cx).read(cx).path_style(cx);
        let module_root = self
            .selected_module
            .and_then(|worktree_id| self.project(cx).read(cx).worktree_for_id(worktree_id, cx))
            .map(|worktree| {
                worktree
                    .read(cx)
                    .root_name()
                    .display(path_style)
                    .into_owned()
            })
            .unwrap_or_default();
        super::PersistedScope {
            scope_tab: self.scope.as_persisted().to_string(),
            named_scope: self.named_scope.as_persisted().to_string(),
            module_root,
            directory: self.sync_directory_from_editor_ref(cx),
            directory_recursive: self.directory_recursive,
            file_mask: self.file_mask_text(cx),
            file_mask_enabled: self.file_mask_enabled,
        }
    }

    fn sync_directory_from_editor_ref(&self, cx: &App) -> String {
        self.directory_editor
            .as_ref()
            .map(|directory_editor| directory_editor.read(cx).text(cx))
            .unwrap_or_else(|| self.directory_text.clone())
    }

    fn remember_file_masks(&mut self, cx: &App) {
        for mask in self.file_masks(cx) {
            self.recent_file_masks.retain(|existing| *existing != mask);
            self.recent_file_masks.insert(0, mask);
        }
        self.recent_file_masks.truncate(MAX_RECENT_FILE_MASKS);
    }

    pub(crate) fn project<'a>(&self, cx: &'a App) -> &'a Entity<Project> {
        &self.project_search_view.read(cx).entity.read(cx).project
    }

    /// Rebuilds [`Self::entries`], one row per match in result order.
    ///
    /// Selection is preserved across rebuilds: if a match was selected it stays
    /// selected at its new row, otherwise we snap to the first row.
    pub(crate) fn rebuild_entries(&mut self) {
        let previously_selected_match = self
            .entries
            .get(self.selected_index)
            .map(|Entry::Match(match_index)| *match_index);

        self.entries = (0..self.matches.len()).map(Entry::Match).collect();
        self.max_line_number = self
            .matches
            .iter()
            .map(|search_match| search_match.line_number)
            .max()
            .unwrap_or(0);

        self.selected_index = previously_selected_match
            .filter(|match_index| *match_index < self.entries.len())
            .unwrap_or(0);
    }

    fn selected_search_match(&self) -> Option<&SearchMatch> {
        self.search_match_for_entry(self.selected_index)
    }

    fn search_match_for_entry(&self, ix: usize) -> Option<&SearchMatch> {
        match self.entries.get(ix)? {
            Entry::Match(match_index) => self.matches.get(*match_index),
        }
    }

    pub(crate) fn prepend_selected_matches(&mut self) {
        if self.selected_matches.is_empty() {
            return;
        }
        self.matches
            .retain(|m| !self.selected_matches.iter().any(|selected| selected == m));
        let mut matches: Vec<SearchMatch> = self
            .selected_matches
            .iter()
            .map(|selected| selected.0.clone())
            .collect();
        self.unique_files
            .extend(matches.iter().map(|m| m.path.clone()));
        matches.append(&mut self.matches);
        self.matches = matches;
    }

    fn open_match(
        &self,
        search_match: &SearchMatch,
        pane: Option<WeakEntity<Pane>>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let path = search_match.path.clone();
        let row = search_match.line_number.saturating_sub(1);
        let column = search_match.match_start_byte_column;
        let Some(workspace) = self.project_search_view.read(cx).workspace.upgrade() else {
            return;
        };
        let open_task = workspace.update(cx, |workspace, cx| {
            workspace.open_path_preview(path, pane, focus, false, true, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let item = open_task.await.log_err()?;
            if let Some(active_editor) = item.downcast::<editor::Editor>() {
                active_editor
                    .downgrade()
                    .update_in(cx, |editor, window, cx| {
                        editor.go_to_singleton_buffer_point(
                            text::Point::new(row, column),
                            window,
                            cx,
                        );
                    })
                    .log_err();
            }
            Some(())
        })
        .detach();
    }

    /// Opens the selected match in a new split in `direction`, then dismisses.
    /// With a multi-selection, every selected match opens as a tab in a
    /// single new split.
    pub(crate) fn open_in_split(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if !self.selected_matches.is_empty() {
            let Some(workspace) = self.project_search_view.read(cx).workspace.upgrade() else {
                return;
            };
            let selected = std::mem::take(&mut self.selected_matches);
            let new_pane = workspace.update(cx, |workspace, cx| {
                workspace.split_pane(workspace.active_pane().clone(), direction, window, cx)
            });
            let count = selected.len();
            for (i, selected_match) in selected.iter().enumerate() {
                let focus = i + 1 == count;
                self.open_match(
                    &selected_match.0,
                    Some(new_pane.downgrade()),
                    focus,
                    window,
                    cx,
                );
            }
            cx.emit(DismissEvent);
            return;
        }
        let Some(selected_match) = self.selected_search_match() else {
            return;
        };
        let path = selected_match.path.clone();
        let line_number = selected_match.line_number;
        let column = selected_match.match_start_byte_column;
        let Some(workspace) = self.project_search_view.read(cx).workspace.upgrade() else {
            return;
        };
        let open_task = workspace.update(cx, |workspace, cx| {
            workspace.split_path_preview(path, false, Some(direction), window, cx)
        });
        let row = line_number.saturating_sub(1);
        cx.spawn_in(window, async move |_, cx| {
            let item = open_task.await.log_err()?;
            if let Some(active_editor) = item.downcast::<editor::Editor>() {
                active_editor
                    .downgrade()
                    .update_in(cx, |editor, window, cx| {
                        editor.go_to_singleton_buffer_point(
                            text::Point::new(row, column),
                            window,
                            cx,
                        );
                    })
                    .log_err();
            }
            Some(())
        })
        .detach();
        cx.emit(DismissEvent);
    }

    pub(crate) fn adjust_query_regex_language(&self, cx: &mut App) {
        let Some(query_buffer) = self
            .query_editor
            .as_ref()
            .and_then(|query_editor| query_editor.read(cx).buffer().read(cx).as_singleton())
        else {
            return;
        };
        let language = if self.search_options.contains(SearchOptions::REGEX) {
            self.regex_language.clone()
        } else {
            None
        };
        query_buffer.update(cx, |query_buffer, cx| {
            query_buffer.set_language(language, cx);
        });
    }

    fn clear_results(&mut self) {
        self.matches.clear();
        self.entries.clear();
        self.unique_files.clear();
        self.selected_index = 0;
    }
}

pub(crate) fn toggle_search_option(
    picker: &mut Picker<Delegate>,
    options: SearchOptions,
    window: &mut Window,
    cx: &mut Context<Picker<Delegate>>,
) {
    picker.delegate.search_options.toggle(options);
    picker.delegate.adjust_query_regex_language(cx);
    picker.refresh(window, cx);
}

pub(crate) enum PopulateProjectSearch {
    Completed,
    SupersededByNewSearch,
}

/// Convert the picker's list of matches into multibuffer. Inverse of
/// [`plunder_multibuffer`].
pub(crate) async fn matches_to_multibuffer(
    project_search_view: &Entity<ProjectSearchView>,
    matches: &[SearchMatch],
    cx: &mut AsyncApp,
) -> PopulateProjectSearch {
    let mut buffer_order_in_text_finder: Vec<EntityId> = Vec::new();
    let mut by_buffer: HashMap<_, (_, Vec<_>)> = HashMap::default();

    for m in matches {
        let buffer = Entity::clone(&m.buffer);
        by_buffer
            .entry(buffer.entity_id())
            .and_modify(|(_, ranges)| ranges.push(m.anchor_range.clone()))
            .or_insert_with(|| {
                buffer_order_in_text_finder.push(buffer.entity_id());
                (buffer, vec![m.anchor_range.clone()])
            });
    }

    let excerpts =
        project_search_view.read_with(cx, |view, cx| view.entity.read(cx).excerpts.clone());
    excerpts.update(cx, |excerpts, cx| excerpts.clear(cx));

    // Every await point is a place where the user could type a search
    // query in which case we gotta abort. Store the search id so we
    // can check if that happened.
    let search_id = project_search_view.update(cx, |view, cx| {
        view.entity.update(cx, |search, _| {
            search.match_ranges.clear();
            search.search_id
        })
    });

    let context_lines = cx.update(|cx| multibuffer_context_lines(cx));

    let still_current = |cx: &mut AsyncApp| {
        project_search_view.update(cx, |view, cx| view.entity.read(cx).search_id == search_id)
    };

    let mut excerpts_added = 0;
    for buffer_id in buffer_order_in_text_finder {
        if !still_current(cx) {
            return PopulateProjectSearch::SupersededByNewSearch;
        }
        let (buffer, ranges) = by_buffer.remove(&buffer_id).expect("just put them in");
        excerpts_added += ranges.len();
        let new_ranges = excerpts
            .update(cx, |excerpts, cx| {
                excerpts.set_anchored_excerpts_for_path(
                    PathKey::for_buffer(&buffer, cx),
                    buffer,
                    ranges,
                    context_lines,
                    cx,
                )
            })
            .await;

        if !still_current(cx) {
            return PopulateProjectSearch::SupersededByNewSearch;
        }
        project_search_view.update(cx, |view, cx| {
            view.entity.update(cx, |search, cx| {
                search.match_ranges.extend(new_ranges);
                cx.notify();
            })
        });

        // Adding items to the multibuffer can take time. Be sure to not hold
        // the foreground hostage.
        if excerpts_added > 100 {
            yield_now().await;
            excerpts_added = 0;
        }
    }
    PopulateProjectSearch::Completed
}

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(100);
const CLICK_THRESHOLD: Duration = Duration::from_millis(50);
const DOUBLE_CLICK_THRESHOLD: Duration = Duration::from_millis(300);
const SEARCH_RESULTS_BATCH_SIZE: usize = 256;
const MAX_MATCH_CONTEXT_BYTES: usize = 512;
const MAX_RECENT_FILE_MASKS: usize = 10;

impl PickerDelegate for Delegate {
    type ListItem = AnyElement;

    fn name() -> &'static str {
        "text finder"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search all files…".into()
    }

    fn searchbar_trailer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let active = self.search_options;
        let focus_handle = self.focus_handle.clone();
        let picker = cx.entity();

        let filter_buttons = [
            SearchOption::CaseSensitive,
            SearchOption::WholeWord,
            SearchOption::Regex,
        ]
        .into_iter()
        .map(|option| {
            let options = option.as_options();
            let action = option.to_toggle_action();
            let label = option.label();
            let focus_handle = focus_handle.clone();
            let picker = picker.clone();

            IconButton::new(
                ("text-finder-search-option", option as usize),
                option.icon(),
            )
            .icon_size(IconSize::Small)
            .toggle_state(active.contains(options))
            .tooltip(move |_window, cx| Tooltip::for_action_in(label, action, &focus_handle, cx))
            .on_click(move |_, window, cx| {
                picker.update(cx, |picker, cx| {
                    toggle_search_option(picker, options, window, cx);
                });
            })
        });

        let newline_picker = picker.clone();
        Some(
            h_flex()
                .gap_px()
                .children(filter_buttons)
                .child(
                    IconButton::new("text-finder-new-line", IconName::Return)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("New Line"))
                        .on_click(move |_, window, cx| {
                            newline_picker.update(cx, |picker, cx| {
                                picker.delegate.insert_newline(window, cx);
                                picker.refresh(window, cx);
                            });
                        }),
                )
                .child(Divider::vertical().ml_px().mr_0p5())
                .children(picker::parts::project_scan_indicator(
                    self.active_query.is_some(),
                    self.project(cx),
                    cx,
                ))
                .into_any_element(),
        )
    }

    fn render_editor(
        &self,
        editor: &Arc<dyn picker::ErasedEditor>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Div> {
        let include_editor = self
            .project_search_view
            .read(cx)
            .included_files_editor()
            .clone();
        let summary = if self.matches.is_empty() {
            None
        } else {
            let match_count = self.matches.len();
            let file_count = self.unique_files.len();
            Some(format!(
                "{match_count} {} in {file_count} {}",
                if match_count == 1 { "match" } else { "matches" },
                if file_count == 1 { "file" } else { "files" },
            ))
        };
        let colors = cx.theme().colors();
        let picker = cx.entity();
        let recent_masks = self.recent_file_masks.clone();
        let mask_menu_include_editor = include_editor.clone();
        let has_query = self
            .query_editor
            .as_ref()
            .is_some_and(|query_editor| !query_editor.read(cx).text(cx).is_empty());
        Some(
            v_flex()
                .child(
                    h_flex()
                        .h_9()
                        .px_2p5()
                        .gap_2()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Label::new("Find in Files").weight(gpui::FontWeight::SEMIBOLD),
                                )
                                .children(
                                    summary.map(|summary| Label::new(summary).color(Color::Muted)),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Checkbox::new(
                                        "text-finder-file-mask-enabled",
                                        ToggleState::from(self.file_mask_enabled),
                                    )
                                    .label("File mask:")
                                    .label_size(LabelSize::Small)
                                    .on_click(cx.listener(
                                        |picker, state: &ToggleState, window, cx| {
                                            picker.delegate.file_mask_enabled = state.selected();
                                            picker.refresh(window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    h_flex()
                                        .w_48()
                                        .px_1()
                                        .gap_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(colors.border_variant)
                                        .bg(colors.editor_background)
                                        .child(div().flex_1().child(
                                            crate::search_bar::render_text_input(
                                                &include_editor,
                                                None,
                                                cx,
                                            ),
                                        ))
                                        .child(
                                            PopoverMenu::new("text-finder-recent-masks")
                                                .anchor(gpui::Anchor::TopRight)
                                                .trigger(
                                                    IconButton::new(
                                                        "text-finder-recent-masks-button",
                                                        IconName::ChevronDown,
                                                    )
                                                    .icon_size(IconSize::XSmall)
                                                    .tooltip(Tooltip::text("Recent file masks")),
                                                )
                                                .menu(move |window, cx| {
                                                    if recent_masks.is_empty() {
                                                        return None;
                                                    }
                                                    let picker = picker.clone();
                                                    let include_editor =
                                                        mask_menu_include_editor.clone();
                                                    let recent_masks = recent_masks.clone();
                                                    Some(ContextMenu::build(
                                                        window,
                                                        cx,
                                                        move |mut menu, _, _| {
                                                            for mask in recent_masks.iter() {
                                                                let mask = mask.clone();
                                                                let picker = picker.clone();
                                                                let include_editor =
                                                                    include_editor.clone();
                                                                menu = menu.entry(
                                                                    mask.clone(),
                                                                    None,
                                                                    move |window, cx| {
                                                                        include_editor.update(
                                                                            cx,
                                                                            |editor, cx| {
                                                                                editor.set_text(
                                                                                    mask.clone(),
                                                                                    window,
                                                                                    cx,
                                                                                )
                                                                            },
                                                                        );
                                                                        picker.update(
                                                                            cx,
                                                                            |picker, cx| {
                                                                                picker
                                                                                    .delegate
                                                                                    .file_mask_enabled =
                                                                                    true;
                                                                                picker.refresh(
                                                                                    window, cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                );
                                                            }
                                                            menu
                                                        },
                                                    ))
                                                }),
                                        ),
                                ),
                        ),
                )
                .child(Divider::horizontal())
                .child(
                    h_flex()
                        .h_9()
                        .px_2p5()
                        .gap_2()
                        .flex_none()
                        .overflow_hidden()
                        .child(
                            Icon::new(IconName::MagnifyingGlass)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(div().flex_1().child(editor.render(window, cx)))
                        .when(has_query, |this| {
                            this.child(
                                IconButton::new("text-finder-clear-query", IconName::Close)
                                    .icon_size(IconSize::XSmall)
                                    .tooltip(Tooltip::text("Clear query"))
                                    .on_click(cx.listener(|picker, _, window, cx| {
                                        picker.set_query("", window, cx);
                                    })),
                            )
                        })
                        .children(self.searchbar_trailer(window, cx)),
                )
                .child(Divider::horizontal())
                .child(
                    h_flex()
                        .min_h_8()
                        .px_5()
                        .py_1()
                        .child(self.render_scope_tabs(window, cx)),
                ),
        )
    }

    fn footer_below_preview(&self) -> bool {
        true
    }

    fn render_preview_header(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let search_match = self.selected_search_match()?;
        let file_name = search_match.path.path.file_name()?.to_string();
        Some(
            h_flex()
                .h_8()
                .px_2p5()
                .flex_none()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(file_name).size(LabelSize::Small))
                .into_any_element(),
        )
    }

    fn render_footer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let focus_handle = self.focus_handle.clone();
        Some(
            h_flex()
                .w_full()
                .h_10()
                .px_2p5()
                .justify_between()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Checkbox::new(
                        "text-finder-open-in-new-tab",
                        ToggleState::from(self.open_results_in_new_tab),
                    )
                    .label("Open results in new tab")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(
                        |picker, state: &ToggleState, _, cx| {
                            picker.delegate.open_results_in_new_tab = state.selected();
                            cx.notify();
                        },
                    )),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(KeyBinding::for_action_in(
                            &super::ToProjectSearch,
                            &focus_handle,
                            cx,
                        ))
                        .child(
                            Button::new("text-finder-open-in-find-window", "Open in Find Window")
                                .style(ButtonStyle::Outlined)
                                .size(ButtonSize::Compact)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(super::ToProjectSearch), cx);
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    fn actions_menu(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Vec<picker::PickerAction> {
        use gpui::Action as _;
        vec![
            picker::PickerAction::header("Split…"),
            picker::PickerAction::button(
                "Left",
                workspace::pane::SplitLeft::default().boxed_clone(),
            ),
            picker::PickerAction::button(
                "Right",
                workspace::pane::SplitRight::default().boxed_clone(),
            ),
            picker::PickerAction::button("Up", workspace::pane::SplitUp::default().boxed_clone()),
            picker::PickerAction::button(
                "Down",
                workspace::pane::SplitDown::default().boxed_clone(),
            ),
            picker::PickerAction::separator(),
            picker::PickerAction::button(
                if self.selected_matches.len() > 1 {
                    "Open Multiple"
                } else {
                    "Open File"
                },
                menu::Confirm.boxed_clone(),
            ),
            picker::PickerAction::button(
                "Open in Find Window",
                super::ToProjectSearch.boxed_clone(),
            ),
        ]
    }

    fn match_count(&self) -> usize {
        self.entries.len()
    }

    fn can_select(&self, ix: usize, _window: &mut Window, _cx: &mut Context<Picker<Self>>) -> bool {
        ix < self.entries.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn select_on_hover(&self) -> bool {
        false
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
        self.last_selection_change_time = Some(std::time::Instant::now());
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.cancel_flag = Arc::new(AtomicBool::new(false));

        let cancel_flag = Arc::clone(&self.cancel_flag);
        let text_finder_turning_into_project_search =
            Arc::clone(&self.text_finder_turning_into_project_search);

        // The picker runs `update_matches("")` once on open. When the text
        // finder was opened from an existing project search, the query editor is
        // empty but we have already plundered that search's matches. Preserve
        // them on that first call, otherwise the modal would show up empty.
        let imported_from_project_search = std::mem::take(&mut self.imported_from_project_search);

        let Some(search_query) = self.build_search_query(&query, cx) else {
            if query.is_empty() && imported_from_project_search {
                return Task::ready(());
            }

            self.clear_results();
            self.active_query = None;
            self.prepend_selected_matches();
            self.rebuild_entries();
            cx.notify();
            return Task::ready(());
        };

        // Remember the exact query we are running so that a later switch to the
        // project search hands over a query consistent with the results.
        self.active_query = Some(search_query.clone());
        self.remember_file_masks(cx);

        let search_results = self.project_search_view.update(cx, |ps, cx| {
            ps.entity.update(cx, |pr, cx| {
                pr.project.update(cx, |p, cx| p.search(search_query, cx))
            })
        });

        let (signal_done, match_updating_done) = futures::channel::oneshot::channel();
        self.in_progress_search =
            InProgressSearch::Connected(cx.spawn_in(window, async move |picker, cx| {
                cx.background_executor().timer(SEARCH_DEBOUNCE).await;

                if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return None;
                }

                let res = stream_results_to_picker(
                    cancel_flag,
                    text_finder_turning_into_project_search,
                    picker,
                    search_results,
                    ImportedMatches::No,
                    cx,
                )
                .await;

                // We must own the search task so we can take out the search
                // result stream in case we are transforming into project
                // search. The picker relies on the task returned
                // `PickerDelegate::update_matches` to detect when we are done
                // updating. So we have a placeholder task that completes when
                // this signal is send.
                let _ = signal_done.send(());
                res
            }));

        cx.notify();
        cx.spawn(async move |_, _| {
            let _ = match_updating_done.await;
        })
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        // Clicks (set_selected_index called immediately before confirm) require double-click.
        // Enter key proceeds immediately.
        let now = std::time::Instant::now();
        let is_click = self
            .last_selection_change_time
            .map(|t| now.duration_since(t) < CLICK_THRESHOLD)
            .unwrap_or(false);

        if is_click {
            let is_double_click = self
                .last_click
                .map(|(ix, t)| {
                    ix == self.selected_index && now.duration_since(t) < DOUBLE_CLICK_THRESHOLD
                })
                .unwrap_or(false);
            self.last_click = Some((self.selected_index, now));

            if !is_double_click {
                cx.focus_self(window);
                return;
            }
        }

        if self.open_results_in_new_tab {
            window.dispatch_action(Box::new(super::ToProjectSearch), cx);
            return;
        }

        let Some(selected_match) = self.selected_search_match().cloned() else {
            return;
        };
        self.open_match(&selected_match, None, true, window, cx);

        cx.emit(DismissEvent);
    }

    fn supports_multi_select(&self) -> bool {
        true
    }

    fn is_item_selected(&self, ix: usize) -> bool {
        let Some(search_match) = self.search_match_for_entry(ix) else {
            return false;
        };
        self.selected_matches
            .iter()
            .any(|selected| selected == search_match)
    }

    fn toggle_item_selected(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        // Headers and separators cannot participate in multi-selection.
        let Some(search_match) = self.search_match_for_entry(ix).cloned() else {
            return;
        };
        let selected = SelectedMatch(search_match);
        if let Some(position) = self
            .selected_matches
            .iter()
            .position(|existing| *existing == selected)
        {
            self.selected_matches.remove(position);
        } else {
            self.selected_matches.push(selected);
        }
        cx.notify();
    }

    fn selected_item_count(&self) -> usize {
        self.selected_matches.len()
    }

    fn clear_selection(&mut self, _cx: &mut Context<Picker<Self>>) {
        self.selected_matches.clear();
    }

    fn confirm_multi(
        &mut self,
        _secondary: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        let selected = std::mem::take(&mut self.selected_matches);
        if selected.is_empty() {
            return;
        }
        let count = selected.len();
        for (i, selected_match) in selected.iter().enumerate() {
            let is_last = i + 1 == count;
            self.open_match(&selected_match.0, None, is_last, window, cx);
        }
        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(DismissEvent);
    }

    fn try_get_preview_data_for_match(&self, _cx: &App) -> Option<picker::PreviewUpdate> {
        let m = self.selected_search_match()?;
        Some(picker::PreviewUpdate::from_buffer(
            m.buffer.clone(),
            picker::MatchLocation {
                anchor_range: m.anchor_range.clone(),
                range: m.range.clone(),
            },
        ))
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        self.render_match_impl(ix, selected, None, window, cx)
    }

    fn render_match_with_checkbox(
        &self,
        ix: usize,
        selected: bool,
        checkbox: AnyElement,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        self.render_match_impl(ix, selected, Some(checkbox), window, cx)
    }
}

impl Delegate {
    fn render_match_impl(
        &self,
        ix: usize,
        selected: bool,
        checkbox: Option<AnyElement>,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        match self.entries.get(ix)? {
            Entry::Match(match_index) => {
                let search_match = self.matches.get(*match_index)?;
                let file_name = search_match
                    .path
                    .path
                    .file_name()
                    .map(|name| name.to_string())
                    .unwrap_or_default();
                Some(
                    ListItem::new(ix)
                        .spacing(ListItemSpacing::Sparse)
                        .inset(true)
                        .toggle_state(selected)
                        .when_some(checkbox, |this, checkbox| this.start_slot(checkbox))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_2p5()
                                .justify_between()
                                .text_sm()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(render_matched_line(search_match, cx)),
                                )
                                .child(
                                    h_flex()
                                        .flex_none()
                                        .gap_1()
                                        .child(
                                            Label::new(file_name)
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new(search_match.line_number.to_string())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        ),
                                ),
                        )
                        .into_any_element(),
                )
            }
        }
    }
}

enum ImportedMatches {
    No,
    Yes,
}

async fn stream_results_to_picker(
    cancel_flag: Arc<AtomicBool>,
    text_finder_turning_into_project_search: Arc<AtomicBool>,
    picker: gpui::WeakEntity<Picker<Delegate>>,
    search_results: SearchResults<SearchResult>,
    imported_matches: ImportedMatches,
    cx: &mut AsyncApp,
) -> Option<SearchResults<SearchResult>> {
    let mut results_stream = std::pin::pin!(
        search_results
            .rx
            .clone()
            .ready_chunks(SEARCH_RESULTS_BATCH_SIZE)
    );

    // Project search enforces its ranges cap per file,
    // so one minified line slips through uncapped; cap it here.
    let cap = Search::MAX_SEARCH_RESULT_RANGES;
    let mut total_matches = 0;

    let mut clear_existing = matches!(imported_matches, ImportedMatches::No);
    while let Some(results) = results_stream.next().await {
        if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }

        let mut batch_matches = Vec::new();
        let mut limit_reached = false;

        for result in results {
            match result {
                SearchResult::Buffer { buffer, ranges } => {
                    let remaining = cap.saturating_sub(total_matches + batch_matches.len());
                    let capped = ranges.len().min(remaining);
                    let matches = Delegate::process_search_result(&buffer, &ranges[..capped], cx);
                    batch_matches.extend(matches);
                    if capped < ranges.len() {
                        limit_reached = true;
                        break;
                    }
                }
                SearchResult::LimitReached => {
                    limit_reached = true;
                }
                SearchResult::WaitingForScan | SearchResult::Searching => {}
            }
        }

        total_matches += batch_matches.len();

        picker
            .update(cx, |picker, cx| {
                let delegate = &mut picker.delegate;

                if clear_existing {
                    delegate.clear_results();
                    clear_existing = false;
                }

                delegate
                    .unique_files
                    .extend(batch_matches.iter().map(|m| &m.path).cloned());
                delegate.matches.extend(batch_matches);
                delegate.prepend_selected_matches();
                // Rebuild the grouped view and resnap the selection onto a
                // selectable row (the header/separator rows are not selectable).
                delegate.rebuild_entries();

                cx.notify();
            })
            .log_err();

        if limit_reached {
            break;
        }

        // Note the difference with the cancel flag. We need the results to be
        // processed before taking out the search result stream. The cancel flag
        // just needs to stop the search.
        if text_finder_turning_into_project_search.load(Ordering::Relaxed) {
            return Some(search_results);
        }

        smol::future::yield_now().await;
    }

    // An empty stream never enters the loop above, leaving the previous results
    // visible. Clear them unless this search was cancelled.
    if clear_existing && !cancel_flag.load(Ordering::SeqCst) {
        picker
            .update(cx, |picker, cx| {
                picker.delegate.clear_results();
                picker.delegate.prepend_selected_matches();
                picker.delegate.rebuild_entries();
                cx.notify();
            })
            .log_err();
    }

    None
}

/// Byte range around the match to render: a bounded slice of the matched line so rendering never scales with line length.
fn matched_line_window(
    snapshot: &language::BufferSnapshot,
    match_range: &Range<usize>,
    column: u32,
) -> Range<usize> {
    let line_start = match_range.start.saturating_sub(column as usize);
    let row = snapshot.offset_to_point(match_range.start).row;
    let line_end = snapshot.point_to_offset(text::Point::new(row, snapshot.line_len(row)));
    let start = snapshot.clip_offset(
        match_range
            .start
            .saturating_sub(MAX_MATCH_CONTEXT_BYTES)
            .max(line_start),
        text::Bias::Left,
    );
    let end = snapshot.clip_offset(
        (match_range.end + MAX_MATCH_CONTEXT_BYTES).min(line_end),
        text::Bias::Right,
    );
    start..end
}

/// Renders the matched source line with syntax highlighting, overlaying the
/// search match with a highlighted background and bold weight.
fn render_matched_line(search_match: &SearchMatch, cx: &App) -> StyledText {
    let settings = ThemeSettings::get_global(cx);
    let text_style = TextStyle {
        color: cx.theme().colors().text,
        font_family: settings.buffer_font.family.clone(),
        font_features: settings.buffer_font.features.clone(),
        font_fallbacks: settings.buffer_font.fallbacks.clone(),
        font_size: settings.buffer_font_size(cx).into(),
        font_weight: settings.buffer_font.weight,
        line_height: relative(1.),
        ..Default::default()
    };
    let search_match_style = HighlightStyle {
        background_color: Some(cx.theme().colors().search_match_background),
        font_weight: Some(gpui::FontWeight::BOLD),
        ..Default::default()
    };

    let snapshot = search_match.buffer.read(cx).snapshot();

    // Render a bounded window around the match, not the whole line,
    // so a minified single-line file stays cheap.
    let line_start_abs = search_match
        .range
        .start
        .saturating_sub(search_match.match_start_byte_column as usize);
    let window = matched_line_window(
        &snapshot,
        &search_match.range,
        search_match.match_start_byte_column,
    );
    let window_text: String = snapshot.text_for_range(window.clone()).collect();

    // Trim leading indentation only when the window starts at the line start;
    // a mid-line window already begins on content.
    let trim_offset = if window.start == line_start_abs {
        window_text.len() - window_text.trim_start().len()
    } else {
        0
    };
    let visible_start_abs = window.start + trim_offset;
    let visible_end_abs = window.end;
    let line_text = &window_text[trim_offset..];

    // Syntax highlights for the visible (trimmed) portion of the line, with
    // ranges relative to the start of the rendered text.
    let syntax_theme = cx.theme().syntax();
    let mut syntax_highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut current_offset = 0;
    for chunk in snapshot.chunks(
        visible_start_abs..visible_end_abs,
        LanguageAwareStyling {
            tree_sitter: true,
            diagnostics: false,
        },
    ) {
        let chunk_len = chunk.text.len();
        if let Some(style) = chunk
            .syntax_highlight_id
            .and_then(|id| syntax_theme.get(id).copied())
        {
            syntax_highlights.push((current_offset..current_offset + chunk_len, style));
        }
        current_offset += chunk_len;
    }

    // The search match range, clamped to the visible area and made relative to
    // the start of the rendered text.
    let match_start = search_match
        .range
        .start
        .clamp(visible_start_abs, visible_end_abs);
    let match_end = search_match
        .range
        .end
        .clamp(visible_start_abs, visible_end_abs);
    let match_highlight = (
        match_start - visible_start_abs..match_end - visible_start_abs,
        search_match_style,
    );

    let highlights = gpui::combine_highlights(syntax_highlights, [match_highlight]);

    StyledText::new(line_text.to_string()).with_default_highlights(&text_style, highlights)
}

impl Delegate {
    pub(crate) fn build_search_query(
        &mut self,
        query: &str,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<SearchQuery> {
        if query.is_empty() {
            return None;
        }

        self.sync_directory_from_editor(cx);

        // If the project contains multiple visible worktrees, we match the
        // include/exclude patterns against full paths to allow them to be
        // disambiguated. For single worktree projects we use worktree relative
        // paths for convenience.
        let match_full_paths = self.project(cx).read(cx).visible_worktrees(cx).count() > 1;
        let path_style = self.project(cx).read(cx).path_style(cx);
        let (mask_includes, mask_excludes) = if self.file_mask_enabled {
            parse_file_mask(&self.file_mask_text(cx))
        } else {
            (Vec::new(), Vec::new())
        };

        let mut files_to_include = PathMatcher::default();
        let mut files_to_exclude =
            matcher_from_patterns(&mask_excludes, path_style).unwrap_or_default();
        let mut open_buffers = None;

        match self.scope {
            FindScopeTab::InProject => {
                if !mask_includes.is_empty() {
                    files_to_include =
                        matcher_from_patterns(&mask_includes, path_style).unwrap_or_default();
                }
            }
            FindScopeTab::Module => {
                let module_id = self.selected_module.or_else(|| self.default_module(cx));
                if match_full_paths {
                    if let Some(module_id) = module_id
                        && let Some(worktree) = self.project(cx).read(cx).worktree_for_id(module_id, cx)
                    {
                        let root_name = worktree.read(cx).root_name().display(path_style);
                        let prefix = root_name.into_owned();
                        let patterns = scoped_include_patterns(Some(&prefix), &mask_includes, true);
                        files_to_include =
                            matcher_from_patterns(&patterns, path_style).unwrap_or_default();
                    }
                } else if !mask_includes.is_empty() {
                    files_to_include =
                        matcher_from_patterns(&mask_includes, path_style).unwrap_or_default();
                }
            }
            FindScopeTab::Directory => {
                let Some(directory) = self.resolve_directory(cx) else {
                    files_to_include =
                        matcher_from_patterns(&[EMPTY_SCOPE_PATTERN.to_string()], path_style)
                            .unwrap_or_default();
                    return self.finish_query(
                        query,
                        files_to_include,
                        files_to_exclude,
                        match_full_paths,
                        open_buffers,
                    );
                };
                if self.directory_recursive {
                    let prefix = directory_prefix(&directory, match_full_paths, self.project(cx), cx);
                    let patterns = scoped_include_patterns(prefix.as_deref(), &mask_includes, true);
                    files_to_include =
                        matcher_from_patterns(&patterns, path_style).unwrap_or_default();
                } else {
                    let paths = self.direct_child_file_patterns(&directory, match_full_paths, cx);
                    let paths = filter_paths_by_mask(paths, &mask_includes, path_style);
                    files_to_include = matcher_from_path_list(&paths, path_style);
                }
            }
            FindScopeTab::Scope => match self.named_scope {
                NamedScope::ProjectFiles => {
                    if !mask_includes.is_empty() {
                        files_to_include =
                            matcher_from_patterns(&mask_includes, path_style).unwrap_or_default();
                    }
                }
                NamedScope::OpenFiles => {
                    open_buffers = Some(self.open_file_buffers(cx));
                    if !mask_includes.is_empty() {
                        files_to_include =
                            matcher_from_patterns(&mask_includes, path_style).unwrap_or_default();
                    }
                }
                NamedScope::ChangedFiles => {
                    let paths = self.changed_file_patterns(match_full_paths, cx);
                    let paths = filter_paths_by_mask(paths, &mask_includes, path_style);
                    files_to_include = matcher_from_path_list(&paths, path_style);
                }
                NamedScope::CurrentFile => {
                    if let Some(buffer) = self.current_file_buffer(cx) {
                        open_buffers = Some(vec![buffer]);
                    } else {
                        open_buffers = Some(Vec::new());
                    }
                    if !mask_includes.is_empty() {
                        files_to_include =
                            matcher_from_patterns(&mask_includes, path_style).unwrap_or_default();
                    }
                }
            },
        }

        if !mask_excludes.is_empty() {
            let (_, existing_exclude) = self.project_search_view.read(cx).file_path_filters(cx);
            files_to_exclude = merge_matchers(files_to_exclude, existing_exclude, path_style);
        }

        self.finish_query(
            query,
            files_to_include,
            files_to_exclude,
            match_full_paths,
            open_buffers,
        )
    }

    fn finish_query(
        &self,
        query: &str,
        files_to_include: PathMatcher,
        files_to_exclude: PathMatcher,
        match_full_paths: bool,
        open_buffers: Option<Vec<Entity<Buffer>>>,
    ) -> Option<SearchQuery> {
        self.search_options
            .build_query(
                query,
                files_to_include,
                files_to_exclude,
                match_full_paths,
                open_buffers,
            )
            .log_err()
    }

    fn resolve_directory(&self, cx: &App) -> Option<ProjectPath> {
        let project = self.project(cx).read(cx);
        let path_style = project.path_style(cx);
        let text = self.directory_text.trim();
        if text.is_empty() {
            let worktree = project.visible_worktrees(cx).next()?;
            return Some(ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: RelPath::empty_arc(),
            });
        }

        if Path::new(text).is_absolute() {
            return project.project_path_for_absolute_path(Path::new(text), cx);
        }

        let relative = RelPath::new(Path::new(text), path_style).ok()?.into_owned();
        if let Some(first) = project.visible_worktrees(cx).next() {
            let worktree_id = first.read(cx).id();
            if first.read(cx).entry_for_path(&relative).is_some() || relative.is_empty() {
                return Some(ProjectPath {
                    worktree_id,
                    path: Arc::from(relative.as_rel_path()),
                });
            }
        }

        for worktree in project.visible_worktrees(cx) {
            let worktree_ref = worktree.read(cx);
            let root_name = worktree_ref.root_name();
            if let Ok(stripped) = relative.strip_prefix(root_name) {
                if worktree_ref.entry_for_path(stripped).is_some() || stripped.is_empty() {
                    return Some(ProjectPath {
                        worktree_id: worktree_ref.id(),
                        path: Arc::from(stripped),
                    });
                }
            }
        }

        let first = project.visible_worktrees(cx).next()?;
        Some(ProjectPath {
            worktree_id: first.read(cx).id(),
            path: Arc::from(relative.as_rel_path()),
        })
    }

    fn direct_child_file_patterns(
        &self,
        directory: &ProjectPath,
        match_full_paths: bool,
        cx: &App,
    ) -> Vec<String> {
        let project = self.project(cx).read(cx);
        let path_style = project.path_style(cx);
        let Some(worktree) = project.worktree_for_id(directory.worktree_id, cx) else {
            return Vec::new();
        };
        let worktree = worktree.read(cx);
        let root_name = worktree.root_name();
        worktree
            .child_entries(&directory.path)
            .filter(|entry| entry.is_file())
            .map(|entry| match_path_pattern(root_name, &entry.path, match_full_paths, path_style))
            .collect()
    }

    fn changed_file_patterns(&self, match_full_paths: bool, cx: &App) -> Vec<String> {
        let project = self.project(cx).read(cx);
        let path_style = project.path_style(cx);
        let mut paths = Vec::new();
        for repository in project.repositories(cx).values() {
            let snapshot: RepositorySnapshot = repository.read(cx).snapshot();
            for entry in snapshot.status() {
                if !entry.status.has_changes() || entry.status.is_deleted() {
                    continue;
                }
                let abs_path = snapshot.repo_path_to_abs_path(&entry.repo_path);
                let Some(project_path) = project.project_path_for_absolute_path(&abs_path, cx) else {
                    continue;
                };
                let Some(worktree) = project.worktree_for_id(project_path.worktree_id, cx) else {
                    continue;
                };
                paths.push(match_path_pattern(
                    worktree.read(cx).root_name(),
                    &project_path.path,
                    match_full_paths,
                    path_style,
                ));
            }
        }
        paths
    }

    fn open_file_buffers(&self, cx: &App) -> Vec<Entity<Buffer>> {
        self.project_search_view
            .read(cx)
            .workspace
            .upgrade()
            .map(|workspace| {
                workspace
                    .read(cx)
                    .items_of_type::<Editor>(cx)
                    .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    }

    fn current_file_buffer(&self, cx: &App) -> Option<Entity<Buffer>> {
        let workspace = self.project_search_view.read(cx).workspace.upgrade()?;
        let item = workspace.read(cx).active_item(cx)?;
        let editor = item.downcast::<Editor>()?;
        editor.read(cx).buffer().read(cx).as_singleton()
    }

    pub(crate) fn insert_newline(&mut self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(query_editor) = self.query_editor.clone() else {
            return;
        };
        self.query_multiline = true;
        query_editor.update(cx, |editor, cx| {
            editor.set_mode(editor::EditorMode::AutoHeight {
                min_lines: 1,
                max_lines: Some(3),
            });
            editor.insert("\n", window, cx);
        });
        if let Some(query_editor) = self.query_editor.as_ref() {
            window.focus(&query_editor.read(cx).focus_handle(cx), cx);
        }
    }

    pub(crate) fn focus_field(&self, backwards: bool, window: &mut Window, cx: &mut App) {
        let mut handles = Vec::new();
        if let Some(query_editor) = self.query_editor.as_ref() {
            handles.push(query_editor.read(cx).focus_handle(cx));
        }
        if self.file_mask_enabled {
            handles.push(
                self.project_search_view
                    .read(cx)
                    .included_files_editor()
                    .read(cx)
                    .focus_handle(cx),
            );
        }
        if self.scope == FindScopeTab::Directory
            && let Some(directory_editor) = self.directory_editor.as_ref()
        {
            handles.push(directory_editor.read(cx).focus_handle(cx));
        }
        if handles.is_empty() {
            return;
        }
        let current = handles
            .iter()
            .position(|handle| handle.is_focused(window))
            .unwrap_or(0);
        let next = if backwards {
            if current == 0 {
                handles.len() - 1
            } else {
                current - 1
            }
        } else {
            (current + 1) % handles.len()
        };
        if let Some(handle) = handles.get(next) {
            window.focus(handle, cx);
        }
    }

    /// Create things from MB
    pub(crate) fn process_search_result(
        buffer: &Entity<Buffer>,
        ranges: &[Range<Anchor>],
        cx: &AsyncApp,
    ) -> Vec<SearchMatch> {
        if ranges.is_empty() {
            return Vec::new();
        }

        buffer.read_with(cx, |buf, cx| {
            let file = buf.file();
            let path = file.map(|f| ProjectPath {
                worktree_id: f.worktree_id(cx),
                path: f.path().clone(),
            });
            let mut matches = Vec::new();
            for anchor_range in ranges {
                let start_offset: usize = buf.summary_for_anchor(&anchor_range.start);
                let end_offset: usize = buf.summary_for_anchor(&anchor_range.end);
                let point = buf.offset_to_point(start_offset);

                if let Some(path) = &path {
                    matches.push(SearchMatch {
                        path: path.clone(),
                        buffer: buffer.clone(),
                        anchor_range: anchor_range.clone(),
                        range: start_offset..end_offset,
                        match_start_byte_column: point.column,
                        line_number: point.row + 1,
                    });
                }
            }
            matches
        })
    }
}

fn parse_file_mask(text: &str) -> (Vec<String>, Vec<String>) {
    let mut includes = Vec::new();
    let mut excludes = Vec::new();
    for pattern in crate::project_search::split_glob_patterns(text) {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        if let Some(exclude) = pattern.strip_prefix('!') {
            let exclude = exclude.trim();
            if !exclude.is_empty() {
                excludes.extend(expand_file_mask(exclude));
            }
        } else {
            includes.extend(expand_file_mask(pattern));
        }
    }
    (includes, excludes)
}

fn expand_file_mask(mask: &str) -> Vec<String> {
    if mask.contains('/') || mask.contains('\\') || mask.starts_with("**") {
        vec![mask.to_string()]
    } else {
        vec![mask.to_string(), format!("**/{mask}")]
    }
}

fn matcher_from_patterns(patterns: &[String], path_style: PathStyle) -> Option<PathMatcher> {
    if patterns.is_empty() {
        None
    } else {
        PathMatcher::new(patterns, path_style).log_err()
    }
}

fn matcher_from_path_list(paths: &[String], path_style: PathStyle) -> PathMatcher {
    if paths.is_empty() {
        PathMatcher::new(&[EMPTY_SCOPE_PATTERN], path_style).unwrap_or_default()
    } else {
        PathMatcher::new(paths, path_style).unwrap_or_else(|_| {
            PathMatcher::new(&[EMPTY_SCOPE_PATTERN], path_style).unwrap_or_default()
        })
    }
}

fn merge_matchers(left: PathMatcher, right: PathMatcher, path_style: PathStyle) -> PathMatcher {
    let mut patterns = left
        .sources()
        .chain(right.sources())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    patterns.sort();
    patterns.dedup();
    matcher_from_patterns(&patterns, path_style).unwrap_or(left)
}

fn scoped_include_patterns(
    prefix: Option<&str>,
    mask_includes: &[String],
    recursive: bool,
) -> Vec<String> {
    match prefix {
        None | Some("") => {
            if mask_includes.is_empty() {
                Vec::new()
            } else {
                mask_includes.to_vec()
            }
        }
        Some(prefix) => {
            if mask_includes.is_empty() {
                if recursive {
                    vec![prefix.to_string(), format!("{prefix}/**")]
                } else {
                    vec![prefix.to_string()]
                }
            } else {
                mask_includes
                    .iter()
                    .flat_map(|mask| {
                        if recursive {
                            vec![format!("{prefix}/{mask}"), format!("{prefix}/**/{mask}")]
                        } else {
                            vec![format!("{prefix}/{mask}")]
                        }
                    })
                    .collect()
            }
        }
    }
}

fn directory_prefix(
    directory: &ProjectPath,
    match_full_paths: bool,
    project: &Entity<Project>,
    cx: &App,
) -> Option<String> {
    let project = project.read(cx);
    let path_style = project.path_style(cx);
    let worktree = project.worktree_for_id(directory.worktree_id, cx)?;
    let worktree = worktree.read(cx);
    if directory.path.is_empty() {
        if match_full_paths {
            Some(worktree.root_name().display(path_style).into_owned())
        } else {
            None
        }
    } else if match_full_paths {
        Some(
            worktree
                .root_name()
                .join(&directory.path)
                .display(path_style)
                .into_owned(),
        )
    } else {
        Some(directory.path.display(path_style).into_owned())
    }
}

fn match_path_pattern(
    root_name: &RelPath,
    path: &RelPath,
    match_full_paths: bool,
    path_style: PathStyle,
) -> String {
    if match_full_paths {
        root_name.join(path).display(path_style).into_owned()
    } else {
        path.display(path_style).into_owned()
    }
}

fn filter_paths_by_mask(
    paths: Vec<String>,
    mask_includes: &[String],
    path_style: PathStyle,
) -> Vec<String> {
    if mask_includes.is_empty() {
        return paths;
    }
    let Some(matcher) = matcher_from_patterns(mask_includes, path_style) else {
        return paths;
    };
    paths
        .into_iter()
        .filter(|path| {
            RelPath::new(Path::new(path), path_style)
                .ok()
                .is_some_and(|rel_path| matcher.is_match(rel_path.as_ref()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, TestAppContext, VisualTestContext};
    use project::search::{SearchQuery, SearchResult};
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::Path;
    use util::path;
    use util::paths::PathMatcher;
    use workspace::MultiWorkspace;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
    }

    async fn open_picker_for_project(
        project: Entity<Project>,
        cx: &mut TestAppContext,
    ) -> (Entity<Picker<Delegate>>, VisualTestContext) {
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let delegate = workspace
            .update_in(&mut cx, |workspace, window, cx| {
                Delegate::new(workspace, window, cx)
            })
            .await;
        let picker = cx.new_window_entity(|window, cx| Picker::list(delegate, window, cx));
        (picker, cx)
    }

    async fn run_search(
        picker: &Entity<Picker<Delegate>>,
        query: &str,
        cx: &mut VisualTestContext,
    ) {
        picker.update_in(cx, |picker, window, cx| {
            picker.set_query(query, window, cx);
        });
        cx.executor()
            .advance_clock(SEARCH_DEBOUNCE + Duration::from_millis(50));
        cx.run_until_parked();
    }

    fn matched_paths(picker: &Picker<Delegate>) -> Vec<String> {
        let mut paths = picker
            .delegate
            .matches
            .iter()
            .map(|search_match| search_match.path.path.as_unix_str().to_string())
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    }

    async fn project_with_file(cx: &mut TestAppContext, contents: String) -> Entity<Project> {
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/dir"), json!({ "sample.js": contents }))
            .await;
        Project::test(fs, [path!("/dir").as_ref()], cx).await
    }

    #[gpui::test]
    async fn test_finder_caps_matches_on_long_line(cx: &mut TestAppContext) {
        init_test(cx);

        let line = "return ".repeat(Search::MAX_SEARCH_RESULT_RANGES * 2);
        let project = project_with_file(cx, line).await;

        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |mw, _| mw.workspace().clone())
            .unwrap();

        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let delegate = workspace
            .update_in(cx, |workspace, window, cx| {
                Delegate::new(workspace, window, cx)
            })
            .await;
        let picker = cx.new_window_entity(|window, cx| Picker::list(delegate, window, cx));

        picker.update_in(cx, |picker, window, cx| {
            picker.set_query("return", window, cx)
        });

        // Search is debounced; advance past the debounce and let results stream in.
        cx.executor()
            .advance_clock(SEARCH_DEBOUNCE + Duration::from_millis(50));
        cx.run_until_parked();

        picker.read_with(cx, |picker, _| {
            assert_eq!(
                picker.delegate.matches.len(),
                Search::MAX_SEARCH_RESULT_RANGES
            );
        });
    }

    #[gpui::test]
    async fn test_builds_one_match_per_occurrence(cx: &mut TestAppContext) {
        init_test(cx);

        let line = "return ".repeat(2_000);
        let expected_matches = line.matches("return").count();
        let project = project_with_file(cx, line).await;

        let query = SearchQuery::text(
            "return",
            false,
            false,
            false,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            None,
        )
        .unwrap();

        let search = project.update(cx, |project, cx| project.search(query, cx));
        let async_cx = cx.to_async();
        let mut matches = Vec::new();
        while let Ok(SearchResult::Buffer { buffer, ranges }) = search.rx.recv().await {
            matches.extend(Delegate::process_search_result(&buffer, &ranges, &async_cx));
        }

        assert_eq!(matches.len(), expected_matches);
        assert!(matches.iter().all(|m| m.line_number == 1));
        assert!(
            matches
                .windows(2)
                .all(|pair| pair[0].match_start_byte_column < pair[1].match_start_byte_column)
        );
    }

    #[gpui::test]
    fn test_matched_line_window_is_bounded(cx: &mut gpui::TestAppContext) {
        let long_line = "abcdefghij".repeat(1_000_000);
        let buffer = cx.new(|cx| language::Buffer::local(long_line, cx));
        buffer.read_with(cx, |buffer, _| {
            let snapshot = buffer.snapshot();
            let match_range = 5_000_000..5_000_003;
            let column = match_range.start as u32; // single line, so column equals the offset
            let window = matched_line_window(&snapshot, &match_range, column);

            assert!(window.start <= match_range.start && window.end >= match_range.end);
            assert!(window.len() <= 2 * MAX_MATCH_CONTEXT_BYTES + match_range.len());
        });

        let buffer = cx.new(|cx| language::Buffer::local("    let foo = bar;", cx));
        buffer.read_with(cx, |buffer, _| {
            let snapshot = buffer.snapshot();
            let match_range = 8..11; // "foo"
            let window = matched_line_window(&snapshot, &match_range, match_range.start as u32);
            assert_eq!(window, 0..snapshot.len());
        });
    }

    #[gpui::test]
    async fn test_no_matches_clears_previous_results(cx: &mut TestAppContext) {
        init_test(cx);

        let project = project_with_file(cx, "Fruits – Banana, Apple, Mango".to_string()).await;
        let duration = SEARCH_DEBOUNCE + Duration::from_millis(50);
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();

        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let delegate = workspace
            .update_in(cx, |workspace, window, cx| {
                Delegate::new(workspace, window, cx)
            })
            .await;
        let picker = cx.new_window_entity(|window, cx| Picker::list(delegate, window, cx));

        picker.update_in(cx, |picker, window, cx| {
            picker.set_query("Banana", window, cx);
        });

        // Since search is debounced, we need to advance the clock and let the
        // results stream in.
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
        picker.read_with(cx, |picker, _cx| {
            assert_eq!(picker.delegate.matches.len(), 1);
        });

        picker.update_in(cx, |picker, window, cx| {
            picker.set_query("Pear", window, cx);
        });

        // Since search is debounced, we need to advance the clock and let the
        // results stream in.
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
        picker.read_with(cx, |picker, _cx| {
            assert!(picker.delegate.matches.is_empty());
            assert!(picker.delegate.entries.is_empty());
            assert!(picker.delegate.unique_files.is_empty());
        });
    }

    #[gpui::test]
    async fn test_scope_tabs_restrict_results(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/root_a"),
            json!({
                "src": { "a.rs": "needle in a", "nested": { "deep.rs": "needle in deep" } },
                "readme.rs": "needle in readme"
            }),
        )
        .await;
        fs.insert_tree(
            path!("/root_b"),
            json!({ "b.rs": "needle in b" }),
        )
        .await;
        let project = Project::test(
            fs,
            [path!("/root_a").as_ref(), path!("/root_b").as_ref()],
            cx,
        )
        .await;
        let (picker, mut cx) = open_picker_for_project(project.clone(), cx).await;

        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(
                matched_paths(picker),
                vec![
                    "b.rs".to_string(),
                    "readme.rs".to_string(),
                    "src/a.rs".to_string(),
                    "src/nested/deep.rs".to_string()
                ]
            );
        });

        let root_a = project.read_with(&cx, |project, cx| {
            project
                .visible_worktrees(cx)
                .find(|worktree| worktree.read(cx).root_name_str() == "root_a")
                .unwrap()
                .read(cx)
                .id()
        });
        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.scope = FindScopeTab::Module;
            picker.delegate.selected_module = Some(root_a);
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(
                matched_paths(picker),
                vec![
                    "readme.rs".to_string(),
                    "src/a.rs".to_string(),
                    "src/nested/deep.rs".to_string()
                ]
            );
        });

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.scope = FindScopeTab::Directory;
            picker.delegate.directory_text = "src".to_string();
            picker.delegate.directory_recursive = true;
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(
                matched_paths(picker),
                vec!["src/a.rs".to_string(), "src/nested/deep.rs".to_string()]
            );
        });

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.directory_recursive = false;
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(matched_paths(picker), vec!["src/a.rs".to_string()]);
        });
    }

    #[gpui::test]
    async fn test_named_scopes_restrict_results(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/project"),
            json!({
                ".git": {},
                "open.rs": "needle in open",
                "changed.rs": "needle in changed",
                "clean.rs": "needle in clean"
            }),
        )
        .await;
        fs.set_status_for_repo(
            path!("/project/.git").as_ref(),
            &[("changed.rs", git::status::FileStatus::worktree(git::status::StatusCode::Modified))],
        );
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;

        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        workspace
            .update_in(&mut cx, |workspace, window, cx| {
                workspace
                    .open_abs_path(
                        Path::new(path!("/project/open.rs")).into(),
                        workspace::OpenOptions::default(),
                        window,
                        cx,
                    )
                    .detach_and_log_err(cx);
            });
        cx.run_until_parked();

        let delegate = workspace
            .update_in(&mut cx, |workspace, window, cx| {
                Delegate::new(workspace, window, cx)
            })
            .await;
        let picker = cx.new_window_entity(|window, cx| Picker::list(delegate, window, cx));

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.scope = FindScopeTab::Scope;
            picker.delegate.named_scope = NamedScope::OpenFiles;
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(matched_paths(picker), vec!["open.rs".to_string()]);
        });

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.named_scope = NamedScope::CurrentFile;
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(matched_paths(picker), vec!["open.rs".to_string()]);
        });

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.named_scope = NamedScope::ChangedFiles;
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(matched_paths(picker), vec!["changed.rs".to_string()]);
        });

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.named_scope = NamedScope::ProjectFiles;
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(
                matched_paths(picker),
                vec![
                    "changed.rs".to_string(),
                    "clean.rs".to_string(),
                    "open.rs".to_string()
                ]
            );
        });
    }

    #[gpui::test]
    async fn test_file_mask_include_and_exclude(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/dir"),
            json!({
                "main.go": "needle in main",
                "main_test.go": "needle in test",
                "readme.md": "needle in readme"
            }),
        )
        .await;
        let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
        let (picker, mut cx) = open_picker_for_project(project, cx).await;

        picker.update_in(&mut cx, |picker, window, cx| {
            picker.delegate.file_mask_enabled = true;
            picker
                .delegate
                .project_search_view
                .read(cx)
                .included_files_editor()
                .clone()
                .update(cx, |editor, cx| {
                    editor.set_text("*.go, !*_test.go", window, cx);
                });
            picker.refresh(window, cx);
        });
        run_search(&picker, "needle", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(matched_paths(picker), vec!["main.go".to_string()]);
        });
    }

    #[gpui::test]
    async fn test_newline_query_matches_across_lines(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/dir"),
            json!({
                "sample.rs": "fn alpha() {\n    beta();\n}\n",
                "other.rs": "fn alpha() { beta(); }\n"
            }),
        )
        .await;
        let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
        let (picker, mut cx) = open_picker_for_project(project, cx).await;

        run_search(&picker, "alpha() {\n    beta();", &mut cx).await;
        picker.read_with(&cx, |picker, _| {
            assert_eq!(matched_paths(picker), vec!["sample.rs".to_string()]);
            assert_eq!(picker.delegate.matches.len(), 1);
        });
    }
}
