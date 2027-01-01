use std::{
    collections::HashMap,
    ops::Range,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use command_palette::{humanize_action_name, normalize_action_query};
use command_palette_hooks::CommandPaletteFilter;
use editor::Editor;
use file_icons::FileIcons;
use fuzzy_nucleo::{
    MaxResults, PathMatchOptions, StringMatchCandidate, StringMatchOptions, match_path_sets,
    match_strings_async,
};
use gpui::{
    Action, AnyElement, App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle,
    Focusable, ParentElement, Render, SharedString, Styled, Task, WeakEntity, Window, actions,
};
use language::{Buffer, SymbolKind};
use picker::{ErasedEditor, Picker, PickerDelegate};
use project::{
    PathMatchCandidateSet, Project, ProjectPath, Symbol, WorktreeId,
    search::{SearchQuery, SearchResult},
};
use project_symbols::open_symbol;
use settings_ui::SettingsSearchEntry;
use ui::{
    Button, ButtonCommon, ButtonSize, ButtonStyle, Checkbox, Clickable, HighlightedLabel,
    KeyBinding, ListItem, ListItemSpacing, ToggleState, Toggleable, prelude::*,
};
use util::{
    ResultExt,
    paths::{PathExt as _, PathMatcher},
    rel_path::RelPath,
};
use workspace::{ModalView, Workspace};

actions!(
    search_everywhere,
    [
        /// Opens Search Everywhere on the All tab, or closes it.
        Toggle,
        /// Opens Search Everywhere on the Files tab.
        ToggleFiles,
        /// Opens Search Everywhere on the Symbols tab.
        ToggleSymbols,
        /// Opens Search Everywhere on the Actions tab.
        ToggleActions,
        /// Switches to the next tab, keeping the query.
        NextTab,
        /// Switches to the previous tab, keeping the query.
        PreviousTab,
    ]
);

const ALL_TAB_GROUP_LIMIT: usize = 10;
const ALL_TAB_TOTAL_LIMIT: usize = 40;
const TAB_LIMIT: usize = 100;
const RECENT_FILES_LIMIT: usize = 15;
const POPUP_WIDTH_PX: f32 = 670.;

pub fn init(cx: &mut App) {
    cx.observe_new(SearchEverywhere::register).detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchTab {
    All,
    Classes,
    Files,
    Symbols,
    Actions,
    Text,
}

impl SearchTab {
    const ORDER: [SearchTab; 6] = [
        SearchTab::All,
        SearchTab::Classes,
        SearchTab::Files,
        SearchTab::Symbols,
        SearchTab::Actions,
        SearchTab::Text,
    ];

    fn label(self) -> &'static str {
        match self {
            SearchTab::All => "All",
            SearchTab::Classes => "Classes",
            SearchTab::Files => "Files",
            SearchTab::Symbols => "Symbols",
            SearchTab::Actions => "Actions",
            SearchTab::Text => "Text",
        }
    }

    fn position(self) -> usize {
        Self::ORDER
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default()
    }

    fn cycled(self, step: isize) -> SearchTab {
        let count = Self::ORDER.len() as isize;
        let next = (self.position() as isize + step).rem_euclid(count);
        Self::ORDER
            .get(next as usize)
            .copied()
            .unwrap_or(SearchTab::All)
    }

    fn includes_files(self) -> bool {
        matches!(self, SearchTab::All | SearchTab::Files)
    }

    fn includes_symbols(self) -> bool {
        matches!(
            self,
            SearchTab::All | SearchTab::Classes | SearchTab::Symbols
        )
    }

    fn includes_actions(self) -> bool {
        matches!(self, SearchTab::All | SearchTab::Actions)
    }

    fn includes_settings(self) -> bool {
        matches!(self, SearchTab::All | SearchTab::Actions)
    }

    fn includes_text(self) -> bool {
        matches!(self, SearchTab::All | SearchTab::Text)
    }
}

fn is_type_like(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Struct
            | SymbolKind::Interface
            | SymbolKind::Enum
            | SymbolKind::TypeParameter
    )
}

pub struct SearchEverywhere {
    picker: Entity<Picker<SearchEverywhereDelegate>>,
}

impl ModalView for SearchEverywhere {}

impl EventEmitter<DismissEvent> for SearchEverywhere {}

impl Focusable for SearchEverywhere {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for SearchEverywhere {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("SearchEverywhere")
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.cycle_tab(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.cycle_tab(-1, window, cx);
            }))
            .child(self.picker.clone())
    }
}

impl SearchEverywhere {
    fn register(workspace: &mut Workspace, _: Option<&mut Window>, _: &mut Context<Workspace>) {
        workspace.register_action(|workspace, _: &Toggle, window, cx| {
            Self::toggle(workspace, SearchTab::All, window, cx)
        });
        workspace.register_action(|workspace, _: &ToggleFiles, window, cx| {
            Self::toggle(workspace, SearchTab::Files, window, cx)
        });
        workspace.register_action(|workspace, _: &ToggleSymbols, window, cx| {
            Self::toggle(workspace, SearchTab::Symbols, window, cx)
        });
        workspace.register_action(|workspace, _: &ToggleActions, window, cx| {
            Self::toggle(workspace, SearchTab::Actions, window, cx)
        });
    }

    pub fn toggle(
        workspace: &mut Workspace,
        tab: SearchTab,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if let Some(existing) = workspace.active_modal::<SearchEverywhere>(cx) {
            let current_tab = existing.read(cx).picker.read(cx).delegate.tab;
            if tab == SearchTab::All || tab == current_tab {
                workspace.hide_modal(window, cx);
            } else {
                existing.update(cx, |this, cx| this.set_tab(tab, window, cx));
            }
            return;
        }

        if workspace.has_active_modal(window, cx) && !workspace.hide_modal(window, cx) {
            return;
        }

        let Some(previous_focus_handle) = window.focused(cx) else {
            return;
        };

        let weak_workspace = cx.weak_entity();
        let project = workspace.project().clone();
        let current_path = workspace
            .active_item(cx)
            .and_then(|item| item.project_path(cx));
        let recent_files = workspace
            .recent_navigation_history(Some(RECENT_FILES_LIMIT), cx)
            .into_iter()
            .map(|(project_path, _)| project_path)
            .collect();
        workspace.toggle_modal(window, cx, move |window, cx| {
            SearchEverywhere::new(
                tab,
                weak_workspace,
                project,
                current_path,
                recent_files,
                previous_focus_handle,
                window,
                cx,
            )
        });
    }

    fn new(
        tab: SearchTab,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        current_path: Option<ProjectPath>,
        recent_files: Vec<ProjectPath>,
        previous_focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = CommandPaletteFilter::try_global(cx);
        let mut actions = window
            .available_actions(cx)
            .into_iter()
            .filter(|action| !filter.is_some_and(|filter| filter.is_hidden(&**action)))
            .map(|action| ActionCommand {
                name: SharedString::default(),
                category: None,
                raw_name: SharedString::from(humanize_action_name(action.name())),
                action,
            })
            .map(ActionCommand::with_display_parts)
            .collect::<Vec<_>>();
        actions.sort_by(|left, right| left.name.cmp(&right.name));

        let delegate = SearchEverywhereDelegate {
            search_everywhere: cx.entity().downgrade(),
            workspace,
            project,
            previous_focus_handle,
            tab,
            current_path,
            recent_files,
            actions,
            settings: settings_ui::settings_search_entries(cx),
            entries: Vec::new(),
            selected_index: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            include_non_project: false,
            query: String::new(),
        };

        let picker = cx.new(|cx| {
            Picker::uniform_list(delegate, window, cx)
                .initial_width(rems_from_px(POPUP_WIDTH_PX))
                .reopenable(false, cx)
                .show_scrollbar(true)
        });
        Self { picker }
    }

    pub fn set_tab(&mut self, tab: SearchTab, window: &mut Window, cx: &mut Context<Self>) {
        self.picker
            .update(cx, |picker, cx| select_tab(picker, tab, window, cx));
    }

    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.picker.read(cx).delegate.tab.cycled(step);
        self.set_tab(tab, window, cx);
    }
}

fn select_tab(
    picker: &mut Picker<SearchEverywhereDelegate>,
    tab: SearchTab,
    window: &mut Window,
    cx: &mut Context<Picker<SearchEverywhereDelegate>>,
) {
    if picker.delegate.tab == tab {
        return;
    }
    picker.delegate.tab = tab;
    picker.refresh(window, cx);
    cx.notify();
}

struct ActionCommand {
    name: SharedString,
    category: Option<SharedString>,
    raw_name: SharedString,
    action: Box<dyn Action>,
}

fn title_case(text: &str) -> String {
    text.split_whitespace()
        .map(|word| {
            let mut characters = word.chars();
            match characters.next() {
                Some(first) => first.to_uppercase().chain(characters).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl ActionCommand {
    fn with_display_parts(mut self) -> Self {
        let (name, category) = match self.raw_name.split_once(": ") {
            Some((namespace, rest)) => {
                let namespace = title_case(namespace);
                let name = if rest.split_whitespace().count() == 1 {
                    format!("{} {namespace}", title_case(rest))
                } else {
                    title_case(rest)
                };
                (name, Some(SharedString::from(namespace)))
            }
            None => (title_case(&self.raw_name), None),
        };
        self.name = SharedString::from(name);
        self.category = category;
        self
    }
}

fn lowercase_characters(text: &str) -> Vec<(usize, char)> {
    text.char_indices()
        .map(|(offset, character)| (offset, character.to_lowercase().next().unwrap_or(character)))
        .collect()
}

fn find_contiguous(haystack: &[(usize, char)], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|start| {
        haystack[*start..*start + needle.len()]
            .iter()
            .map(|(_, character)| character)
            .eq(needle.iter())
    })
}

fn positions_for_range(
    text: &str,
    haystack: &[(usize, char)],
    start: usize,
    length: usize,
) -> Vec<usize> {
    haystack
        .iter()
        .skip(start)
        .take(length)
        .map(|(offset, _)| *offset)
        .filter(|offset| text.is_char_boundary(*offset))
        .collect()
}

/// Matches whole-query substrings first, then every query word as a substring,
/// so that "sum" does not match "submit" the way a subsequence match would.
fn match_substrings(text: &str, query: &str) -> Option<Vec<usize>> {
    let haystack = lowercase_characters(text);
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(Vec::new());
    }
    let needle = query.chars().collect::<Vec<_>>();
    if let Some(start) = find_contiguous(&haystack, &needle) {
        return Some(positions_for_range(text, &haystack, start, needle.len()));
    }
    let mut positions = Vec::new();
    for word in query.split_whitespace() {
        let word_characters = word.chars().collect::<Vec<_>>();
        let start = find_contiguous(&haystack, &word_characters)?;
        positions.extend(positions_for_range(
            text,
            &haystack,
            start,
            word_characters.len(),
        ));
    }
    positions.sort_unstable();
    positions.dedup();
    Some(positions)
}

/// Lower is better: exact, prefix, word start, other substring, anything else.
fn match_tier(text: &str, positions: &[usize], query: &str) -> u8 {
    let query = query.trim();
    if query.is_empty() {
        return 0;
    }
    if text.eq_ignore_ascii_case(query) {
        return 0;
    }
    match positions.first() {
        Some(0) => 1,
        Some(first) => {
            let preceded_by_boundary = text
                .get(..*first)
                .and_then(|before| before.chars().next_back())
                .is_some_and(|character| !character.is_alphanumeric());
            if preceded_by_boundary { 2 } else { 3 }
        }
        None => 4,
    }
}

struct FileEntry {
    project_path: ProjectPath,
    file_name: String,
    file_name_positions: Vec<usize>,
    directory: String,
    directory_positions: Vec<usize>,
}

struct SymbolEntry {
    symbol: Symbol,
    text: String,
    positions: Vec<usize>,
    location: String,
}

struct ActionEntry {
    index: usize,
    positions: Vec<usize>,
}

struct SettingEntry {
    index: usize,
    positions: Vec<usize>,
}

struct RankedEntry {
    tier: u8,
    source: u8,
    entry: Entry,
}

struct TextEntry {
    project_path: ProjectPath,
    line_text: String,
    match_range: Range<usize>,
    row: u32,
    column: u32,
    location: String,
}

enum Entry {
    Header(&'static str),
    File(FileEntry),
    Symbol(SymbolEntry),
    Action(ActionEntry),
    Setting(SettingEntry),
    Text(TextEntry),
}

pub struct SearchEverywhereDelegate {
    search_everywhere: WeakEntity<SearchEverywhere>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    previous_focus_handle: FocusHandle,
    tab: SearchTab,
    current_path: Option<ProjectPath>,
    recent_files: Vec<ProjectPath>,
    actions: Vec<ActionCommand>,
    settings: Vec<SettingsSearchEntry>,
    entries: Vec<Entry>,
    selected_index: usize,
    cancel_flag: Arc<AtomicBool>,
    include_non_project: bool,
    query: String,
}

struct FileMatches {
    entries: Vec<FileEntry>,
}

struct SymbolMatch {
    symbol: Symbol,
    positions: Vec<usize>,
    is_visible: bool,
    score: f64,
}

struct ActionMatch {
    index: usize,
    positions: Vec<usize>,
}

struct SettingMatch {
    index: usize,
    positions: Vec<usize>,
    tier: u8,
}

// A file from outside the project is a worktree of its own, whose relative path is only its name
// and so cannot tell it apart from a project file of the same name.
fn single_file_paths(project: &Project, cx: &App) -> HashMap<WorktreeId, Arc<Path>> {
    project
        .worktrees(cx)
        .filter_map(|worktree| {
            let worktree = worktree.read(cx);
            worktree
                .is_single_file()
                .then(|| (worktree.id(), worktree.abs_path()))
        })
        .collect()
}

fn file_entry_from_parts(
    project_path: ProjectPath,
    path_prefix: &RelPath,
    positions: &[usize],
    single_file_paths: &HashMap<WorktreeId, Arc<Path>>,
    path_style: util::paths::PathStyle,
) -> FileEntry {
    if let Some(abs_path) = single_file_paths.get(&project_path.worktree_id) {
        let file_name = abs_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let directory = abs_path
            .parent()
            .map(|parent| {
                format!(
                    "{}{}",
                    parent.compact().display(),
                    path_style.primary_separator()
                )
            })
            .unwrap_or_default();
        return FileEntry {
            project_path,
            file_name,
            file_name_positions: positions.to_vec(),
            directory,
            directory_positions: Vec::new(),
        };
    }
    let full_path = path_prefix.join(&project_path.path);
    let file_name = full_path.file_name().unwrap_or("").to_string();
    let file_name_start = full_path
        .as_unix_str()
        .len()
        .saturating_sub(file_name.len());
    let file_name_positions = positions
        .iter()
        .filter_map(|position| position.checked_sub(file_name_start))
        .collect();
    let directory = full_path
        .display(path_style)
        .trim_end_matches(&file_name)
        .to_string();
    let directory_positions = positions
        .iter()
        .copied()
        .filter(|position| *position < directory.len())
        .collect();
    FileEntry {
        project_path,
        file_name,
        file_name_positions,
        directory,
        directory_positions,
    }
}

impl SearchEverywhereDelegate {
    fn first_selectable_index(entries: &[Entry]) -> usize {
        entries
            .iter()
            .position(|entry| !matches!(entry, Entry::Header(_)))
            .unwrap_or(0)
    }

    fn search_files(
        &mut self,
        query: &str,
        limit: usize,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<FileMatches> {
        let path_style = self.project.read(cx).path_style(cx);
        let include_root_name = self.project.read(cx).visible_worktrees(cx).count() > 1;
        let single_file_paths = single_file_paths(self.project.read(cx), cx);

        if query.is_empty() {
            let project = self.project.read(cx);
            let entries = self
                .current_path
                .iter()
                .chain(
                    self.recent_files
                        .iter()
                        .filter(|project_path| self.current_path.as_ref() != Some(*project_path)),
                )
                .filter_map(|project_path| {
                    let worktree = project.worktree_for_id(project_path.worktree_id, cx)?;
                    let path_prefix = if include_root_name {
                        worktree.read(cx).root_name()
                    } else {
                        RelPath::empty()
                    };
                    Some(file_entry_from_parts(
                        project_path.clone(),
                        path_prefix,
                        &[],
                        &single_file_paths,
                        path_style,
                    ))
                })
                .take(limit)
                .collect();
            return Task::ready(FileMatches { entries });
        }

        let relative_to = self
            .current_path
            .as_ref()
            .map(|project_path| Arc::clone(&project_path.path));
        let include_non_project = self.include_non_project;
        let worktrees = if include_non_project {
            self.project.read(cx).worktrees(cx).collect::<Vec<_>>()
        } else {
            self.project
                .read(cx)
                .worktree_store()
                .read(cx)
                .visible_worktrees_and_single_files(cx)
                .collect::<Vec<_>>()
        };
        let candidate_sets = worktrees
            .into_iter()
            .map(|worktree| {
                let worktree = worktree.read(cx);
                PathMatchCandidateSet {
                    snapshot: worktree.snapshot(),
                    include_ignored: include_non_project
                        || worktree.root_entry().is_some_and(|entry| entry.is_ignored),
                    include_root_name,
                    candidates: project::Candidates::Files,
                }
            })
            .collect::<Vec<_>>();

        self.cancel_flag.store(true, Ordering::Release);
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_flag = self.cancel_flag.clone();
        let executor = cx.background_executor().clone();
        let query = query.to_string();
        cx.background_spawn(async move {
            let matches = match_path_sets(
                candidate_sets,
                &query,
                &relative_to,
                PathMatchOptions {
                    max_results: MaxResults::limit::<100>(),
                    cancel_flag: Some(cancel_flag),
                    ..Default::default()
                },
                executor,
            )
            .await;
            let entries = matches
                .into_iter()
                .take(limit)
                .map(|path_match| {
                    file_entry_from_parts(
                        ProjectPath {
                            worktree_id: WorktreeId::from_usize(path_match.worktree_id),
                            path: path_match.path.clone(),
                        },
                        &path_match.path_prefix,
                        &path_match.positions,
                        &single_file_paths,
                        path_style,
                    )
                })
                .collect();
            FileMatches { entries }
        })
    }

    fn symbol_location(&self, symbol: &Symbol, cx: &App) -> String {
        use project::lsp_store::SymbolLocation;

        let project = self.project.read(cx);
        let path_style = project.path_style(cx);
        let line_number = symbol.range.start.0.row + 1;
        let path = match &symbol.path {
            SymbolLocation::InProject(project_path) => {
                let mut path = project_path.path.to_rel_path_buf();
                if project.visible_worktrees(cx).count() > 1
                    && let Some(worktree) = project.worktree_for_id(project_path.worktree_id, cx)
                {
                    path = worktree.read(cx).root_name().join(&path);
                }
                path.display(path_style).into_owned()
            }
            SymbolLocation::OutsideProject { abs_path, .. } => {
                abs_path.to_string_lossy().into_owned()
            }
        };
        format!("{path}:{line_number}")
    }

    fn is_symbol_visible(&self, symbol: &Symbol, cx: &App) -> bool {
        use project::lsp_store::SymbolLocation;

        match &symbol.path {
            SymbolLocation::InProject(project_path) => self
                .project
                .read(cx)
                .entry_for_path(project_path, cx)
                .is_some_and(|entry| !entry.is_ignored),
            SymbolLocation::OutsideProject { .. } => false,
        }
    }

    fn set_entries(
        &mut self,
        files: Vec<FileEntry>,
        symbols: Vec<SymbolMatch>,
        actions: Vec<ActionMatch>,
        settings: Vec<SettingMatch>,
        texts: Vec<TextEntry>,
        cx: &mut Context<Picker<Self>>,
    ) {
        let flat_ranking = self.tab == SearchTab::All;
        let query = self.query.clone();
        let mut ranked = Vec::new();

        let recent_files_only = flat_ranking && query.is_empty();
        for file in files {
            let positions = file.file_name_positions.clone();
            ranked.push(RankedEntry {
                tier: match_tier(&file.file_name, &positions, &query),
                source: 1,
                entry: Entry::File(file),
            });
        }
        for symbol_match in symbols {
            let location = self.symbol_location(&symbol_match.symbol, cx);
            let text = symbol_match.symbol.label.text.clone();
            let tier = match_tier(&text, &symbol_match.positions, &query);
            ranked.push(RankedEntry {
                tier,
                source: 0,
                entry: Entry::Symbol(SymbolEntry {
                    text,
                    symbol: symbol_match.symbol,
                    positions: symbol_match.positions,
                    location,
                }),
            });
        }
        for action_match in actions {
            let tier = self.actions.get(action_match.index).map_or(4, |command| {
                match_tier(&command.name, &action_match.positions, &query)
            });
            ranked.push(RankedEntry {
                tier,
                source: 2,
                entry: Entry::Action(ActionEntry {
                    index: action_match.index,
                    positions: action_match.positions,
                }),
            });
        }
        for setting_match in settings {
            ranked.push(RankedEntry {
                tier: setting_match.tier,
                source: 4,
                entry: Entry::Setting(SettingEntry {
                    index: setting_match.index,
                    positions: setting_match.positions,
                }),
            });
        }
        for text in texts {
            ranked.push(RankedEntry {
                tier: u8::MAX,
                source: 3,
                entry: Entry::Text(text),
            });
        }

        if flat_ranking {
            ranked.sort_by_key(|ranked| (ranked.tier, ranked.source));
            ranked.truncate(ALL_TAB_TOTAL_LIMIT);
        }

        let mut entries = Vec::with_capacity(ranked.len() + 1);
        if recent_files_only && !ranked.is_empty() {
            entries.push(Entry::Header("Recent Files"));
        }
        entries.extend(ranked.into_iter().map(|ranked| ranked.entry));

        self.selected_index = Self::first_selectable_index(&entries);
        self.entries = entries;
        cx.notify();
    }

    fn render_tabs(&self, cx: &mut Context<Picker<Self>>) -> Div {
        h_flex()
            .h(ui::spec_rems(44.))
            .px(ui::spec_rems(8.))
            .gap(ui::spec_rems(2.))
            .flex_none()
            .items_center()
            .children(SearchTab::ORDER.into_iter().map(|tab| {
                let selected = tab == self.tab;
                h_flex()
                    .h(ui::spec_rems(26.))
                    .px(ui::spec_rems(5.))
                    .rounded(px(4.))
                    .border_1()
                    .map(|this| {
                        let colors = cx.theme().colors();
                        if selected {
                            this.border_color(colors.border_selected)
                                .bg(cx.theme().status().info_background)
                        } else {
                            this.border_color(gpui::transparent_black())
                        }
                    })
                    .child(
                        Button::new(("search-everywhere-tab", tab.position()), tab.label())
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .toggle_state(selected)
                            .on_click(cx.listener(move |picker, _, window, cx| {
                                select_tab(picker, tab, window, cx);
                            })),
                    )
            }))
            .child(div().flex_1())
            .child(
                Checkbox::new(
                    "search-everywhere-include-non-project",
                    ToggleState::from(self.include_non_project),
                )
                .label("Include non-project items")
                .label_size(LabelSize::Small)
                .on_click(cx.listener(
                    |picker, state: &ToggleState, window, cx| {
                        picker.delegate.include_non_project = state.selected();
                        picker.refresh(window, cx);
                    },
                )),
            )
    }

    fn selected_location_text(&self) -> Option<String> {
        match self.entries.get(self.selected_index)? {
            Entry::File(file) => Some(format!("{}{}", file.directory, file.file_name)),
            Entry::Symbol(symbol) => Some(symbol.location.clone()),
            Entry::Text(text) => Some(text.location.clone()),
            Entry::Header(_) | Entry::Action(_) | Entry::Setting(_) => None,
        }
    }

    fn search_text(
        &self,
        query: &str,
        limit: usize,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Task<Vec<TextEntry>>> {
        let search_query = SearchQuery::text(
            query,
            false,
            false,
            self.include_non_project,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            Option::<Vec<Entity<Buffer>>>::None,
        )
        .log_err()?;
        let results = self
            .project
            .update(cx, |project, cx| project.search(search_query, cx));
        let project = self.project.clone();
        let path_style = project.read(cx).path_style(cx);
        let multiple_roots = project.read(cx).visible_worktrees(cx).count() > 1;
        let root_names = project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (worktree.id(), worktree.root_name_str().to_string())
            })
            .collect::<Vec<_>>();
        Some(cx.spawn(async move |_, cx| {
            let _search_task = results.task_handle;
            let mut entries = Vec::new();
            while entries.len() < limit {
                let Ok(result) = results.rx.recv().await else {
                    break;
                };
                let SearchResult::Buffer { buffer, ranges } = result else {
                    if matches!(result, SearchResult::LimitReached) {
                        break;
                    }
                    continue;
                };
                let found = buffer.read_with(cx, |buffer, cx| {
                    let file = buffer.file()?;
                    let project_path = ProjectPath {
                        worktree_id: file.worktree_id(cx),
                        path: file.path().clone(),
                    };
                    let path_text = project_path.path.display(path_style).into_owned();
                    let display_path = match root_names
                        .iter()
                        .find(|(worktree_id, _)| *worktree_id == project_path.worktree_id)
                    {
                        Some((_, root_name)) if multiple_roots => {
                            format!("{root_name}/{path_text}")
                        }
                        _ => path_text,
                    };
                    let snapshot = buffer.snapshot();
                    Some(
                        ranges
                            .iter()
                            .map(|range| {
                                let start: usize = snapshot.summary_for_anchor(&range.start);
                                let end: usize = snapshot.summary_for_anchor(&range.end);
                                let point = snapshot.offset_to_point(start);
                                let line_start =
                                    snapshot.point_to_offset(text::Point::new(point.row, 0));
                                let line_end = snapshot.point_to_offset(text::Point::new(
                                    point.row,
                                    snapshot.line_len(point.row),
                                ));
                                let full_line: String =
                                    snapshot.text_for_range(line_start..line_end).collect();
                                let trimmed = full_line.trim_start();
                                let visible_start = line_end - trimmed.len();
                                let relative_start = start.saturating_sub(visible_start);
                                let relative_end = end
                                    .saturating_sub(visible_start)
                                    .min(trimmed.len())
                                    .max(relative_start.min(trimmed.len()));
                                TextEntry {
                                    project_path: project_path.clone(),
                                    line_text: trimmed.to_string(),
                                    match_range: relative_start.min(trimmed.len())..relative_end,
                                    row: point.row,
                                    column: point.column,
                                    location: format!("{display_path}:{}", point.row + 1),
                                }
                            })
                            .collect::<Vec<_>>(),
                    )
                });
                if let Some(found) = found {
                    entries.extend(found);
                }
            }
            entries.truncate(limit);
            entries
        }))
    }

    fn render_row(
        ix: usize,
        selected: bool,
        icon: Icon,
        primary: impl IntoElement,
        secondary: impl IntoElement,
    ) -> ListItem {
        ListItem::new(ix)
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected)
            .start_slot(icon.color(Color::Muted).size(IconSize::Small))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .justify_between()
                    .child(div().flex_none().max_w_2_3().child(primary))
                    .child(div().min_w_0().overflow_hidden().child(secondary)),
            )
    }
}

impl PickerDelegate for SearchEverywhereDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "search everywhere"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search everywhere...".into()
    }

    fn match_count(&self) -> usize {
        self.entries.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
        cx.notify();
    }

    fn can_select(&self, ix: usize, _window: &mut Window, _cx: &mut Context<Picker<Self>>) -> bool {
        self.entries
            .get(ix)
            .is_some_and(|entry| !matches!(entry, Entry::Header(_)))
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let tab = self.tab;
        let query = query.trim().to_string();
        self.query = query.clone();
        let limit = if tab == SearchTab::All {
            ALL_TAB_GROUP_LIMIT
        } else {
            TAB_LIMIT
        };
        let file_limit = if query.is_empty() {
            RECENT_FILES_LIMIT
        } else {
            limit
        };

        let files_task = if tab.includes_files() {
            self.search_files(&query, file_limit, cx)
        } else {
            Task::ready(FileMatches {
                entries: Vec::new(),
            })
        };

        // Workspace symbols need a query; an empty one would ask the language
        // servers for every symbol in the project.
        let symbol_query = query
            .rsplit_once("::")
            .map_or(query.as_str(), |(_, suffix)| suffix)
            .to_string();
        let symbols_task = (tab.includes_symbols() && !symbol_query.is_empty()).then(|| {
            self.project
                .update(cx, |project, cx| project.symbols(&symbol_query, cx))
        });

        let text_task = (tab.includes_text() && !query.is_empty())
            .then(|| self.search_text(&query, limit, cx))
            .flatten();
        let include_non_project = self.include_non_project;

        let action_candidates = (tab.includes_actions()
            && (tab == SearchTab::Actions || !query.is_empty()))
        .then(|| {
            self.actions
                .iter()
                .enumerate()
                .map(|(index, command)| (index, command.name.clone(), command.raw_name.clone()))
                .collect::<Vec<_>>()
        });
        let setting_candidates = (tab.includes_settings() && !query.is_empty()).then(|| {
            self.settings
                .iter()
                .enumerate()
                .map(|(index, setting)| (index, setting.title.clone()))
                .collect::<Vec<_>>()
        });
        let action_query = normalize_action_query(&query);
        let executor = cx.background_executor().clone();

        cx.spawn_in(window, async move |picker, cx| {
            let files = files_task.await;
            let texts = match text_task {
                Some(task) => task.await,
                None => Vec::new(),
            };

            let symbols = match symbols_task {
                Some(task) => task.await.log_err().unwrap_or_default(),
                None => Vec::new(),
            };
            let symbols = if tab == SearchTab::Classes {
                symbols
                    .into_iter()
                    .filter(|symbol| is_type_like(symbol.kind))
                    .collect()
            } else {
                symbols
            };

            let visibility = picker
                .update(cx, |picker, cx| {
                    symbols
                        .iter()
                        .map(|symbol| picker.delegate.is_symbol_visible(symbol, cx))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            let symbol_candidates = symbols
                .iter()
                .enumerate()
                .map(|(index, symbol)| StringMatchCandidate::new(index, symbol.label.filter_text()))
                .collect::<Vec<_>>();
            let symbol_matches = match_strings_async(
                Arc::new(symbol_candidates),
                &symbol_query,
                StringMatchOptions {
                    max_results: MaxResults::limit::<100>(),
                    ..Default::default()
                },
                executor,
            )
            .await;
            let mut symbol_matches = symbol_matches
                .into_iter()
                .filter_map(|string_match| {
                    let symbol = symbols.get(string_match.candidate_id)?.clone();
                    let filter_start = symbol.label.filter_range.start;
                    let is_visible = visibility
                        .get(string_match.candidate_id)
                        .copied()
                        .unwrap_or(false);
                    if !is_visible && !include_non_project {
                        return None;
                    }
                    Some(SymbolMatch {
                        is_visible,
                        score: string_match.score,
                        positions: string_match
                            .positions
                            .iter()
                            .map(|position| position + filter_start)
                            .collect(),
                        symbol,
                    })
                })
                .collect::<Vec<_>>();
            symbol_matches.sort_by(|left, right| {
                right
                    .is_visible
                    .cmp(&left.is_visible)
                    .then_with(|| right.score.total_cmp(&left.score))
                    .then_with(|| left.symbol.name.cmp(&right.symbol.name))
            });
            symbol_matches.truncate(limit);

            let action_matches = match action_candidates {
                Some(candidates) => {
                    let mut matches = candidates
                        .into_iter()
                        .filter_map(|(index, name, raw_name)| {
                            let (positions, tier) = match match_substrings(&name, &action_query) {
                                Some(positions) => {
                                    let tier = match_tier(&name, &positions, &action_query);
                                    (positions, tier)
                                }
                                None => (
                                    Vec::new(),
                                    match_substrings(&raw_name, &action_query).map(|_| 4)?,
                                ),
                            };
                            let length = if action_query.is_empty() {
                                0
                            } else {
                                name.len()
                            };
                            Some((tier, length, ActionMatch { index, positions }))
                        })
                        .collect::<Vec<_>>();
                    matches.sort_by_key(|(tier, length, _)| (*tier, *length));
                    matches
                        .into_iter()
                        .take(limit)
                        .map(|(_, _, action_match)| action_match)
                        .collect()
                }
                None => Vec::new(),
            };

            let setting_matches = match setting_candidates {
                Some(candidates) => {
                    let mut matches = candidates
                        .into_iter()
                        .filter_map(|(index, title)| {
                            let positions = match_substrings(&title, &action_query)?;
                            let tier = match_tier(&title, &positions, &action_query);
                            Some(SettingMatch {
                                index,
                                positions,
                                tier,
                            })
                        })
                        .collect::<Vec<_>>();
                    matches.sort_by_key(|setting_match| setting_match.tier);
                    matches.truncate(limit);
                    matches
                }
                None => Vec::new(),
            };

            picker
                .update(cx, |picker, cx| {
                    picker.delegate.set_entries(
                        files.entries,
                        symbol_matches,
                        action_matches,
                        setting_matches,
                        texts,
                        cx,
                    );
                })
                .log_err();
        })
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry) = self.entries.get(self.selected_index) else {
            return;
        };
        match entry {
            Entry::Header(_) => {}
            Entry::File(file) => {
                let project_path = file.project_path.clone();
                let workspace = self.workspace.clone();
                let task = workspace
                    .update(cx, |workspace, cx| {
                        let pane =
                            secondary.then(|| workspace.adjacent_pane(window, cx).downgrade());
                        workspace.open_path(project_path, pane, true, window, cx)
                    })
                    .log_err();
                if let Some(task) = task {
                    task.detach_and_log_err(cx);
                }
                cx.emit(DismissEvent);
            }
            Entry::Symbol(symbol) => {
                open_symbol(
                    self.workspace.clone(),
                    &self.project,
                    symbol.symbol.clone(),
                    secondary,
                    window,
                    cx,
                );
                cx.emit(DismissEvent);
            }
            Entry::Text(text) => {
                let project_path = text.project_path.clone();
                let point = text::Point::new(text.row, text.column);
                let workspace = self.workspace.clone();
                let task = workspace
                    .update(cx, |workspace, cx| {
                        let pane =
                            secondary.then(|| workspace.adjacent_pane(window, cx).downgrade());
                        workspace.open_path(project_path, pane, true, window, cx)
                    })
                    .log_err();
                if let Some(task) = task {
                    cx.spawn_in(window, async move |_, cx| {
                        let item = task.await?;
                        if let Some(editor) = item.downcast::<Editor>() {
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
                cx.emit(DismissEvent);
            }
            Entry::Setting(setting) => {
                let Some(setting) = self.settings.get(setting.index) else {
                    return;
                };
                let action = zed_actions::OpenSettingsAt {
                    path: setting.path.to_string(),
                    target: None,
                };
                window.focus(&self.previous_focus_handle, cx);
                cx.emit(DismissEvent);
                window.dispatch_action(Box::new(action), cx);
            }
            Entry::Action(action) => {
                let Some(command) = self.actions.get(action.index) else {
                    return;
                };
                let action = command.action.boxed_clone();
                window.focus(&self.previous_focus_handle, cx);
                cx.emit(DismissEvent);
                window.dispatch_action(action, cx);
            }
        }
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.search_everywhere
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .ok();
    }

    fn render_editor(
        &self,
        editor: &Arc<dyn ErasedEditor>,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Div> {
        let border_color = cx.theme().colors().border;
        let field = editor.render(window, cx);
        Some(
            v_flex()
                .child(self.render_tabs(cx).border_b_1().border_color(border_color))
                .child(
                    ui::large_search_field(
                        h_flex()
                            .gap_2()
                            .child(
                                Icon::new(IconName::MagnifyingGlass)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(div().flex_1().child(field))
                            .child(
                                Label::new("Type / to see commands")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                        cx,
                    )
                    .border_b_1()
                    .border_color(border_color),
                ),
        )
    }

    fn render_footer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        let location = self.selected_location_text().unwrap_or_default();
        Some(
            ui::popup_footer(cx)
                .justify_between()
                .child(
                    Label::new(location)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .child(
                            Label::new("Open In Right Split")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(KeyBinding::for_action(&menu::SecondaryConfirm, cx)),
                )
                .into_any_element(),
        )
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        match self.entries.get(ix)? {
            Entry::Text(text) => {
                let icon = FileIcons::get_icon(text.project_path.path.as_std_path(), cx)
                    .map(Icon::from_path)
                    .unwrap_or_else(|| Icon::new(IconName::File));
                Some(Self::render_row(
                    ix,
                    selected,
                    icon,
                    HighlightedLabel::new(
                        text.line_text.clone(),
                        (text.match_range.start..text.match_range.end).collect(),
                    )
                    .boxed_highlights()
                    .truncate(),
                    Label::new(text.location.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate_start(),
                ))
            }
            Entry::Header(title) => Some(
                ListItem::new(ix)
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .disabled(true)
                    .child(
                        Label::new(*title)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            ),
            Entry::File(file) => {
                let icon = FileIcons::get_icon(Path::new(&file.file_name), cx)
                    .map(Icon::from_path)
                    .unwrap_or_else(|| Icon::new(IconName::File));
                let file_color = self
                    .project
                    .read(cx)
                    .project_path_git_status(&file.project_path, cx)
                    .map(|status| {
                        if status.is_conflicted() {
                            Color::Conflict
                        } else if status.is_deleted() {
                            Color::Deleted
                        } else if status.is_created() {
                            Color::Created
                        } else if status.is_modified() {
                            Color::Modified
                        } else {
                            Color::Default
                        }
                    })
                    .unwrap_or(Color::Default);
                Some(Self::render_row(
                    ix,
                    selected,
                    icon,
                    HighlightedLabel::new(file.file_name.clone(), file.file_name_positions.clone())
                        .boxed_highlights()
                        .color(file_color)
                        .truncate(),
                    HighlightedLabel::new(file.directory.clone(), file.directory_positions.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate_start(),
                ))
            }
            Entry::Symbol(symbol) => {
                let icon_name = if is_type_like(symbol.symbol.kind) {
                    IconName::Box
                } else {
                    IconName::Code
                };
                let secondary = match &symbol.symbol.container_name {
                    Some(container) if !container.is_empty() => {
                        format!("{container} - {}", symbol.location)
                    }
                    _ => symbol.location.clone(),
                };
                Some(Self::render_row(
                    ix,
                    selected,
                    Icon::new(icon_name),
                    HighlightedLabel::new(symbol.text.clone(), symbol.positions.clone())
                        .boxed_highlights()
                        .truncate(),
                    Label::new(secondary)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ))
            }
            Entry::Setting(setting_entry) => {
                let setting = self.settings.get(setting_entry.index)?;
                let location = if setting.section.is_empty() || setting.section == setting.page {
                    format!("Settings: {} | {}", setting.category, setting.page)
                } else {
                    format!(
                        "Settings: {} | {} | {}",
                        setting.category, setting.page, setting.section
                    )
                };
                Some(Self::render_row(
                    ix,
                    selected,
                    Icon::new(IconName::Settings),
                    HighlightedLabel::new(setting.title.clone(), setting_entry.positions.clone())
                        .boxed_highlights()
                        .truncate(),
                    Label::new(location)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ))
            }
            Entry::Action(action) => {
                let command = self.actions.get(action.index)?;
                Some(Self::render_row(
                    ix,
                    selected,
                    Icon::new(IconName::BoltOutlined),
                    h_flex()
                        .gap_2()
                        .child(
                            HighlightedLabel::new(command.name.clone(), action.positions.clone())
                                .boxed_highlights()
                                .truncate(),
                        )
                        .child(KeyBinding::for_action_in(
                            &*command.action,
                            &self.previous_focus_handle,
                            cx,
                        )),
                    Label::new(command.category.clone().unwrap_or_default())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;
    use workspace::{AppState, MultiWorkspace};

    fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
        cx.update(|cx| {
            let state = AppState::test(cx);
            AppState::set_global(state.clone(), cx);
            theme::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            super::init(cx);
            state
        })
    }

    async fn open_popup(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<Picker<SearchEverywhereDelegate>>,
        &mut VisualTestContext,
    ) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree("/root", json!({ "alpha.txt": "", "beta.txt": "" }))
            .await;
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.dispatch_action(Toggle);
        let picker = workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<SearchEverywhere>(cx)
                .expect("search everywhere should be open")
                .read(cx)
                .picker
                .clone()
        });
        (workspace, picker, cx)
    }

    #[gpui::test]
    async fn test_switching_tabs_keeps_the_query(cx: &mut TestAppContext) {
        let (_workspace, picker, cx) = open_popup(cx).await;
        cx.simulate_input("alpha");
        cx.dispatch_action(NextTab);
        cx.run_until_parked();
        picker.read_with(cx, |picker, cx| {
            assert_eq!(picker.delegate.tab, SearchTab::Classes);
            assert_eq!(picker.query(cx), "alpha");
        });
        cx.dispatch_action(PreviousTab);
        cx.dispatch_action(PreviousTab);
        cx.run_until_parked();
        picker.read_with(cx, |picker, cx| {
            assert_eq!(picker.delegate.tab, SearchTab::Text);
            assert_eq!(picker.query(cx), "alpha");
        });
    }

    #[gpui::test]
    async fn test_files_tab_finds_files(cx: &mut TestAppContext) {
        let (_workspace, picker, cx) = open_popup(cx).await;
        cx.dispatch_action(NextTab);
        cx.dispatch_action(NextTab);
        cx.simulate_input("alpha");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.tab, SearchTab::Files);
            let names = picker
                .delegate
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::File(file) => Some(file.file_name.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(names, vec!["alpha.txt"]);
        });
    }

    #[gpui::test]
    async fn test_same_file_name_outside_the_project_shows_its_directory(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        let fs = app_state.fs.as_fake();
        fs.insert_tree("/root", json!({ "main.go": "" })).await;
        fs.insert_tree("/elsewhere", json!({ "main.go": "" })).await;
        let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
        // Held because an outside file's worktree lives only as long as its buffer.
        let _outside_buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/elsewhere/main.go", cx)
            })
            .await
            .expect("open a file outside the project");
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.dispatch_action(ToggleFiles);
        cx.simulate_input("main");
        cx.run_until_parked();

        let picker = workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<SearchEverywhere>(cx)
                .expect("search everywhere should be open")
                .read(cx)
                .picker
                .clone()
        });
        picker.read_with(cx, |picker, _| {
            let mut rows = picker
                .delegate
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::File(file) => Some((file.file_name.as_str(), file.directory.as_str())),
                    _ => None,
                })
                .collect::<Vec<_>>();
            rows.sort();
            assert_eq!(rows, vec![("main.go", ""), ("main.go", "/elsewhere/")]);
        });
    }

    #[gpui::test]
    async fn test_actions_tab_lists_known_action(cx: &mut TestAppContext) {
        let (_workspace, picker, cx) = open_popup(cx).await;
        cx.dispatch_action(PreviousTab);
        cx.dispatch_action(PreviousTab);
        cx.simulate_input("menu: cancel");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.tab, SearchTab::Actions);
            let found = picker.delegate.entries.iter().any(|entry| match entry {
                Entry::Action(action) => picker
                    .delegate
                    .actions
                    .get(action.index)
                    .is_some_and(|command| command.name == "Cancel Menu"),
                _ => false,
            });
            assert!(found, "expected `Cancel Menu` in the actions list");
        });
    }

    #[gpui::test]
    async fn test_all_tab_includes_settings(cx: &mut TestAppContext) {
        let (_workspace, picker, cx) = open_popup(cx).await;
        cx.simulate_input("font size");
        cx.run_until_parked();
        picker.read_with(cx, |picker, _| {
            let setting_paths = picker
                .delegate
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Setting(setting) => picker.delegate.settings.get(setting.index),
                    _ => None,
                })
                .map(|setting| setting.path.to_string())
                .collect::<Vec<_>>();
            assert!(
                setting_paths.iter().any(|path| path == "buffer_font_size"),
                "expected the buffer font size setting, got {setting_paths:?}"
            );
        });
    }

    #[test]
    fn test_action_names_are_humanised() {
        let command = ActionCommand {
            name: SharedString::default(),
            category: None,
            raw_name: "git panel: toggle".into(),
            action: Box::new(Toggle),
        }
        .with_display_parts();
        assert_eq!(command.name, "Toggle Git Panel");
        assert_eq!(command.category.as_deref(), Some("Git Panel"));

        let command = ActionCommand {
            name: SharedString::default(),
            category: None,
            raw_name: "editor: submit diff review comment".into(),
            action: Box::new(Toggle),
        }
        .with_display_parts();
        assert_eq!(command.name, "Submit Diff Review Comment");
        assert_eq!(command.category.as_deref(), Some("Editor"));
    }

    #[test]
    fn test_action_matching_is_contiguous() {
        assert_eq!(
            match_substrings("Resume Program", "sum"),
            Some(vec![2, 3, 4])
        );
        assert_eq!(match_substrings("Submit Diff Review Comment", "sum"), None);
        assert!(match_substrings("Toggle Git Panel", "git toggle").is_some());
        assert_eq!(match_tier("Resume Program", &[2, 3, 4], "sum"), 3);
        assert_eq!(match_tier("Sum Values", &[0, 1, 2], "sum"), 1);
        assert_eq!(match_tier("Super Sum", &[6, 7, 8], "sum"), 2);
    }
}
