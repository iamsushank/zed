use crate::scroll::ScrollAmount;
use fuzzy::{StringMatch, StringMatchCandidate};
use gpui::{
    AnyElement, App, BoxShadow, Entity, Focusable, FontWeight, HighlightStyle, ImageSource,
    KeyContext, KeybindingKeystroke, ListSizingBehavior, Resource, ScrollHandle, ScrollStrategy,
    SharedString, Size, StrikethroughStyle, StyledText, Task, TaskExt, UniformListScrollHandle,
    div, hsla, img, px, uniform_list,
};
use itertools::Itertools;
use language::CodeLabel;
use language::{Buffer, LanguageName, LanguageRegistry};
use lsp::{CompletionItemKind, CompletionItemTag};
use markdown::{CopyButtonVisibility, Markdown, MarkdownElement};
use multi_buffer::Anchor;
use ordered_float::OrderedFloat;
use project::lsp_store::CompletionDocumentation;
use project::{CodeAction, Completion, CompletionGroup, TaskSourceKind};
use project::{CompletionDisplayOptions, CompletionSource};
use task::DebugScenario;
use task::TaskContext;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    cell::RefCell,
    cmp::{Reverse, min},
    iter,
    ops::Range,
    rc::Rc,
};
use task::ResolvedTask;
use ui::{
    Divider, ListItem, ListSubHeader, Popover, ScrollAxes, Scrollbars, Tooltip, WithScrollbar,
    prelude::*,
};
use util::ResultExt;
use workspace::tasks::{RunExecutor, run_executors_for};

use crate::hover_popover::{hover_markdown_style, open_markdown_url};
use crate::{
    CodeActionProvider, CompletionId, CompletionProvider, DisplayRow, Editor, EditorStyle,
    ResolvedTasks,
    actions::{
        ConfirmCodeAction, ConfirmCompletion, ConfirmCompletionInsert, ConfirmCompletionReplace,
    },
    split_words, styled_runs_for_code_label,
};
use crate::{CodeActionSource, EditorSettings};
use collections::{HashMap, HashSet, VecDeque};
use settings::{CompletionDetailAlignment, CompletionMenuItemKind, Settings, SnippetSortOrder};
use theme::Appearance;

pub const MENU_GAP: Pixels = px(4.);
pub const MENU_ASIDE_X_PADDING: Pixels = px(16.);
pub const MENU_ASIDE_MIN_WIDTH: Pixels = px(260.);
pub const MENU_ASIDE_MAX_WIDTH: Pixels = px(500.);
pub const COMPLETION_MENU_MIN_WIDTH: Pixels = px(320.);
pub const COMPLETION_MENU_MAX_WIDTH: Pixels = px(540.);
pub const CODE_ACTION_MENU_MIN_WIDTH: Pixels = px(220.);
pub const CODE_ACTION_MENU_MAX_WIDTH: Pixels = px(540.);

const COMPLETION_MENU_ROW_MIN_HEIGHT: Pixels = px(24.);
const COMPLETION_MENU_ROW_EDGE_INSET: Pixels = px(4.);
const COMPLETION_MENU_ROW_PADDING_LEFT: Pixels = px(6.);
const COMPLETION_MENU_ROW_PADDING_RIGHT: Pixels = px(8.);
const COMPLETION_MENU_ROW_GAP: Pixels = px(6.);
const COMPLETION_MENU_ICON_SIZE: Pixels = px(16.);
const COMPLETION_MENU_SELECTION_RADIUS: Pixels = px(4.);
const COMPLETION_MENU_RADIUS: Pixels = px(8.);
const COMPLETION_MENU_FOOTER_HEIGHT: Pixels = px(24.);

// Constants for the markdown cache. The purpose of this cache is to reduce flickering due to
// documentation not yet being parsed.
//
// The size of the cache is set to 16, which is roughly 3 times more than the number of items
// fetched around the current selection. This way documentation is more often ready for render when
// revisiting previous entries, such as when pressing backspace.
const MARKDOWN_CACHE_MAX_SIZE: usize = 16;
const MARKDOWN_CACHE_BEFORE_ITEMS: usize = 2;
const MARKDOWN_CACHE_AFTER_ITEMS: usize = 2;

// Number of items beyond the visible items to resolve documentation.
const RESOLVE_BEFORE_ITEMS: usize = 4;
const RESOLVE_AFTER_ITEMS: usize = 4;

const MAX_FILTER_MATCHES: usize = 1000;

#[derive(Clone, Debug)]
pub enum CompletionMenuEntry {
    Match(StringMatch),
    Divider,
    GroupHeader(SharedString),
}

impl CompletionMenuEntry {
    pub fn as_match(&self) -> Option<&StringMatch> {
        match self {
            CompletionMenuEntry::Match(m) => Some(m),
            CompletionMenuEntry::Divider | CompletionMenuEntry::GroupHeader(_) => None,
        }
    }

    pub fn is_selectable(&self) -> bool {
        matches!(self, CompletionMenuEntry::Match(_))
    }
}

pub enum CodeContextMenu {
    Completions(CompletionsMenu),
    CodeActions(CodeActionsMenu),
}

impl CodeContextMenu {
    pub fn select_first(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> bool {
        if self.visible() {
            match self {
                CodeContextMenu::Completions(menu) => menu.select_first(provider, window, cx),
                CodeContextMenu::CodeActions(menu) => menu.select_first(cx),
            }
            true
        } else {
            false
        }
    }

    pub fn select_prev(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> bool {
        if self.visible() {
            match self {
                CodeContextMenu::Completions(menu) => menu.select_prev(provider, window, cx),
                CodeContextMenu::CodeActions(menu) => menu.select_prev(cx),
            }
            true
        } else {
            false
        }
    }

    pub fn select_next(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> bool {
        if self.visible() {
            match self {
                CodeContextMenu::Completions(menu) => menu.select_next(provider, window, cx),
                CodeContextMenu::CodeActions(menu) => menu.select_next(cx),
            }
            true
        } else {
            false
        }
    }

    pub fn select_last(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> bool {
        if self.visible() {
            match self {
                CodeContextMenu::Completions(menu) => menu.select_last(provider, window, cx),
                CodeContextMenu::CodeActions(menu) => menu.select_last(cx),
            }
            true
        } else {
            false
        }
    }

    pub fn visible(&self) -> bool {
        match self {
            CodeContextMenu::Completions(menu) => menu.visible(),
            CodeContextMenu::CodeActions(menu) => menu.visible(),
        }
    }

    pub fn origin(&self) -> ContextMenuOrigin {
        match self {
            CodeContextMenu::Completions(menu) => menu.origin(),
            CodeContextMenu::CodeActions(menu) => menu.origin(),
        }
    }

    pub fn render(
        &self,
        style: &EditorStyle,
        max_height_in_lines: u32,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> AnyElement {
        match self {
            CodeContextMenu::Completions(menu) => {
                menu.render(style, max_height_in_lines, window, cx)
            }
            CodeContextMenu::CodeActions(menu) => {
                menu.render(style, max_height_in_lines, window, cx)
            }
        }
    }

    pub fn render_aside(
        &mut self,
        max_size: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Option<AnyElement> {
        match self {
            CodeContextMenu::Completions(menu) => menu.render_aside(max_size, window, cx),
            CodeContextMenu::CodeActions(menu) => menu.render_aside(max_size, window, cx),
        }
    }

    pub fn focused(&self, window: &mut Window, cx: &mut Context<Editor>) -> bool {
        match self {
            CodeContextMenu::Completions(completions_menu) => completions_menu
                .get_or_create_entry_markdown(completions_menu.selected_item, cx)
                .as_ref()
                .is_some_and(|markdown| markdown.focus_handle(cx).contains_focused(window, cx)),
            CodeContextMenu::CodeActions(_) => false,
        }
    }

    pub fn scroll_aside(
        &mut self,
        scroll_amount: ScrollAmount,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        match self {
            CodeContextMenu::Completions(completions_menu) => {
                completions_menu.scroll_aside(scroll_amount, window, cx)
            }
            CodeContextMenu::CodeActions(_) => (),
        }
    }

    pub fn primary_scroll_handle(&self) -> UniformListScrollHandle {
        match self {
            CodeContextMenu::Completions(menu) => menu.scroll_handle.clone(),
            CodeContextMenu::CodeActions(menu) => menu.scroll_handle.clone(),
        }
    }
}

pub enum ContextMenuOrigin {
    Cursor,
    GutterIndicator(DisplayRow),
    QuickActionBar,
}

pub struct CompletionsMenu {
    pub id: CompletionId,
    pub source: CompletionsMenuSource,
    sort_completions: bool,
    sort_alphabetically: bool,
    relevance_entries: Option<Box<[CompletionMenuEntry]>>,
    pub initial_position: Anchor,
    pub initial_query: Option<Arc<String>>,
    pub is_incomplete: bool,
    pub buffer: Entity<Buffer>,
    pub completions: Rc<RefCell<Box<[Completion]>>>,
    /// String match candidate for each completion, grouped by `match_start`.
    match_candidates: Arc<[(Option<text::Anchor>, Arc<Vec<StringMatchCandidate>>)]>,
    preselected_candidates: Arc<HashSet<usize>>,
    label_match_state: LabelMatchState,
    /// Entries displayed in the menu, which is a filtered and sorted subset of `match_candidates`.
    pub entries: Rc<RefCell<Box<[CompletionMenuEntry]>>>,
    pub selected_item: usize,
    filter_task: Task<()>,
    cancel_filter: Arc<AtomicBool>,
    scroll_handle: UniformListScrollHandle,
    // The `ScrollHandle` used on the Markdown documentation rendered on the
    // side of the completions menu.
    pub scroll_handle_aside: ScrollHandle,
    resolve_completions: bool,
    show_completion_documentation: bool,
    last_rendered_range: Rc<RefCell<Option<Range<usize>>>>,
    markdown_cache: Rc<RefCell<VecDeque<(MarkdownCacheKey, Entity<Markdown>)>>>,
    language_registry: Option<Arc<LanguageRegistry>>,
    language: Option<LanguageName>,
    display_options: CompletionDisplayOptions,
    snippet_sort_order: SnippetSortOrder,
}

#[derive(Clone, Debug, PartialEq)]
enum MarkdownCacheKey {
    ForCandidate {
        candidate_id: usize,
    },
    ForCompletionMatch {
        new_text: String,
        markdown_source: SharedString,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CompletionsMenuSource {
    /// Show all completions (words, snippets, LSP)
    Normal,
    /// Show only snippets (not words or LSP)
    ///
    /// Used after typing a non-word character
    SnippetsOnly,
    /// Tab stops within a snippet that have a predefined finite set of choices
    SnippetChoices,
    /// Show only words (not snippets or LSP)
    ///
    /// Used when word completions are explicitly triggered
    Words { ignore_threshold: bool },
    /// Show only live templates
    ///
    /// Used when they are explicitly requested, and to choose between several with the same
    /// abbreviation
    LiveTemplates,
}

pub struct CompletionMatchResults {
    /// Fuzzy match result against the filter text
    filter_matches: Vec<StringMatch>,
    /// Fuzzy match result against the displayed label
    label_matches: Box<[Option<StringMatch>]>,
    preselected_candidate: Option<usize>,
}

/// The state for a second fuzzy match against the displayed label, used to
/// render match highlights when the filter text differs from the label.
struct LabelMatchState {
    /// Candidates for the label match
    candidates: Arc<[StringMatchCandidate]>,
    /// Results of the label match
    label_matches: Rc<RefCell<Box<[Option<StringMatch>]>>>,
}

impl LabelMatchState {
    fn new(completions: &[Completion]) -> Self {
        let candidates = completions
            .iter()
            .enumerate()
            .map(|(id, completion)| StringMatchCandidate::new(id, completion.label.filter_text()))
            .collect();
        let matches = std::iter::repeat_n(None, completions.len()).collect();
        Self {
            candidates,
            label_matches: Rc::new(RefCell::new(matches)),
        }
    }
}

// TODO: There should really be a wrapper around fuzzy match tasks that does this.
impl Drop for CompletionsMenu {
    fn drop(&mut self) {
        self.cancel_filter.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct CompletionMenuScrollBarSetting;

impl ui::scrollbars::ScrollbarVisibility for CompletionMenuScrollBarSetting {
    fn visibility(&self, cx: &App) -> ui::scrollbars::ShowScrollbar {
        EditorSettings::get_global(cx).completion_menu_scrollbar
    }
}

impl CompletionsMenu {
    pub fn new(
        id: CompletionId,
        source: CompletionsMenuSource,
        sort_completions: bool,
        show_completion_documentation: bool,
        initial_position: Anchor,
        initial_query: Option<Arc<String>>,
        is_incomplete: bool,
        buffer: Entity<Buffer>,
        completions: Box<[Completion]>,
        scroll_handle: Option<UniformListScrollHandle>,
        display_options: CompletionDisplayOptions,
        snippet_sort_order: SnippetSortOrder,
        language_registry: Option<Arc<LanguageRegistry>>,
        language: Option<LanguageName>,
        cx: &mut Context<Editor>,
    ) -> Self {
        let match_candidates = completions
            .iter()
            .enumerate()
            .map(|(id, completion)| StringMatchCandidate::new(id, completion.filter_text()))
            .into_group_map_by(|candidate| completions[candidate.id].match_start)
            .into_iter()
            .map(|(start, candidates)| (start, Arc::new(candidates)))
            .collect();
        let preselected_candidates = Arc::new(
            completions
                .iter()
                .enumerate()
                .filter(|(_, completion)| {
                    completion
                        .source
                        .lsp_completion(false)
                        .is_some_and(|lsp_completion| lsp_completion.preselect == Some(true))
                })
                .map(|(candidate_id, _)| candidate_id)
                .collect::<HashSet<_>>(),
        );
        let label_match_state = LabelMatchState::new(&completions);

        let completions_menu = Self {
            id,
            source,
            sort_completions,
            sort_alphabetically: false,
            relevance_entries: None,
            initial_position,
            initial_query,
            is_incomplete,
            buffer,
            show_completion_documentation,
            completions: RefCell::new(completions).into(),
            match_candidates,
            preselected_candidates,
            label_match_state,
            entries: Rc::new(RefCell::new(Box::new([]))),
            selected_item: 0,
            filter_task: Task::ready(()),
            cancel_filter: Arc::new(AtomicBool::new(false)),
            scroll_handle: scroll_handle.unwrap_or_else(UniformListScrollHandle::new),
            scroll_handle_aside: ScrollHandle::new(),
            resolve_completions: true,
            last_rendered_range: RefCell::new(None).into(),
            markdown_cache: RefCell::new(VecDeque::new()).into(),
            language_registry,
            language,
            display_options,
            snippet_sort_order,
        };

        completions_menu.start_markdown_parse_for_nearby_entries(cx);

        completions_menu
    }

    pub fn new_snippet_choices(
        id: CompletionId,
        sort_completions: bool,
        choices: &Vec<String>,
        initial_position: Anchor,
        selection: Range<text::Anchor>,
        buffer: Entity<Buffer>,
        scroll_handle: Option<UniformListScrollHandle>,
        snippet_sort_order: SnippetSortOrder,
    ) -> Self {
        let completions: Box<[Completion]> = choices
            .iter()
            .map(|choice| Completion {
                replace_range: selection.clone(),
                new_text: choice.to_string(),
                label: CodeLabel::plain(choice.to_string(), None),
                match_start: None,
                snippet_deduplication_key: None,
                icon_path: None,
                icon_color: None,
                documentation: None,
                confirm: None,
                insert_text_mode: None,
                source: CompletionSource::Custom,
                group: None,
            })
            .collect();

        let match_candidates = Arc::new([(
            None,
            Arc::new(
                choices
                    .iter()
                    .enumerate()
                    .map(|(id, completion)| StringMatchCandidate::new(id, completion))
                    .collect(),
            ),
        )]);
        let label_match_state = LabelMatchState::new(&completions);
        let entries = choices
            .iter()
            .enumerate()
            .map(|(id, completion)| {
                CompletionMenuEntry::Match(StringMatch {
                    candidate_id: id,
                    score: 1.,
                    positions: vec![],
                    string: completion.clone(),
                })
            })
            .collect();
        Self {
            id,
            source: CompletionsMenuSource::SnippetChoices,
            sort_completions,
            sort_alphabetically: false,
            relevance_entries: None,
            initial_position,
            initial_query: None,
            is_incomplete: false,
            buffer,
            completions: RefCell::new(completions).into(),
            match_candidates,
            preselected_candidates: Arc::default(),
            label_match_state,
            entries: RefCell::new(entries).into(),
            selected_item: 0,
            filter_task: Task::ready(()),
            cancel_filter: Arc::new(AtomicBool::new(false)),
            scroll_handle: scroll_handle.unwrap_or_else(UniformListScrollHandle::new),
            scroll_handle_aside: ScrollHandle::new(),
            resolve_completions: false,
            show_completion_documentation: false,
            last_rendered_range: RefCell::new(None).into(),
            markdown_cache: RefCell::new(VecDeque::new()).into(),
            language_registry: None,
            language: None,
            display_options: CompletionDisplayOptions::default(),
            snippet_sort_order,
        }
    }

    fn select_first(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let entries = self.entries.borrow();
        if entries.is_empty() {
            return;
        }
        let start = if self.scroll_handle.y_flipped() {
            entries.len() - 1
        } else {
            0
        };
        drop(entries);
        let index = self.find_selectable_entry(start, !self.scroll_handle.y_flipped());
        if let Some(index) = index {
            self.update_selection_index(index, provider, window, cx);
        }
    }

    fn select_last(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let entries = self.entries.borrow();
        if entries.is_empty() {
            return;
        }
        let start = if self.scroll_handle.y_flipped() {
            0
        } else {
            entries.len() - 1
        };
        drop(entries);
        let index = self.find_selectable_entry(start, self.scroll_handle.y_flipped());
        if let Some(index) = index {
            self.update_selection_index(index, provider, window, cx);
        }
    }

    fn select_prev(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let index = if self.scroll_handle.y_flipped() {
            self.next_match_index()
        } else {
            self.prev_match_index()
        };
        self.update_selection_index(index, provider, window, cx);
    }

    fn select_next(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let index = if self.scroll_handle.y_flipped() {
            self.prev_match_index()
        } else {
            self.next_match_index()
        };
        self.update_selection_index(index, provider, window, cx);
    }

    fn update_selection_index(
        &mut self,
        match_index: usize,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        if self.selected_item != match_index {
            self.selected_item = match_index;
            self.scroll_handle
                .scroll_to_item(self.selected_item, ScrollStrategy::Nearest);
            self.handle_selection_changed(provider, window, cx);
        }
    }

    fn prev_match_index(&self) -> usize {
        let entries = self.entries.borrow();
        let len = entries.len();
        if len == 0 {
            return 0;
        }
        let mut index = if self.selected_item > 0 {
            self.selected_item - 1
        } else {
            len - 1
        };
        let start = index;
        loop {
            if entries[index].is_selectable() {
                return index;
            }
            index = if index > 0 { index - 1 } else { len - 1 };
            if index == start {
                return self.selected_item;
            }
        }
    }

    fn next_match_index(&self) -> usize {
        let entries = self.entries.borrow();
        let len = entries.len();
        if len == 0 {
            return 0;
        }
        let mut index = if self.selected_item + 1 < len {
            self.selected_item + 1
        } else {
            0
        };
        let start = index;
        loop {
            if entries[index].is_selectable() {
                return index;
            }
            index = if index + 1 < len { index + 1 } else { 0 };
            if index == start {
                return self.selected_item;
            }
        }
    }

    fn find_selectable_entry(&self, start: usize, forward: bool) -> Option<usize> {
        let entries = self.entries.borrow();
        let len = entries.len();
        if len == 0 {
            return None;
        }
        let mut index = start;
        loop {
            if entries[index].is_selectable() {
                return Some(index);
            }
            if forward {
                index = if index + 1 < len { index + 1 } else { 0 };
            } else {
                index = if index > 0 { index - 1 } else { len - 1 };
            }
            if index == start {
                return None;
            }
        }
    }

    fn handle_selection_changed(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        if let Some(provider) = provider {
            let entries = self.entries.borrow();
            let entry = if self.selected_item < entries.len() {
                entries[self.selected_item].as_match()
            } else {
                None
            };
            provider.selection_changed(entry, window, cx);
        }
        self.resolve_visible_completions(provider, cx);
        self.start_markdown_parse_for_nearby_entries(cx);
        cx.notify();
    }

    pub fn resolve_visible_completions(
        &mut self,
        provider: Option<&dyn CompletionProvider>,
        cx: &mut Context<Editor>,
    ) {
        if !self.resolve_completions {
            return;
        }
        let Some(provider) = provider else {
            return;
        };

        let entries = self.entries.borrow();
        if entries.is_empty() {
            return;
        }
        if self.selected_item >= entries.len() {
            log::error!(
                "bug: completion selected_item >= entries.len(): {} >= {}",
                self.selected_item,
                entries.len()
            );
            self.selected_item = entries.len() - 1;
        }

        // Attempt to resolve completions for every item that will be displayed. This matters
        // because single line documentation may be displayed inline with the completion.
        //
        // When navigating to the very beginning or end of completions, `last_rendered_range` may
        // have no overlap with the completions that will be displayed, so instead use a range based
        // on the last rendered count.
        const APPROXIMATE_VISIBLE_COUNT: usize = 12;
        let last_rendered_range = self.last_rendered_range.borrow().clone();
        let visible_count = last_rendered_range
            .clone()
            .map_or(APPROXIMATE_VISIBLE_COUNT, |range| range.count());
        let entry_range = if self.selected_item == 0 {
            0..min(visible_count, entries.len())
        } else if self.selected_item == entries.len() - 1 {
            entries.len().saturating_sub(visible_count)..entries.len()
        } else {
            let range = last_rendered_range.unwrap_or_else(|| {
                let start = self.selected_item.saturating_sub(visible_count / 2);
                start..start + visible_count
            });
            min(range.start, entries.len())..min(range.end, entries.len())
        };

        // Expand the range to resolve more completions than are predicted to be visible, to reduce
        // jank on navigation.
        let entry_indices = util::expanded_and_wrapped_usize_range(
            entry_range,
            RESOLVE_BEFORE_ITEMS,
            RESOLVE_AFTER_ITEMS,
            entries.len(),
        );

        // Avoid work by sometimes filtering out completions that already have documentation.
        // This filtering doesn't happen if the completions are currently being updated.
        let completions = self.completions.borrow();
        let candidate_ids = entry_indices
            .filter_map(|i| entries[i].as_match().map(|m| m.candidate_id))
            .filter(|i| completions[*i].documentation.is_none());

        // Current selection is always resolved even if it already has documentation, to handle
        // out-of-spec language servers that return more results later.
        let Some(selected_candidate_id) = entries[self.selected_item]
            .as_match()
            .map(|m| m.candidate_id)
        else {
            drop(entries);
            drop(completions);
            return;
        };
        let candidate_ids = iter::once(selected_candidate_id)
            .chain(candidate_ids.filter(|id| *id != selected_candidate_id))
            .collect::<Vec<usize>>();
        drop(entries);

        if candidate_ids.is_empty() {
            return;
        }

        let resolve_task = provider.resolve_completions(
            self.buffer.clone(),
            candidate_ids,
            self.completions.clone(),
            cx,
        );

        let completion_id = self.id;
        cx.spawn(async move |editor, cx| {
            if let Some(true) = resolve_task.await.log_err() {
                editor
                    .update(cx, |editor, cx| {
                        // `resolve_completions` modified state affecting display.
                        cx.notify();
                        editor.with_completions_menu_matching_id(completion_id, |menu| {
                            if let Some(menu) = menu {
                                menu.start_markdown_parse_for_nearby_entries(cx)
                            }
                        });
                    })
                    .ok();
            }
        })
        .detach();
    }

    fn start_markdown_parse_for_nearby_entries(&self, cx: &mut Context<Editor>) {
        // Enqueue parse tasks of nearer items first.
        //
        // TODO: This means that the nearer items will actually be further back in the cache, which
        // is not ideal. In practice this is fine because `get_or_create_markdown` moves the current
        // selection to the front (when `is_render = true`).
        let entry_indices = util::wrapped_usize_outward_from(
            self.selected_item,
            MARKDOWN_CACHE_BEFORE_ITEMS,
            MARKDOWN_CACHE_AFTER_ITEMS,
            self.entries.borrow().len(),
        );

        for index in entry_indices {
            self.get_or_create_entry_markdown(index, cx);
        }
    }

    fn get_or_create_entry_markdown(
        &self,
        index: usize,
        cx: &mut Context<Editor>,
    ) -> Option<Entity<Markdown>> {
        let entries = self.entries.borrow();
        if index >= entries.len() {
            return None;
        }
        let candidate_id = entries[index].as_match()?.candidate_id;
        let completions = self.completions.borrow();
        match &completions[candidate_id].documentation {
            Some(CompletionDocumentation::MultiLineMarkdown(source)) if !source.is_empty() => self
                .get_or_create_markdown(candidate_id, Some(source), false, &completions, cx)
                .map(|(_, markdown)| markdown),
            Some(_) => None,
            _ => None,
        }
    }

    fn get_or_create_markdown(
        &self,
        candidate_id: usize,
        source: Option<&SharedString>,
        is_render: bool,
        completions: &[Completion],
        cx: &mut Context<Editor>,
    ) -> Option<(bool, Entity<Markdown>)> {
        let mut markdown_cache = self.markdown_cache.borrow_mut();

        let mut has_completion_match_cache_entry = false;
        let mut matching_entry = markdown_cache.iter().find_position(|(key, _)| match key {
            MarkdownCacheKey::ForCandidate { candidate_id: id } => *id == candidate_id,
            MarkdownCacheKey::ForCompletionMatch { .. } => {
                has_completion_match_cache_entry = true;
                false
            }
        });

        if has_completion_match_cache_entry && matching_entry.is_none() {
            if let Some(source) = source {
                matching_entry = markdown_cache.iter().find_position(|(key, _)| {
                    matches!(key, MarkdownCacheKey::ForCompletionMatch { markdown_source, .. }
                                if markdown_source == source)
                });
            } else {
                // Heuristic guess that documentation can be reused when new_text matches. This is
                // to mitigate documentation flicker while typing. If this is wrong, then resolution
                // should cause the correct documentation to be displayed soon.
                let completion = &completions[candidate_id];
                matching_entry = markdown_cache.iter().find_position(|(key, _)| {
                    matches!(key, MarkdownCacheKey::ForCompletionMatch { new_text, .. }
                                if new_text == &completion.new_text)
                });
            }
        }

        if let Some((cache_index, (key, markdown))) = matching_entry {
            let markdown = markdown.clone();

            // Since the markdown source matches, the key can now be ForCandidate.
            if source.is_some() && matches!(key, MarkdownCacheKey::ForCompletionMatch { .. }) {
                markdown_cache[cache_index].0 = MarkdownCacheKey::ForCandidate { candidate_id };
            }

            if is_render && cache_index != 0 {
                // Move the current selection's cache entry to the front.
                markdown_cache.rotate_right(1);
                let cache_len = markdown_cache.len();
                markdown_cache.swap(0, (cache_index + 1) % cache_len);
            }

            let is_parsing = markdown.update(cx, |markdown, cx| {
                if let Some(source) = source {
                    // `reset` is called as it's possible for documentation to change due to resolve
                    // requests. It does nothing if `source` is unchanged.
                    markdown.reset(source.clone(), cx);
                }
                markdown.is_parsing()
            });
            return Some((is_parsing, markdown));
        }

        let Some(source) = source else {
            // Can't create markdown as there is no source.
            return None;
        };

        if markdown_cache.len() < MARKDOWN_CACHE_MAX_SIZE {
            let markdown = cx.new(|cx| {
                Markdown::new(
                    source.clone(),
                    self.language_registry.clone(),
                    self.language.clone(),
                    cx,
                )
            });
            // Handles redraw when the markdown is done parsing. The current render is for a
            // deferred draw, and so without this did not redraw when `markdown` notified.
            cx.observe(&markdown, |_, _, cx| cx.notify()).detach();
            markdown_cache.push_front((
                MarkdownCacheKey::ForCandidate { candidate_id },
                markdown.clone(),
            ));
            Some((true, markdown))
        } else {
            debug_assert_eq!(markdown_cache.capacity(), MARKDOWN_CACHE_MAX_SIZE);
            // Moves the last cache entry to the start. The ring buffer is full, so this does no
            // copying and just shifts indexes.
            markdown_cache.rotate_right(1);
            markdown_cache[0].0 = MarkdownCacheKey::ForCandidate { candidate_id };
            let markdown = &markdown_cache[0].1;
            markdown.update(cx, |markdown, cx| markdown.reset(source.clone(), cx));
            Some((true, markdown.clone()))
        }
    }

    pub fn visible(&self) -> bool {
        self.entries.borrow().iter().any(|e| e.as_match().is_some())
    }

    fn origin(&self) -> ContextMenuOrigin {
        ContextMenuOrigin::Cursor
    }

    fn render(
        &self,
        style: &EditorStyle,
        max_height_in_lines: u32,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> AnyElement {
        let show_completion_documentation = self.show_completion_documentation;
        let editor_settings = EditorSettings::get_global(cx);
        let completion_detail_alignment = editor_settings.completion_detail_alignment;
        let completion_menu_item_kind = editor_settings.completion_menu_item_kind;
        let sort_alphabetically = self.sort_alphabetically;
        let appearance = cx.theme().appearance();
        let row_height = window.line_height().max(COMPLETION_MENU_ROW_MIN_HEIGHT);
        let max_list_rows = max_height_in_lines.saturating_sub(1).max(1);
        let widest_completion_ix = if self.display_options.dynamic_width {
            let completions = self.completions.borrow();
            let widest_completion_ix = self
                .entries
                .borrow()
                .iter()
                .enumerate()
                .filter_map(|(ix, entry)| entry.as_match().map(|m| (ix, m)))
                .max_by_key(|(_, mat)| {
                    let completion = &completions[mat.candidate_id];
                    let documentation = &completion.documentation;
                    let (main_text, suffix_text) = completion
                        .label
                        .text
                        .split_at(completion.label.filter_range.end);
                    let detail = completion_detail_text(completion, suffix_text);

                    let mut len = main_text.chars().count();
                    if let Some(detail) = detail.as_deref() {
                        len += detail.chars().count() + 3;
                    }
                    if show_completion_documentation {
                        match documentation {
                            Some(CompletionDocumentation::SingleLine(text)) => {
                                let trimmed = text.trim();
                                if detail.as_deref() != Some(trimmed) {
                                    len += trimmed.chars().count() + 2;
                                }
                            }
                            Some(CompletionDocumentation::SingleLineAndMultiLinePlainText {
                                single_line,
                                ..
                            }) => {
                                let trimmed = single_line.trim();
                                if detail.as_deref() != Some(trimmed) {
                                    len += trimmed.chars().count() + 2;
                                }
                            }
                            _ => {}
                        }
                    }

                    len
                })
                .map(|(ix, _)| ix);
            drop(completions);
            widest_completion_ix
        } else {
            None
        };

        let selected_item = self.selected_item;
        let completions = self.completions.clone();
        let entries = self.entries.clone();
        let label_matches = self.label_match_state.label_matches.clone();
        let last_rendered_range = self.last_rendered_range.clone();
        let style = style.clone();
        let list = uniform_list(
            "completions",
            self.entries.borrow().len(),
            cx.processor(move |_editor, range: Range<usize>, _window, cx| {
                last_rendered_range.borrow_mut().replace(range.clone());
                let start_ix = range.start;
                let completions_guard = completions.borrow_mut();
                let label_matches_guard = label_matches.borrow();
                let colors = cx.theme().colors().clone();

                entries.borrow()[range]
                    .iter()
                    .enumerate()
                    .map(|(ix, entry)| {
                        let item_ix = start_ix + ix;

                        let Some(mat) = entry.as_match() else {
                            return match entry {
                                CompletionMenuEntry::GroupHeader(label) => div()
                                    .px(px(12.))
                                    .py(px(2.))
                                    .child(ListSubHeader::new(label.clone()).inset(true))
                                    .into_any_element(),
                                CompletionMenuEntry::Divider => h_flex()
                                    .flex_1()
                                    .size_full()
                                    .child(Divider::horizontal())
                                    .into_any_element(),
                                CompletionMenuEntry::Match(_) => unreachable!(),
                            };
                        };

                        let completion = &completions_guard[mat.candidate_id];
                        let documentation = if show_completion_documentation {
                            &completion.documentation
                        } else {
                            &None
                        };

                        let filter_start = completion.label.filter_range.start;

                        let match_highlights = label_matches_guard
                            .get(mat.candidate_id)
                            .and_then(Option::as_ref)
                            .filter(|label_match| {
                                // in case label changes during completion/resolve
                                label_match.string == completion.label.filter_text()
                            })
                            .or_else(|| {
                                // Some servers change labels during resolve despite our advertised capabilities.
                                // Match offsets index mat.string: the candidate text, not the user's query.
                                // Reuse those offsets only if that text equals the displayed label's filter slice.
                                (mat.string == completion.label.filter_text()).then_some(mat)
                            })
                            .into_iter()
                            .flat_map(|string_match| {
                                string_match.ranges().map(|range| {
                                    (
                                        filter_start + range.start..filter_start + range.end,
                                        FontWeight::BOLD.into(),
                                    )
                                })
                            });

                        let highlights = gpui::combine_highlights(
                            match_highlights,
                            styled_runs_for_code_label(
                                &completion.label,
                                &style.syntax,
                                &style.local_player,
                            )
                            .map(|(range, mut highlight)| {
                                // Ignore font weight for syntax highlighting, as we'll use it
                                // for fuzzy matches.
                                highlight.font_weight = None;
                                if completion
                                    .source
                                    .lsp_completion(false)
                                    .and_then(|lsp_completion| {
                                        match (lsp_completion.deprecated, &lsp_completion.tags) {
                                            (Some(true), _) => Some(true),
                                            (_, Some(tags)) => {
                                                Some(tags.contains(&CompletionItemTag::DEPRECATED))
                                            }
                                            _ => None,
                                        }
                                    })
                                    .unwrap_or(false)
                                {
                                    highlight.strikethrough = Some(StrikethroughStyle {
                                        thickness: 1.0.into(),
                                        ..Default::default()
                                    });
                                    highlight.color = Some(colors.text_muted);
                                }

                                (range, highlight)
                            }),
                        );

                        let highlights: Vec<_> = highlights.collect();

                        let ((main_text, main_highlights), (suffix_text, _suffix_highlights)) =
                            split_completion_label(
                                &completion.label.text,
                                &completion.label.filter_range,
                                &highlights,
                            );
                        let main_label_style = gpui::TextStyle {
                            color: colors.text,
                            ..style.text.clone()
                        };
                        let main_label = StyledText::new(main_text.to_string())
                            .with_default_highlights(&main_label_style, main_highlights);

                        let detail_text = completion_detail_text(completion, suffix_text);
                        let detail_label = detail_text.as_deref().map(|detail| {
                            let detail_style = gpui::TextStyle {
                                color: colors.text_muted,
                                ..style.text.clone()
                            };
                            StyledText::new(detail.to_string())
                                .with_default_highlights(&detail_style, std::iter::empty())
                        });

                        let left_aligned_suffix =
                            matches!(completion_detail_alignment, CompletionDetailAlignment::Left);

                        let right_aligned_suffix = matches!(
                            completion_detail_alignment,
                            CompletionDetailAlignment::Right,
                        );

                        let documentation_label = match documentation {
                            Some(CompletionDocumentation::SingleLine(text))
                            | Some(CompletionDocumentation::SingleLineAndMultiLinePlainText {
                                single_line: text,
                                ..
                            }) => {
                                let trimmed = text.trim();
                                if trimmed.is_empty() || detail_text.as_deref() == Some(trimmed) {
                                    None
                                } else {
                                    Some(
                                        Label::new(trimmed.to_string())
                                            .ml_4()
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                }
                            }
                            _ => None,
                        };

                        let icon_or_color_slot = completion
                            .color()
                            .map(|color| {
                                div()
                                    .flex_shrink_0()
                                    .size_3p5()
                                    .rounded_xs()
                                    .bg(color)
                                    .into_any_element()
                            })
                            .or_else(|| {
                                completion.icon_path.as_ref().map(|path| {
                                    Icon::from_path(path)
                                        .size(IconSize::Small)
                                        .color(
                                            completion
                                                .icon_color
                                                .map_or(Color::Muted, Color::Custom),
                                        )
                                        .into_any_element()
                                })
                            });

                        let kind_slot = match completion_menu_item_kind {
                            CompletionMenuItemKind::Off => None,
                            CompletionMenuItemKind::Symbol => Some(render_completion_kind_icon(
                                completion.kind(),
                                item_ix,
                                appearance,
                                &style,
                            )),
                        };

                        let start_slot = match (kind_slot, icon_or_color_slot) {
                            (Some(kind), Some(icon_or_color)) => Some(
                                h_flex()
                                    .flex_none()
                                    .gap_0p5()
                                    .child(kind)
                                    .child(icon_or_color)
                                    .into_any_element(),
                            ),
                            (Some(kind), None) => Some(kind),
                            (None, slot) => slot,
                        };

                        let is_selected = item_ix == selected_item;

                        div()
                            .w_full()
                            .min_w(COMPLETION_MENU_MIN_WIDTH)
                            .max_w(COMPLETION_MENU_MAX_WIDTH)
                            .px(COMPLETION_MENU_ROW_EDGE_INSET)
                            .child(
                                h_flex()
                                    .id(("completion-item", mat.candidate_id))
                                    .w_full()
                                    .h(row_height)
                                    .pl(COMPLETION_MENU_ROW_PADDING_LEFT)
                                    .pr(COMPLETION_MENU_ROW_PADDING_RIGHT)
                                    .gap(COMPLETION_MENU_ROW_GAP)
                                    .rounded(COMPLETION_MENU_SELECTION_RADIUS)
                                    .cursor_pointer()
                                    .when(is_selected, |this| {
                                        this.bg(colors.ghost_element_selected)
                                    })
                                    .when(!is_selected, |this| {
                                        this.hover(|style| style.bg(colors.ghost_element_hover))
                                    })
                                    .on_click(cx.listener(move |editor, _event, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(task) = editor.confirm_completion(
                                            &ConfirmCompletion {
                                                item_ix: Some(item_ix),
                                            },
                                            window,
                                            cx,
                                        ) {
                                            task.detach_and_log_err(cx)
                                        }
                                    }))
                                    .when_some(start_slot, |this, slot| this.child(slot))
                                    .child(
                                        h_flex()
                                            .flex_grow_1()
                                            .min_w_0()
                                            .gap(COMPLETION_MENU_ROW_GAP)
                                            .when(left_aligned_suffix, |this| this.justify_start())
                                            .when(right_aligned_suffix, |this| {
                                                this.justify_between()
                                            })
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .whitespace_nowrap()
                                                    .child(main_label),
                                            )
                                            .when_some(detail_label, |this, detail| {
                                                this.child(
                                                    div()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .text_ellipsis()
                                                        .whitespace_nowrap()
                                                        .text_color(colors.text_muted)
                                                        .when(right_aligned_suffix, |this| {
                                                            this.ml_4()
                                                        })
                                                        .child(detail),
                                                )
                                            }),
                                    )
                                    .when_some(documentation_label, |this, doc| {
                                        this.child(
                                            div()
                                                .flex_shrink(1.0)
                                                .ml_auto()
                                                .min_w_0()
                                                .child(doc.truncate()),
                                        )
                                    }),
                            )
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .occlude()
        .max_h(max_list_rows as f32 * row_height)
        .track_scroll(&self.scroll_handle)
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .map(|this| {
            if self.display_options.dynamic_width {
                this.with_width_from_item(widest_completion_ix)
            } else {
                this.w(rems(34.))
            }
        });

        let colors = cx.theme().colors();
        let footer_bg = if appearance == Appearance::Light {
            colors.surface_background
        } else {
            colors.elevated_surface_background
        };
        let hint_text = completion_footer_hint(window, cx);
        let sort_color = if sort_alphabetically {
            colors.text_accent
        } else {
            colors.text_muted
        };
        let sort_hover_color = colors.text;

        let footer = h_flex()
            .w_full()
            .min_w(COMPLETION_MENU_MIN_WIDTH)
            .max_w(COMPLETION_MENU_MAX_WIDTH)
            .h(COMPLETION_MENU_FOOTER_HEIGHT)
            .justify_between()
            .gap_2()
            .pl(px(12.))
            .pr(px(8.))
            .bg(footer_bg)
            .text_size(rems_from_px(12_f32))
            .text_color(colors.text_muted)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(hint_text),
            )
            .child(
                div()
                    .id("completion-sort-by-name")
                    .flex_none()
                    .ml_auto()
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text_color(sort_color)
                    .hover(move |style| style.text_color(sort_hover_color))
                    .tooltip(Tooltip::text(if sort_alphabetically {
                        "Sort suggestions by relevance"
                    } else {
                        "Sort suggestions alphabetically"
                    }))
                    .on_click(cx.listener(|editor, _event, window, cx| {
                        cx.stop_propagation();
                        editor.toggle_sort_completions_alphabetically(window, cx);
                    }))
                    .child("Sort by name"),
            );

        completion_popup_container(cx)
            .items_stretch()
            .min_w(COMPLETION_MENU_MIN_WIDTH)
            .max_w(COMPLETION_MENU_MAX_WIDTH)
            .pt(px(4.))
            .overflow_hidden()
            .child(
                div().w_full().child(list).custom_scrollbars(
                    Scrollbars::for_settings::<CompletionMenuScrollBarSetting>()
                        .show_along(ScrollAxes::Vertical)
                        .tracked_scroll_handle(&self.scroll_handle),
                    window,
                    cx,
                ),
            )
            .child(footer)
            .into_any_element()
    }

    fn render_aside(
        &mut self,
        max_size: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Option<AnyElement> {
        if !self.show_completion_documentation {
            return None;
        }

        let entries = self.entries.borrow();
        let Some(mat) = entries[self.selected_item].as_match() else {
            return None;
        };
        let completions = self.completions.borrow();
        let multiline_docs = match completions[mat.candidate_id].documentation.as_ref() {
            Some(CompletionDocumentation::NonInteractiveMarkdown(source)) => {
                div().child(markdown::MarkdownLabel(source.clone()))
            }
            Some(CompletionDocumentation::MultiLinePlainText(text)) => div().child(text.clone()),
            Some(CompletionDocumentation::SingleLineAndMultiLinePlainText {
                plain_text: Some(text),
                ..
            }) => div().child(text.clone()),
            Some(CompletionDocumentation::MultiLineMarkdown(source)) if !source.is_empty() => {
                let Some((false, markdown)) = self.get_or_create_markdown(
                    mat.candidate_id,
                    Some(source),
                    true,
                    &completions,
                    cx,
                ) else {
                    return None;
                };
                Self::render_markdown(markdown, window, cx)
            }
            None => {
                // Handle the case where documentation hasn't yet been resolved but there's a
                // `new_text` match in the cache.
                //
                // TODO: It's inconsistent that documentation caching based on matching `new_text`
                // only works for markdown. Consider generally caching the results of resolving
                // completions.
                let Some((false, markdown)) =
                    self.get_or_create_markdown(mat.candidate_id, None, true, &completions, cx)
                else {
                    return None;
                };
                Self::render_markdown(markdown, window, cx)
            }
            Some(CompletionDocumentation::MultiLineMarkdown(_)) => return None,
            Some(CompletionDocumentation::SingleLine(_)) => return None,
            Some(CompletionDocumentation::Undocumented) => return None,
            Some(CompletionDocumentation::SingleLineAndMultiLinePlainText {
                plain_text: None,
                ..
            }) => {
                return None;
            }
        };

        Some(
            completion_popup_container(cx)
                .py(px(4.))
                .child(
                    multiline_docs
                        .id("multiline_docs")
                        .px(MENU_ASIDE_X_PADDING / 2.)
                        .max_w(max_size.width)
                        .max_h(max_size.height)
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll_handle_aside)
                        .occlude(),
                )
                .into_any_element(),
        )
    }

    fn render_markdown(
        markdown: Entity<Markdown>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Div {
        let editor = cx.weak_entity();
        div().child(
            MarkdownElement::new(markdown, hover_markdown_style(window, cx))
                .code_block_renderer(markdown::CodeBlockRenderer::Default {
                    copy_button_visibility: CopyButtonVisibility::Hidden,
                    wrap_button_visibility: markdown::WrapButtonVisibility::Hidden,
                    border: false,
                })
                .on_url_click(move |link, window, cx| {
                    open_markdown_url(
                        editor
                            .read_with(cx, |editor, _| editor.workspace())
                            .ok()
                            .flatten(),
                        link,
                        window,
                        cx,
                    )
                }),
        )
    }

    pub fn filter(
        &mut self,
        query: Arc<String>,
        query_end: text::Anchor,
        buffer: &Entity<Buffer>,
        provider: Option<Rc<dyn CompletionProvider>>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        self.cancel_filter.store(true, Ordering::Relaxed);
        self.cancel_filter = Arc::new(AtomicBool::new(false));
        let matches = self.do_async_filtering(query, query_end, buffer, cx);
        let id = self.id;
        self.filter_task = cx.spawn_in(window, async move |editor, cx| {
            let matches = matches.await;
            editor
                .update_in(cx, |editor, window, cx| {
                    editor.with_completions_menu_matching_id(id, |this| {
                        if let Some(this) = this {
                            this.set_filter_results(matches, provider, window, cx);
                        }
                    });
                })
                .ok();
        });
    }

    pub fn do_async_filtering(
        &self,
        query: Arc<String>,
        query_end: text::Anchor,
        buffer: &Entity<Buffer>,
        cx: &Context<Editor>,
    ) -> Task<CompletionMatchResults> {
        let buffer_snapshot = buffer.read(cx).snapshot();
        let background_executor = cx.background_executor().clone();
        let match_candidates = self.match_candidates.clone();
        let label_match_candidates = self.label_match_state.candidates.clone();
        let cancel_filter = self.cancel_filter.clone();
        let default_query = query.clone();
        let preselected_candidates = self.preselected_candidates.clone();

        let matches_task = cx.background_spawn(async move {
            let mut query_at_anchor = HashMap::default();
            let mut recovered_candidates = HashSet::default();
            let mut filter_match_results = vec![];
            let mut label_match_results =
                std::iter::repeat_n(None, label_match_candidates.len()).collect::<Box<[_]>>();
            for (query_start, match_candidates) in match_candidates.iter() {
                let query = match query_start {
                    Some(start) => query_at_anchor
                        .entry(*start)
                        .or_insert_with(|| {
                            buffer_snapshot
                                .text_for_range(*start..query_end)
                                .collect::<String>()
                        })
                        .as_str(),
                    None => default_query.as_str(),
                };
                let smart_case = query.chars().any(|character| character.is_uppercase());
                let mut filter_matches = fuzzy::match_strings(
                    match_candidates.clone(),
                    query,
                    smart_case,
                    false,
                    MAX_FILTER_MATCHES,
                    cancel_filter.clone(),
                    background_executor.clone(),
                )
                .await;
                if filter_matches.len() == MAX_FILTER_MATCHES && !preselected_candidates.is_empty()
                {
                    let kept_candidates = filter_matches
                        .iter()
                        .map(|filter_match| filter_match.candidate_id)
                        .collect::<HashSet<_>>();
                    let dropped_preselected_candidates = match_candidates
                        .iter()
                        .filter(|candidate| {
                            preselected_candidates.contains(&candidate.id)
                                && !kept_candidates.contains(&candidate.id)
                        })
                        .collect_vec();
                    let recovered_matches = fuzzy::match_strings_sync(
                        &dropped_preselected_candidates,
                        query,
                        smart_case,
                        false,
                        dropped_preselected_candidates.len(),
                        &cancel_filter,
                    );
                    recovered_candidates.extend(
                        recovered_matches
                            .iter()
                            .map(|recovered_match| recovered_match.candidate_id),
                    );
                    filter_matches.extend(recovered_matches);
                }
                if query.is_empty() {
                    filter_match_results.extend(filter_matches);
                    continue;
                }

                // The filter text may differ from the displayed label, so the
                // main match positions don't map onto the label; match the
                // label separately to get positions for the highlights. When
                // the filter text is the label itself, the main match already
                // covers the label, so no second pass is needed.
                let matching_label_candidates = filter_matches
                    .iter()
                    .filter_map(|filter_match| {
                        let label_candidate =
                            label_match_candidates.get(filter_match.candidate_id)?;
                        (filter_match.string != label_candidate.string).then_some(label_candidate)
                    })
                    .collect_vec();
                if matching_label_candidates.is_empty() {
                    filter_match_results.extend(filter_matches);
                    continue;
                }
                let label_matches = fuzzy::match_strings_sync(
                    &matching_label_candidates,
                    query,
                    smart_case,
                    false,
                    matching_label_candidates.len(),
                    &cancel_filter,
                );
                for label_match in label_matches {
                    let candidate_id = label_match.candidate_id;
                    label_match_results[candidate_id] = Some(label_match);
                }
                filter_match_results.extend(filter_matches);
            }
            (
                CompletionMatchResults {
                    filter_matches: filter_match_results,
                    label_matches: label_match_results,
                    preselected_candidate: None,
                },
                query_at_anchor,
                recovered_candidates,
            )
        });

        let completions = self.completions.clone();
        let preselected_candidates = self.preselected_candidates.clone();
        let sort_completions = self.sort_completions;
        let snippet_sort_order = self.snippet_sort_order;
        let is_live_template_menu = self.source == CompletionsMenuSource::LiveTemplates;
        cx.foreground_executor().spawn(async move {
            let (mut results, query_at_anchor, recovered_candidates) = matches_task.await;
            if is_live_template_menu {
                // Templates may share an abbreviation; sorting keeps the order of equal matches.
                results
                    .filter_matches
                    .sort_by_key(|filter_match| filter_match.candidate_id);
            }

            let completions_ref = completions.borrow();
            let query_for_start = |match_start: Option<text::Anchor>| {
                match_start
                    .and_then(|start| query_at_anchor.get(&start))
                    .map_or(query.as_str(), String::as_str)
            };

            if sort_completions {
                results.filter_matches = Self::sort_string_matches(
                    results.filter_matches,
                    &query_for_start,
                    snippet_sort_order,
                    &completions_ref,
                );
            }

            // Remove duplicate snippet prefixes (e.g., "cool code" will match
            // the text "c c" in two places; we should only show the longer one)
            let mut snippets_seen = HashSet::<(usize, usize)>::default();
            results.filter_matches.retain(|result| {
                match completions_ref[result.candidate_id].snippet_deduplication_key {
                    Some(key) => snippets_seen.insert(key),
                    None => true,
                }
            });

            let preselected = preselected_candidate(
                &results.filter_matches,
                &preselected_candidates,
                &query_for_start,
                snippet_sort_order,
                &completions_ref,
            );
            results.filter_matches.retain(|filter_match| {
                !recovered_candidates.contains(&filter_match.candidate_id)
                    || preselected == Some(filter_match.candidate_id)
            });
            results.preselected_candidate = preselected;

            results
        })
    }

    pub fn set_sort_alphabetically_initial(&mut self, sort_alphabetically: bool) {
        self.sort_alphabetically = sort_alphabetically;
    }

    pub fn set_sort_alphabetically(
        &mut self,
        sort_alphabetically: bool,
        provider: Option<&dyn CompletionProvider>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        if self.sort_alphabetically == sort_alphabetically {
            return;
        }
        self.sort_alphabetically = sort_alphabetically;

        let selected_candidate_id = {
            let entries = self.entries.borrow();
            entries
                .get(self.selected_item)
                .and_then(|entry| entry.as_match().map(|mat| mat.candidate_id))
        };

        let new_entries = if sort_alphabetically {
            let current_entries = self.entries.borrow().clone();
            let completions = self.completions.borrow();
            let sorted = sort_entries_alphabetically(&current_entries, &completions);
            drop(completions);
            self.relevance_entries = Some(current_entries);
            sorted
        } else if let Some(relevance_entries) = self.relevance_entries.take() {
            relevance_entries
        } else {
            cx.notify();
            return;
        };

        *self.entries.borrow_mut() = new_entries;
        self.selected_item = selected_candidate_id
            .and_then(|candidate_id| {
                self.entries.borrow().iter().position(|entry| {
                    entry
                        .as_match()
                        .is_some_and(|mat| mat.candidate_id == candidate_id)
                })
            })
            .or_else(|| self.find_selectable_entry(0, true))
            .unwrap_or(0);
        self.scroll_handle
            .scroll_to_item(self.selected_item, ScrollStrategy::Nearest);
        *self.last_rendered_range.borrow_mut() = None;
        self.handle_selection_changed(provider, window, cx);
    }

    pub fn set_filter_results(
        &mut self,
        match_results: CompletionMatchResults,
        provider: Option<Rc<dyn CompletionProvider>>,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let CompletionMatchResults {
            filter_matches,
            label_matches,
            preselected_candidate,
        } = match_results;
        let completions = self.completions.borrow();
        let mut relevance_entries: Vec<CompletionMenuEntry> =
            Vec::with_capacity(filter_matches.len());
        let mut last_group: Option<&CompletionGroup> = None;
        let mut preselected_entry = None;
        for mat in filter_matches {
            let group = completions[mat.candidate_id].group.as_ref();
            if group != last_group {
                if group.is_some() || last_group.is_some() {
                    if !relevance_entries.is_empty() {
                        relevance_entries.push(CompletionMenuEntry::Divider);
                    }
                    if let Some(label) = group.and_then(|g| g.label.as_ref()) {
                        relevance_entries.push(CompletionMenuEntry::GroupHeader(label.clone()));
                    }
                }
                last_group = group;
            }
            if preselected_candidate == Some(mat.candidate_id) {
                preselected_entry = Some(relevance_entries.len());
            }
            relevance_entries.push(CompletionMenuEntry::Match(mat));
        }
        let relevance_entries = relevance_entries.into_boxed_slice();
        let (entries, initial_selection) = if self.sort_alphabetically {
            let sorted = sort_entries_alphabetically(&relevance_entries, &completions);
            self.relevance_entries = Some(relevance_entries);
            (sorted, None)
        } else {
            self.relevance_entries = None;
            (relevance_entries, preselected_entry)
        };
        drop(completions);
        *self.label_match_state.label_matches.borrow_mut() = label_matches;
        *self.entries.borrow_mut() = entries;
        self.selected_item = initial_selection
            .or_else(|| self.find_selectable_entry(0, true))
            .unwrap_or(0);
        self.scroll_handle
            .scroll_to_item_strict(self.selected_item, ScrollStrategy::Center);
        *self.last_rendered_range.borrow_mut() = None;
        self.handle_selection_changed(provider.as_deref(), window, cx);
    }

    pub fn sort_string_matches<'query>(
        matches: Vec<StringMatch>,
        query_for_start: impl Fn(Option<text::Anchor>) -> &'query str,
        snippet_sort_order: SnippetSortOrder,
        completions: &[Completion],
    ) -> Vec<StringMatch> {
        let mut matches = matches;

        if snippet_sort_order == SnippetSortOrder::None {
            matches
                .retain(|string_match| !completions[string_match.candidate_id].is_snippet_kind());
        }

        // The key allocates, so build it once per match.
        matches.sort_by_cached_key(|string_match| {
            match_tier(
                string_match,
                completions,
                &query_for_start,
                snippet_sort_order,
            )
        });
        raise_exact_postfix_template(&mut matches, &query_for_start, completions);

        matches
    }

    pub fn preserve_markdown_cache(&mut self, prev_menu: CompletionsMenu) {
        self.markdown_cache = prev_menu.markdown_cache.clone();

        // Convert ForCandidate cache keys to ForCompletionMatch keys.
        let prev_completions = prev_menu.completions.borrow();
        self.markdown_cache
            .borrow_mut()
            .retain_mut(|(key, _markdown)| match key {
                MarkdownCacheKey::ForCompletionMatch { .. } => true,
                MarkdownCacheKey::ForCandidate { candidate_id } => {
                    if let Some(completion) = prev_completions.get(*candidate_id) {
                        match &completion.documentation {
                            Some(CompletionDocumentation::MultiLineMarkdown(source)) => {
                                *key = MarkdownCacheKey::ForCompletionMatch {
                                    new_text: completion.new_text.clone(),
                                    markdown_source: source.clone(),
                                };
                                true
                            }
                            _ => false,
                        }
                    } else {
                        false
                    }
                }
            });
    }

    pub fn scroll_aside(
        &mut self,
        amount: ScrollAmount,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        let mut offset = self.scroll_handle_aside.offset();

        offset.y -= amount.pixels(
            window.line_height(),
            self.scroll_handle_aside.bounds().size.height - px(16.),
        ) / 2.0;

        cx.notify();
        self.scroll_handle_aside.set_offset(offset);
    }
}

fn completion_popup_container(cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    let is_light = cx.theme().appearance() == Appearance::Light;
    ui::v_flex()
        .bg(colors.elevated_surface_background)
        .rounded(COMPLETION_MENU_RADIUS)
        .border_1()
        .border_color(colors.border)
        .shadow(vec![
            BoxShadow::new(
                px(0.),
                px(6.),
                hsla(0., 0., 0., if is_light { 0.12 } else { 0.45 }),
            )
            .blur_radius(px(20.)),
        ])
}

fn sort_entries_alphabetically(
    entries: &[CompletionMenuEntry],
    completions: &[Completion],
) -> Box<[CompletionMenuEntry]> {
    let mut matches: Vec<StringMatch> = entries
        .iter()
        .filter_map(|entry| match entry {
            CompletionMenuEntry::Match(mat) => Some(mat.clone()),
            CompletionMenuEntry::Divider | CompletionMenuEntry::GroupHeader(_) => None,
        })
        .collect();
    matches.sort_by(|left, right| {
        let left_label = completions[left.candidate_id].label.filter_text();
        let right_label = completions[right.candidate_id].label.filter_text();
        left_label
            .to_lowercase()
            .cmp(&right_label.to_lowercase())
            .then_with(|| left_label.cmp(right_label))
    });
    matches
        .into_iter()
        .map(CompletionMenuEntry::Match)
        .collect()
}

fn completion_detail_text(completion: &Completion, suffix_text: &str) -> Option<String> {
    if let Some(lsp_completion) = completion.source.lsp_completion(false) {
        if let Some(detail) = lsp_completion.detail.as_deref() {
            let trimmed = detail.trim();
            if trimmed.contains(" (from ") && !trimmed.starts_with("func(") {
                return Some(trimmed.replace('\n', " "));
            }
        }
        if suffix_text.trim().is_empty() {
            if let Some(description) = lsp_completion
                .label_details
                .as_ref()
                .and_then(|details| details.description.as_deref())
            {
                let trimmed = description.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.replace('\n', " "));
                }
            }
        }
    }

    let trimmed_suffix = suffix_text.trim();
    if !trimmed_suffix.is_empty() {
        return Some(trimmed_suffix.to_string());
    }

    if let Some(lsp_completion) = completion.source.lsp_completion(false)
        && completion.label.text == lsp_completion.label
        && let Some(detail) = lsp_completion.detail.as_deref()
    {
        let trimmed = detail.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.replace('\n', " "));
        }
    }

    None
}

fn completion_footer_hint(window: &Window, cx: &App) -> SharedString {
    let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
    key_context.add("Editor");
    key_context.add("menu");
    key_context.add("showing_completions");

    let insert_key = window
        .bindings_for_action_in_context(&ConfirmCompletion::default(), key_context.clone())
        .into_iter()
        .last()
        .or_else(|| {
            window
                .bindings_for_action_in_context(&ConfirmCompletionInsert, key_context.clone())
                .into_iter()
                .last()
        })
        .map(|binding| compact_keystrokes_label(binding.keystrokes()));
    let replace_key = window
        .bindings_for_action_in_context(&ConfirmCompletionReplace, key_context)
        .into_iter()
        .last()
        .map(|binding| compact_keystrokes_label(binding.keystrokes()));

    match (insert_key, replace_key) {
        (Some(insert), Some(replace)) => {
            format!("Press {insert} to insert, {replace} to replace").into()
        }
        (Some(insert), None) => format!("Press {insert} to insert").into(),
        (None, Some(replace)) => format!("Press {replace} to replace").into(),
        (None, None) => SharedString::default(),
    }
}

fn compact_keystrokes_label(keystrokes: &[KeybindingKeystroke]) -> String {
    let is_mac = cfg!(target_os = "macos");
    keystrokes
        .iter()
        .map(|keystroke| {
            let modifiers = keystroke.modifiers();
            let mut label = String::new();
            if is_mac {
                if modifiers.control {
                    label.push('⌃');
                }
                if modifiers.alt {
                    label.push('⌥');
                }
                if modifiers.shift {
                    label.push('⇧');
                }
                if modifiers.platform {
                    label.push('⌘');
                }
            } else {
                if modifiers.control {
                    label.push_str("Ctrl+");
                }
                if modifiers.alt {
                    label.push_str("Alt+");
                }
                if modifiers.shift {
                    label.push_str("Shift+");
                }
                if modifiers.platform {
                    label.push_str("Super+");
                }
            }
            let key = keystroke.key();
            match key {
                "enter" | "return" => label.push('↵'),
                "tab" => label.push('⇥'),
                "space" => label.push_str("Space"),
                "escape" => label.push_str("Esc"),
                other => label.push_str(&other.to_uppercase()),
            }
            label
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn render_completion_kind_icon(
    kind: Option<CompletionItemKind>,
    item_ix: usize,
    appearance: Appearance,
    style: &EditorStyle,
) -> AnyElement {
    let Some(kind) = kind else {
        return div()
            .flex_none()
            .size(COMPLETION_MENU_ICON_SIZE)
            .into_any_element();
    };

    if let Some(icon_path) = completion_kind_icon_path(kind, appearance) {
        return div()
            .id(("completion-kind", item_ix))
            .flex_none()
            .size(COMPLETION_MENU_ICON_SIZE)
            .flex()
            .items_center()
            .justify_center()
            .tooltip(Tooltip::text(completion_kind_name(kind)))
            .child(
                img(ImageSource::Resource(Resource::Embedded(icon_path.into())))
                    .size(COMPLETION_MENU_ICON_SIZE)
                    .flex_none(),
            )
            .into_any_element();
    }

    render_completion_kind_letter(Some(kind), item_ix, style)
}

fn completion_kind_icon_path(
    kind: CompletionItemKind,
    appearance: Appearance,
) -> Option<&'static str> {
    let dark = appearance == Appearance::Dark;
    Some(match (kind, dark) {
        (
            CompletionItemKind::CONSTANT
            | CompletionItemKind::VALUE
            | CompletionItemKind::UNIT
            | CompletionItemKind::ENUM_MEMBER,
            false,
        ) => "icons/symbols/constant.svg",
        (
            CompletionItemKind::CONSTANT
            | CompletionItemKind::VALUE
            | CompletionItemKind::UNIT
            | CompletionItemKind::ENUM_MEMBER,
            true,
        ) => "icons/symbols/constant_dark.svg",
        (CompletionItemKind::FUNCTION, false) => "icons/symbols/function.svg",
        (CompletionItemKind::FUNCTION, true) => "icons/symbols/function_dark.svg",
        (CompletionItemKind::METHOD, false) => "icons/symbols/method.svg",
        (CompletionItemKind::METHOD, true) => "icons/symbols/method_dark.svg",
        (CompletionItemKind::CONSTRUCTOR, false) => "icons/symbols/constructor.svg",
        (CompletionItemKind::CONSTRUCTOR, true) => "icons/symbols/constructor_dark.svg",
        (CompletionItemKind::FIELD | CompletionItemKind::EVENT, false) => "icons/symbols/field.svg",
        (CompletionItemKind::FIELD | CompletionItemKind::EVENT, true) => {
            "icons/symbols/field_dark.svg"
        }
        (CompletionItemKind::PROPERTY, false) => "icons/symbols/property.svg",
        (CompletionItemKind::PROPERTY, true) => "icons/symbols/property_dark.svg",
        (CompletionItemKind::VARIABLE | CompletionItemKind::REFERENCE, false) => {
            "icons/symbols/variable.svg"
        }
        (CompletionItemKind::VARIABLE | CompletionItemKind::REFERENCE, true) => {
            "icons/symbols/variable_dark.svg"
        }
        (CompletionItemKind::CLASS, false) => "icons/symbols/class.svg",
        (CompletionItemKind::CLASS, true) => "icons/symbols/class_dark.svg",
        (CompletionItemKind::INTERFACE, false) => "icons/symbols/interface.svg",
        (CompletionItemKind::INTERFACE, true) => "icons/symbols/interface_dark.svg",
        (CompletionItemKind::ENUM, false) => "icons/symbols/enum.svg",
        (CompletionItemKind::ENUM, true) => "icons/symbols/enum_dark.svg",
        (CompletionItemKind::STRUCT, false) => "icons/symbols/record.svg",
        (CompletionItemKind::STRUCT, true) => "icons/symbols/record_dark.svg",
        (CompletionItemKind::TYPE_PARAMETER, false) => "icons/symbols/type.svg",
        (CompletionItemKind::TYPE_PARAMETER, true) => "icons/symbols/type_dark.svg",
        (CompletionItemKind::MODULE, false) => "icons/symbols/module.svg",
        (CompletionItemKind::MODULE, true) => "icons/symbols/module_dark.svg",
        (CompletionItemKind::FOLDER, false) => "icons/symbols/package.svg",
        (CompletionItemKind::FOLDER, true) => "icons/symbols/package_dark.svg",
        (CompletionItemKind::SNIPPET, false) => "icons/symbols/template.svg",
        (CompletionItemKind::SNIPPET, true) => "icons/symbols/template_dark.svg",
        _ => return None,
    })
}

fn render_completion_kind_letter(
    kind: Option<CompletionItemKind>,
    item_ix: usize,
    style: &EditorStyle,
) -> AnyElement {
    let badge = div()
        .flex_none()
        .w(COMPLETION_MENU_ICON_SIZE)
        .text_center()
        .text_size(rems_from_px(11_f32))
        .line_height(rems_from_px(14_f32));

    let Some(kind) = kind else {
        return badge.into_any_element();
    };
    let Some(letter) = completion_kind_letter(kind) else {
        return badge.into_any_element();
    };

    let color = completion_kind_highlight_name(kind)
        .and_then(|name| {
            style.syntax.style_for_name(name).or_else(|| {
                let (parent, _) = name.rsplit_once('.')?;
                style.syntax.style_for_name(parent)
            })
        })
        .and_then(|hl| hl.color);

    badge
        .id(("completion-kind", item_ix))
        .tooltip(Tooltip::text(completion_kind_name(kind)))
        .child(letter)
        .when_some(color, |element, color| element.text_color(color))
        .into_any_element()
}

fn completion_kind_name(kind: CompletionItemKind) -> &'static str {
    match kind {
        CompletionItemKind::TEXT => "Text",
        CompletionItemKind::METHOD => "Method",
        CompletionItemKind::FUNCTION => "Function",
        CompletionItemKind::CONSTRUCTOR => "Constructor",
        CompletionItemKind::FIELD => "Field",
        CompletionItemKind::VARIABLE => "Variable",
        CompletionItemKind::CLASS => "Class",
        CompletionItemKind::INTERFACE => "Interface",
        CompletionItemKind::MODULE => "Module",
        CompletionItemKind::PROPERTY => "Property",
        CompletionItemKind::UNIT => "Unit",
        CompletionItemKind::VALUE => "Value",
        CompletionItemKind::ENUM => "Enum",
        CompletionItemKind::KEYWORD => "Keyword",
        CompletionItemKind::SNIPPET => "Snippet",
        CompletionItemKind::COLOR => "Color",
        CompletionItemKind::FILE => "File",
        CompletionItemKind::REFERENCE => "Reference",
        CompletionItemKind::FOLDER => "Folder",
        CompletionItemKind::ENUM_MEMBER => "Enum Member",
        CompletionItemKind::CONSTANT => "Constant",
        CompletionItemKind::STRUCT => "Struct",
        CompletionItemKind::EVENT => "Event",
        CompletionItemKind::OPERATOR => "Operator",
        CompletionItemKind::TYPE_PARAMETER => "Type Parameter",
        _ => "Unknown",
    }
}

fn completion_kind_letter(kind: CompletionItemKind) -> Option<&'static str> {
    Some(match kind {
        CompletionItemKind::TEXT => "t",
        CompletionItemKind::METHOD => "m",
        CompletionItemKind::FUNCTION => "f",
        CompletionItemKind::CONSTRUCTOR => "C",
        CompletionItemKind::FIELD => "f",
        CompletionItemKind::VARIABLE => "v",
        CompletionItemKind::CLASS => "c",
        CompletionItemKind::INTERFACE => "i",
        CompletionItemKind::MODULE => "M",
        CompletionItemKind::PROPERTY => "p",
        CompletionItemKind::UNIT => "u",
        CompletionItemKind::VALUE => "v",
        CompletionItemKind::ENUM => "e",
        CompletionItemKind::KEYWORD => "k",
        CompletionItemKind::SNIPPET => "s",
        CompletionItemKind::COLOR => "c",
        CompletionItemKind::FILE => "F",
        CompletionItemKind::REFERENCE => "r",
        CompletionItemKind::FOLDER => "D",
        CompletionItemKind::ENUM_MEMBER => "e",
        CompletionItemKind::CONSTANT => "c",
        CompletionItemKind::STRUCT => "S",
        CompletionItemKind::EVENT => "E",
        CompletionItemKind::OPERATOR => "o",
        CompletionItemKind::TYPE_PARAMETER => "T",
        _ => return None,
    })
}

fn completion_kind_highlight_name(kind: CompletionItemKind) -> Option<&'static str> {
    Some(match kind {
        CompletionItemKind::CLASS => "type",
        CompletionItemKind::CONSTANT => "constant",
        CompletionItemKind::CONSTRUCTOR => "constructor",
        CompletionItemKind::ENUM => "enum",
        CompletionItemKind::ENUM_MEMBER => "variant",
        CompletionItemKind::FIELD => "property",
        CompletionItemKind::FUNCTION => "function",
        CompletionItemKind::INTERFACE => "type",
        CompletionItemKind::METHOD => "function.method",
        CompletionItemKind::MODULE => "namespace",
        CompletionItemKind::OPERATOR => "operator",
        CompletionItemKind::PROPERTY => "property",
        CompletionItemKind::STRUCT => "type",
        CompletionItemKind::TYPE_PARAMETER => "type",
        CompletionItemKind::VARIABLE => "variable",
        CompletionItemKind::KEYWORD => "keyword",
        CompletionItemKind::SNIPPET => "string",
        _ => return None,
    })
}

fn split_completion_label<'a>(
    text: &'a str,
    filter_range: &Range<usize>,
    highlights: &[(Range<usize>, HighlightStyle)],
) -> (
    (&'a str, Vec<(Range<usize>, HighlightStyle)>),
    (&'a str, Vec<(Range<usize>, HighlightStyle)>),
) {
    let (main_text, suffix_text) = text.split_at(filter_range.end);
    let main_highlights = highlights
        .iter()
        .filter_map(|(range, highlight)| {
            if range.start >= filter_range.end {
                return None;
            }
            let clamped_end = range.end.min(filter_range.end);
            Some((range.start..clamped_end, *highlight))
        })
        .collect();
    let suffix_highlights = highlights
        .iter()
        .filter_map(|(range, highlight)| {
            if range.end <= filter_range.end {
                return None;
            }
            let shifted_start = range.start.saturating_sub(filter_range.end);
            let shifted_end = range.end - filter_range.end;
            let mut highlight = *highlight;
            if highlight.color.is_none() {
                highlight.fade_out = None;
            }
            Some((shifted_start..shifted_end, highlight))
        })
        .collect();
    (
        (main_text, main_highlights),
        (suffix_text, suffix_highlights),
    )
}

fn exact_case_match_count(query: &str, string_match: &StringMatch) -> usize {
    let mut exact_matches = 0;
    let mut query_chars = query.chars();
    let mut next_query_char = query_chars.next();
    let mut matched_positions = string_match.positions.iter().copied().peekable();

    for (index, candidate_char) in string_match.string.char_indices() {
        if matched_positions.peek() == Some(&index) {
            let Some(query_char) = next_query_char else {
                break;
            };

            if query_char == candidate_char {
                exact_matches += 1;
            }

            matched_positions.next();
            next_query_char = query_chars.next();
        }
    }

    exact_matches
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MatchTier<'a> {
    WordStartMatch {
        /// A template goes first when its whole abbreviation was typed, and last until then.
        sort_live_template: u8,
        sort_exact: Reverse<i32>,
        sort_snippet: Reverse<i32>,
        sort_score: Reverse<OrderedFloat<f64>>,
        sort_positions: Vec<usize>,
        sort_exact_case_matches: Reverse<usize>,
        sort_text: Option<&'a str>,
        sort_kind: usize,
        sort_label: &'a str,
    },
    OtherMatch {
        sort_score: Reverse<OrderedFloat<f64>>,
    },
    /// Below every member, also one with the same name. A template whose whole key was typed is
    /// then moved above the members that do not start with the query.
    PostfixTemplate {
        sort_exact: Reverse<bool>,
        sort_score: Reverse<OrderedFloat<f64>>,
        sort_label: &'a str,
    },
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MatchQuality {
    WordStartMatch {
        sort_exact: Reverse<i32>,
        sort_score: Reverse<OrderedFloat<f64>>,
        sort_positions: Vec<usize>,
        sort_exact_case_matches: Reverse<usize>,
    },
    OtherMatch {
        sort_score: Reverse<OrderedFloat<f64>>,
    },
    PostfixTemplate {
        sort_score: Reverse<OrderedFloat<f64>>,
    },
}

impl From<MatchTier<'_>> for MatchQuality {
    fn from(match_tier: MatchTier<'_>) -> Self {
        match match_tier {
            MatchTier::WordStartMatch {
                sort_exact,
                sort_score,
                sort_positions,
                sort_exact_case_matches,
                ..
            } => Self::WordStartMatch {
                sort_exact,
                sort_score,
                sort_positions,
                sort_exact_case_matches,
            },
            MatchTier::OtherMatch { sort_score } => Self::OtherMatch { sort_score },
            MatchTier::PostfixTemplate { sort_score, .. } => Self::PostfixTemplate { sort_score },
        }
    }
}

fn match_tier<'a, 'query>(
    string_match: &StringMatch,
    completions: &'a [Completion],
    query_for_start: impl Fn(Option<text::Anchor>) -> &'query str,
    snippet_sort_order: SnippetSortOrder,
) -> MatchTier<'a> {
    let completion = &completions[string_match.candidate_id];

    let sort_text = match &completion.source {
        CompletionSource::Lsp { lsp_completion, .. } => lsp_completion.sort_text.as_deref(),
        CompletionSource::Dap { sort_text } => Some(sort_text.as_str()),
        _ => None,
    };

    let (sort_kind, sort_label) = completion.sort_key();

    let score = string_match.score;
    let sort_score = Reverse(OrderedFloat(score));

    // Snippets do their own first-letter matching logic elsewhere.
    let is_snippet = completion.is_snippet_kind();
    let query = query_for_start(completion.match_start);
    if let CompletionSource::PostfixTemplate { .. } = completion.source {
        return MatchTier::PostfixTemplate {
            sort_exact: Reverse(completion.filter_text() == query),
            sort_score,
            sort_label,
        };
    }
    let query_start_lower = query
        .chars()
        .next()
        .and_then(|character| character.to_lowercase().next());
    let query_start_doesnt_match_split_words = !is_snippet
        && query_start_lower
            .map(|query_char| {
                !split_words(&string_match.string).any(|word| {
                    word.chars().next().and_then(|c| c.to_lowercase().next()) == Some(query_char)
                })
            })
            .unwrap_or(false);

    if query_start_doesnt_match_split_words {
        MatchTier::OtherMatch { sort_score }
    } else {
        let sort_snippet = match snippet_sort_order {
            SnippetSortOrder::Top => Reverse(if is_snippet { 1 } else { 0 }),
            SnippetSortOrder::Bottom => Reverse(if is_snippet { 0 } else { 1 }),
            SnippetSortOrder::Inline => Reverse(0),
            SnippetSortOrder::None => Reverse(0),
        };
        let sort_positions = string_match.positions.clone();
        let sort_exact_case_matches = Reverse(exact_case_match_count(query, string_match));
        let sort_exact = Reverse(if completion.filter_text() == query {
            1
        } else {
            0
        });

        let sort_live_template = match &completion.source {
            CompletionSource::LiveTemplate { .. } if completion.filter_text() == query => 0,
            CompletionSource::LiveTemplate { .. }
                if snippet_sort_order != SnippetSortOrder::Top =>
            {
                2
            }
            _ => 1,
        };

        MatchTier::WordStartMatch {
            sort_live_template,
            sort_exact,
            sort_snippet,
            sort_score,
            sort_positions,
            sort_exact_case_matches,
            sort_text,
            sort_kind,
            sort_label,
        }
    }
}

fn is_exact_postfix_template<'query>(
    completion: &Completion,
    query_for_start: impl Fn(Option<text::Anchor>) -> &'query str,
) -> bool {
    matches!(completion.source, CompletionSource::PostfixTemplate { .. })
        && completion.filter_text() == query_for_start(completion.match_start)
}

fn starts_with_query<'query>(
    completion: &Completion,
    query_for_start: impl Fn(Option<text::Anchor>) -> &'query str,
) -> bool {
    let mut characters = completion
        .filter_text()
        .chars()
        .flat_map(char::to_lowercase);
    query_for_start(completion.match_start)
        .chars()
        .flat_map(char::to_lowercase)
        .all(|character| characters.next() == Some(character))
}

/// A whole key says that the template is wanted, more than a loose match of a member does.
fn raise_exact_postfix_template<'query>(
    matches: &mut [StringMatch],
    query_for_start: impl Fn(Option<text::Anchor>) -> &'query str,
    completions: &[Completion],
) {
    let Some(templates_start) = matches.iter().position(|string_match| {
        matches!(
            completions[string_match.candidate_id].source,
            CompletionSource::PostfixTemplate { .. }
        )
    }) else {
        return;
    };
    let exact_count = matches[templates_start..]
        .iter()
        .take_while(|string_match| {
            is_exact_postfix_template(&completions[string_match.candidate_id], &query_for_start)
        })
        .count();
    if exact_count == 0 {
        return;
    }
    let first_loose_member = matches[..templates_start].iter().position(|string_match| {
        !starts_with_query(&completions[string_match.candidate_id], &query_for_start)
    });
    if let Some(first_loose_member) = first_loose_member {
        matches[first_loose_member..templates_start + exact_count].rotate_right(exact_count);
    }
}

fn preselected_candidate<'query>(
    matches: &[StringMatch],
    preselected_candidates: &HashSet<usize>,
    query_for_start: impl Fn(Option<text::Anchor>) -> &'query str,
    snippet_sort_order: SnippetSortOrder,
    completions: &[Completion],
) -> Option<usize> {
    let match_quality = |string_match: &StringMatch| {
        MatchQuality::from(match_tier(
            string_match,
            completions,
            &query_for_start,
            snippet_sort_order,
        ))
    };
    let first_preselected = matches
        .iter()
        .position(|string_match| preselected_candidates.contains(&string_match.candidate_id))?;
    let best_quality = matches
        .iter()
        .filter(|string_match| {
            // Listed below the others until its whole abbreviation is typed.
            let completion = &completions[string_match.candidate_id];
            !matches!(completion.source, CompletionSource::LiveTemplate { .. })
                || completion.filter_text() == query_for_start(completion.match_start)
        })
        .map(match_quality)
        .min()?;
    let has_exact_postfix_template = matches.iter().any(|string_match| {
        is_exact_postfix_template(&completions[string_match.candidate_id], &query_for_start)
    });
    matches[first_preselected..]
        .iter()
        .find(|string_match| {
            preselected_candidates.contains(&string_match.candidate_id)
                && match_quality(string_match) == best_quality
                && (!has_exact_postfix_template
                    || starts_with_query(&completions[string_match.candidate_id], &query_for_start))
        })
        .map(|string_match| string_match.candidate_id)
}

#[derive(Clone)]
pub struct AvailableCodeAction {
    pub action: CodeAction,
    pub provider: Rc<dyn CodeActionProvider>,
}

#[derive(Clone)]
pub struct CodeActionContents {
    tasks: Option<Rc<ResolvedTasks>>,
    actions: Option<Rc<[AvailableCodeAction]>>,
    debug_scenarios: Vec<DebugScenario>,
    executors: Vec<ExecutorAction>,
    pub(crate) context: TaskContext,
}

/// Runs a task with an executor, such as a coverage tool.
#[derive(Clone)]
pub struct ExecutorAction {
    pub executor: RunExecutor,
    pub task_source_kind: TaskSourceKind,
    pub task: ResolvedTask,
    pub disabled_reason: Option<String>,
}

impl CodeActionContents {
    pub(crate) fn new(
        tasks: Option<ResolvedTasks>,
        actions: Option<Rc<[AvailableCodeAction]>>,
        debug_scenarios: Vec<DebugScenario>,
        context: TaskContext,
    ) -> Self {
        Self {
            tasks: tasks.map(Rc::new),
            actions,
            debug_scenarios,
            executors: Vec::new(),
            context,
        }
    }

    /// Offers the executors that can run the first task, or says why none can run now.
    pub(crate) fn with_executors(mut self, unavailable: Option<String>, cx: &App) -> Self {
        if let Some((kind, task)) = self
            .tasks
            .as_ref()
            .and_then(|tasks| tasks.templates.first())
        {
            self.executors = run_executors_for(&task.resolved, cx)
                .into_iter()
                .map(|executor| ExecutorAction {
                    executor,
                    task_source_kind: kind.clone(),
                    task: task.clone(),
                    disabled_reason: unavailable.clone(),
                })
                .collect();
        }
        self
    }

    pub fn tasks(&self) -> Option<&ResolvedTasks> {
        self.tasks.as_deref()
    }

    fn len(&self) -> usize {
        let tasks_len = self.tasks.as_ref().map_or(0, |tasks| tasks.templates.len());
        let code_actions_len = self.actions.as_ref().map_or(0, |actions| actions.len());
        tasks_len + code_actions_len + self.debug_scenarios.len() + self.executors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn iter(&self) -> impl Iterator<Item = CodeActionsItem> + '_ {
        self.tasks
            .iter()
            .flat_map(|tasks| {
                tasks
                    .templates
                    .iter()
                    .map(|(kind, task)| CodeActionsItem::Task(kind.clone(), task.clone()))
            })
            .chain(self.actions.iter().flat_map(|actions| {
                actions.iter().map(|available| CodeActionsItem::CodeAction {
                    action: available.action.clone(),
                    provider: available.provider.clone(),
                })
            }))
            .chain(
                self.debug_scenarios
                    .iter()
                    .cloned()
                    .map(CodeActionsItem::DebugScenario),
            )
            .chain(
                self.executors
                    .iter()
                    .cloned()
                    .map(CodeActionsItem::Executor),
            )
    }

    pub fn get(&self, mut index: usize) -> Option<CodeActionsItem> {
        if let Some(tasks) = &self.tasks {
            if let Some((kind, task)) = tasks.templates.get(index) {
                return Some(CodeActionsItem::Task(kind.clone(), task.clone()));
            } else {
                index -= tasks.templates.len();
            }
        }
        if let Some(actions) = &self.actions {
            if let Some(available) = actions.get(index) {
                return Some(CodeActionsItem::CodeAction {
                    action: available.action.clone(),
                    provider: available.provider.clone(),
                });
            } else {
                index -= actions.len();
            }
        }

        if let Some(scenario) = self.debug_scenarios.get(index) {
            return Some(CodeActionsItem::DebugScenario(scenario.clone()));
        }
        index -= self.debug_scenarios.len();

        self.executors
            .get(index)
            .cloned()
            .map(CodeActionsItem::Executor)
    }
}

#[derive(Clone)]
pub enum CodeActionsItem {
    Task(TaskSourceKind, ResolvedTask),
    CodeAction {
        action: CodeAction,
        provider: Rc<dyn CodeActionProvider>,
    },
    DebugScenario(DebugScenario),
    Executor(ExecutorAction),
}

impl CodeActionsItem {
    pub fn label(&self) -> String {
        match self {
            Self::CodeAction { action, .. } => action.lsp_action.title().to_owned(),
            Self::Task(_, task) => task.resolved_label.clone(),
            Self::DebugScenario(scenario) => scenario.label.to_string(),
            Self::Executor(action) => (action.executor.label)(&action.task.resolved_label),
        }
    }

    pub fn menu_label(&self) -> String {
        match self {
            Self::CodeAction { action, .. } => action.lsp_action.title().replace("\n", ""),
            Self::Task(_, task) => task.resolved_label.replace("\n", ""),
            Self::DebugScenario(scenario) => format!("debug: {}", scenario.label),
            Self::Executor(_) => self.label().replace("\n", ""),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CodeActionGroup {
    QuickFix,
    Intention,
    Refactor,
    Task,
    Disabled,
}

impl CodeActionGroup {
    fn section_id(self) -> u8 {
        match self {
            Self::QuickFix => 0,
            Self::Intention | Self::Refactor => 1,
            Self::Task => 2,
            Self::Disabled => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeActionsMenuRow {
    Item {
        item_ix: usize,
        group: CodeActionGroup,
        preferred: bool,
        disabled_reason: Option<String>,
        has_options: bool,
    },
    Divider,
}

pub fn is_quick_fix_kind(kind: &lsp::CodeActionKind) -> bool {
    let s = kind.as_str();
    s == "quickfix" || s.starts_with("quickfix.")
}

pub fn is_refactor_kind(kind: &lsp::CodeActionKind) -> bool {
    let s = kind.as_str();
    s == "refactor" || s.starts_with("refactor.")
}

pub fn classify_code_action_group(
    kind: Option<&lsp::CodeActionKind>,
    disabled: bool,
) -> CodeActionGroup {
    if disabled {
        return CodeActionGroup::Disabled;
    }
    match kind {
        Some(kind) if is_quick_fix_kind(kind) => CodeActionGroup::QuickFix,
        Some(kind) if is_refactor_kind(kind) => CodeActionGroup::Refactor,
        _ => CodeActionGroup::Intention,
    }
}

pub fn code_action_item_meta(item: &CodeActionsItem) -> (CodeActionGroup, bool, Option<String>) {
    match item {
        CodeActionsItem::CodeAction { action, .. } => {
            let (preferred, disabled_reason) = match &action.lsp_action {
                project::LspAction::Action(lsp_action) => (
                    lsp_action.is_preferred.unwrap_or(false),
                    lsp_action
                        .disabled
                        .as_ref()
                        .map(|disabled| disabled.reason.clone()),
                ),
                project::LspAction::Command(_) | project::LspAction::CodeLens(_) => (false, None),
            };
            let kind = action.lsp_action.action_kind();
            let group = classify_code_action_group(kind.as_ref(), disabled_reason.is_some());
            (group, preferred, disabled_reason)
        }
        CodeActionsItem::Task(_, _) | CodeActionsItem::DebugScenario(_) => {
            (CodeActionGroup::Task, false, None)
        }
        CodeActionsItem::Executor(action) => {
            (CodeActionGroup::Task, false, action.disabled_reason.clone())
        }
    }
}

pub fn build_code_action_menu_rows(
    actions: &CodeActionContents,
    filter_query: &str,
) -> Vec<CodeActionsMenuRow> {
    let query = filter_query.trim().to_lowercase();
    let mut entries: Vec<(usize, CodeActionGroup, bool, Option<String>)> = actions
        .iter()
        .enumerate()
        .filter_map(|(item_ix, item)| {
            if !query.is_empty() && !matches_filter_query(&item.menu_label(), &query) {
                return None;
            }
            let (group, preferred, disabled_reason) = code_action_item_meta(&item);
            Some((item_ix, group, preferred, disabled_reason))
        })
        .collect();

    entries.sort_by_key(|(ix, group, preferred, _)| {
        (group.section_id(), std::cmp::Reverse(*preferred), *ix)
    });

    let mut rows = Vec::with_capacity(entries.len() + 3);
    let mut previous_section: Option<u8> = None;
    for (item_ix, group, preferred, disabled_reason) in entries {
        let section = group.section_id();
        if let Some(prev) = previous_section
            && prev != section
        {
            rows.push(CodeActionsMenuRow::Divider);
        }
        rows.push(CodeActionsMenuRow::Item {
            item_ix,
            group,
            preferred,
            disabled_reason,
            has_options: false,
        });
        previous_section = Some(section);
    }
    rows
}

fn matches_filter_query(label: &str, lower_query: &str) -> bool {
    let lower_label = label.to_lowercase();
    if lower_label.contains(lower_query) {
        return true;
    }
    let mut chars = lower_label.chars();
    lower_query
        .chars()
        .all(|needle| chars.any(|hay| hay == needle))
}

pub struct CodeActionsMenu {
    pub actions: CodeActionContents,
    pub buffer: Entity<Buffer>,
    pub selected_item: usize,
    pub scroll_handle: UniformListScrollHandle,
    pub deployed_from: Option<CodeActionSource>,
    pub has_error_diagnostic: bool,
    pub filter_query: String,
    pub visible_rows: Vec<CodeActionsMenuRow>,
}

impl CodeActionsMenu {
    pub fn new(
        buffer: Entity<Buffer>,
        actions: CodeActionContents,
        deployed_from: Option<CodeActionSource>,
        has_error_diagnostic: bool,
    ) -> Self {
        let visible_rows = build_code_action_menu_rows(&actions, "");
        let selected_item = Self::first_selectable_in(&visible_rows).unwrap_or(0);
        Self {
            actions,
            buffer,
            selected_item,
            scroll_handle: UniformListScrollHandle::default(),
            deployed_from,
            has_error_diagnostic,
            filter_query: String::new(),
            visible_rows,
        }
    }

    fn first_selectable_in(rows: &[CodeActionsMenuRow]) -> Option<usize> {
        rows.iter()
            .position(|row| {
                matches!(
                    row,
                    CodeActionsMenuRow::Item {
                        disabled_reason: None,
                        ..
                    }
                )
            })
            .or_else(|| {
                rows.iter()
                    .position(|row| matches!(row, CodeActionsMenuRow::Item { .. }))
            })
    }

    pub fn selected_action_index(&self) -> Option<usize> {
        match self.visible_rows.get(self.selected_item) {
            Some(CodeActionsMenuRow::Item {
                item_ix,
                disabled_reason: None,
                ..
            }) => Some(*item_ix),
            _ => None,
        }
    }

    pub fn visible_rows(&self) -> &[CodeActionsMenuRow] {
        &self.visible_rows
    }

    pub fn accept_filter_input(&mut self, text: &str, cx: &mut Context<Editor>) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.filter_query.is_empty() && text.chars().all(char::is_whitespace) {
            return false;
        }
        if text.chars().any(char::is_control) {
            return false;
        }
        self.filter_query.push_str(text);
        self.rebuild_filter_rows();
        cx.notify();
        true
    }

    pub fn pop_filter_char(&mut self, cx: &mut Context<Editor>) -> bool {
        if self.filter_query.is_empty() {
            return false;
        }
        self.filter_query.pop();
        self.rebuild_filter_rows();
        cx.notify();
        true
    }

    fn rebuild_filter_rows(&mut self) {
        self.visible_rows = build_code_action_menu_rows(&self.actions, &self.filter_query);
        self.selected_item = Self::first_selectable_in(&self.visible_rows).unwrap_or(0);
        if !self.visible_rows.is_empty() {
            self.scroll_handle
                .scroll_to_item(self.selected_item, ScrollStrategy::Top);
        }
    }

    fn is_row_selectable(&self, ix: usize) -> bool {
        matches!(
            self.visible_rows.get(ix),
            Some(CodeActionsMenuRow::Item {
                disabled_reason: None,
                ..
            })
        )
    }

    fn select_first(&mut self, cx: &mut Context<Editor>) {
        if self.visible_rows.is_empty() {
            return;
        }
        let next = if self.scroll_handle.y_flipped() {
            (0..self.visible_rows.len())
                .rev()
                .find(|&ix| self.is_row_selectable(ix))
        } else {
            (0..self.visible_rows.len()).find(|&ix| self.is_row_selectable(ix))
        };
        if let Some(next) = next {
            self.selected_item = next;
            self.scroll_handle
                .scroll_to_item(self.selected_item, ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn select_last(&mut self, cx: &mut Context<Editor>) {
        if self.visible_rows.is_empty() {
            return;
        }
        let next = if self.scroll_handle.y_flipped() {
            (0..self.visible_rows.len()).find(|&ix| self.is_row_selectable(ix))
        } else {
            (0..self.visible_rows.len())
                .rev()
                .find(|&ix| self.is_row_selectable(ix))
        };
        if let Some(next) = next {
            self.selected_item = next;
            self.scroll_handle
                .scroll_to_item(self.selected_item, ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn select_prev(&mut self, cx: &mut Context<Editor>) {
        if self.visible_rows.is_empty() {
            return;
        }
        self.selected_item = if self.scroll_handle.y_flipped() {
            self.next_match_index()
        } else {
            self.prev_match_index()
        };
        self.scroll_handle
            .scroll_to_item(self.selected_item, ScrollStrategy::Top);
        cx.notify();
    }

    fn select_next(&mut self, cx: &mut Context<Editor>) {
        if self.visible_rows.is_empty() {
            return;
        }
        self.selected_item = if self.scroll_handle.y_flipped() {
            self.prev_match_index()
        } else {
            self.next_match_index()
        };
        self.scroll_handle
            .scroll_to_item(self.selected_item, ScrollStrategy::Top);
        cx.notify();
    }

    fn prev_match_index(&self) -> usize {
        let len = self.visible_rows.len();
        if len == 0 {
            return 0;
        }
        for step in 1..=len {
            let ix = (self.selected_item + len - step) % len;
            if self.is_row_selectable(ix) {
                return ix;
            }
        }
        self.selected_item
    }

    fn next_match_index(&self) -> usize {
        let len = self.visible_rows.len();
        if len == 0 {
            return 0;
        }
        for step in 1..=len {
            let ix = (self.selected_item + step) % len;
            if self.is_row_selectable(ix) {
                return ix;
            }
        }
        self.selected_item
    }

    pub fn visible(&self) -> bool {
        !self.actions.is_empty()
    }

    fn origin(&self) -> ContextMenuOrigin {
        match &self.deployed_from {
            Some(CodeActionSource::Indicator(row)) | Some(CodeActionSource::RunMenu(row)) => {
                ContextMenuOrigin::GutterIndicator(*row)
            }
            Some(CodeActionSource::QuickActionBar) => ContextMenuOrigin::QuickActionBar,
            None => ContextMenuOrigin::Cursor,
        }
    }

    // The gutter run icon lists only run and debug choices, so its popup is a plain menu rather
    // than the code actions popup.
    fn is_run_menu(&self) -> bool {
        matches!(self.deployed_from, Some(CodeActionSource::RunMenu(_)))
    }

    fn row_label(action: &CodeActionsItem, is_run_menu: bool) -> String {
        match action {
            CodeActionsItem::Task(..) if is_run_menu => format!("Run '{}'", action.menu_label()),
            CodeActionsItem::DebugScenario(scenario) if is_run_menu => {
                format!("Debug '{}'", scenario.label)
            }
            _ => action.menu_label(),
        }
    }

    fn header_bulb_color(&self) -> Color {
        if self.has_error_diagnostic {
            Color::Error
        } else {
            Color::Warning
        }
    }

    fn render(
        &self,
        _style: &EditorStyle,
        max_height_in_lines: u32,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let actions = self.actions.clone();
        let visible_rows = self.visible_rows.clone();
        let selected_item = self.selected_item;
        let has_error_diagnostic = self.has_error_diagnostic;
        let is_quick_action_bar = matches!(self.origin(), ContextMenuOrigin::QuickActionBar);
        let filter_query = self.filter_query.clone();
        let is_run_menu = self.is_run_menu();
        let show_header = !is_run_menu || !filter_query.is_empty();

        let header = h_flex()
            .debug_selector(|| "code-actions-header".into())
            .h(px(28.))
            .px(px(10.))
            .gap_2()
            .border_b_1()
            .border_color(colors.border_variant)
            .when(!is_run_menu, |this| {
                this.child(
                    Icon::new(IconName::Lightbulb)
                        .size(IconSize::Small)
                        .color(self.header_bulb_color()),
                )
                .child(
                    Label::new("Context Actions")
                        .size(LabelSize::Small)
                        .weight(FontWeight::SEMIBOLD)
                        .color(Color::Default),
                )
            })
            .when(!filter_query.is_empty(), |this| {
                this.child(
                    div()
                        .ml_auto()
                        .px_1p5()
                        .rounded_sm()
                        .bg(colors.element_selected)
                        .text_size(rems(0.75))
                        .text_color(colors.text_accent)
                        .child(filter_query),
                )
            });

        let widest_item = self
            .visible_rows
            .iter()
            .enumerate()
            .filter_map(|(row_ix, row)| match row {
                CodeActionsMenuRow::Item { item_ix, .. } => {
                    self.actions.get(*item_ix).map(|action| {
                        let label = Self::row_label(&action, is_run_menu);
                        (row_ix, label.chars().count())
                    })
                }
                CodeActionsMenuRow::Divider => None,
            })
            .max_by_key(|(_, len)| *len)
            .map(|(row_ix, _)| row_ix);

        let body: AnyElement = if self.visible_rows.is_empty() {
            div()
                .min_w(CODE_ACTION_MENU_MIN_WIDTH)
                .max_w(CODE_ACTION_MENU_MAX_WIDTH)
                .px_3()
                .py_2()
                .text_ui(cx)
                .text_color(colors.text_muted)
                .child("No matching actions")
                .into_any_element()
        } else {
            uniform_list(
                "code_actions_menu",
                self.visible_rows.len(),
                cx.processor(move |_this, range: Range<usize>, _, cx| {
                    let colors = cx.theme().colors();
                    visible_rows
                        .iter()
                        .skip(range.start)
                        .take(range.end - range.start)
                        .enumerate()
                        .map(|(ix, row)| {
                            let row_ix = range.start + ix;
                            match row {
                                CodeActionsMenuRow::Divider => div()
                                    .w_full()
                                    .px_2()
                                    .py(px(3.))
                                    .child(Divider::horizontal())
                                    .into_any_element(),
                                CodeActionsMenuRow::Item {
                                    item_ix,
                                    group,
                                    preferred,
                                    disabled_reason,
                                    has_options,
                                } => {
                                    let Some(action) = actions.get(*item_ix) else {
                                        return div().into_any_element();
                                    };
                                    let selected = row_ix == selected_item;
                                    let disabled = disabled_reason.is_some();
                                    let (icon_name, icon_color) = match group {
                                        CodeActionGroup::QuickFix => (
                                            IconName::Lightbulb,
                                            if has_error_diagnostic {
                                                Color::Error
                                            } else {
                                                Color::Warning
                                            },
                                        ),
                                        CodeActionGroup::Refactor => (
                                            IconName::ToolHammer,
                                            if selected {
                                                Color::Accent
                                            } else {
                                                Color::Muted
                                            },
                                        ),
                                        CodeActionGroup::Intention => {
                                            (IconName::Lightbulb, Color::Warning)
                                        }
                                        CodeActionGroup::Task => {
                                            let color = if is_run_menu {
                                                Color::Success
                                            } else {
                                                Color::Muted
                                            };
                                            match action {
                                                CodeActionsItem::DebugScenario(_) => {
                                                    (IconName::Debug, color)
                                                }
                                                CodeActionsItem::Executor(ref action) => {
                                                    (action.executor.icon, color)
                                                }
                                                _ => (IconName::PlayFilled, color),
                                            }
                                        }
                                        CodeActionGroup::Disabled => {
                                            (IconName::Lightbulb, Color::Disabled)
                                        }
                                    };

                                    let item_ix = *item_ix;
                                    ListItem::new(row_ix)
                                        .inset(true)
                                        .toggle_state(selected && !disabled)
                                        .disabled(disabled)
                                        .overflow_x()
                                        .when_some(disabled_reason.clone(), |this, reason| {
                                            this.tooltip(Tooltip::text(reason))
                                        })
                                        .child(
                                            h_flex()
                                                .min_w(CODE_ACTION_MENU_MIN_WIDTH)
                                                .max_w(CODE_ACTION_MENU_MAX_WIDTH)
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Icon::new(icon_name)
                                                        .size(IconSize::Small)
                                                        .color(icon_color),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .text_ellipsis()
                                                        .when(is_quick_action_bar, |this| {
                                                            this.text_ui(cx)
                                                        })
                                                        .when(*preferred, |this| {
                                                            this.font_weight(FontWeight::SEMIBOLD)
                                                        })
                                                        .when(disabled, |this| {
                                                            this.text_color(colors.text_disabled)
                                                        })
                                                        .when(!disabled && selected, |this| {
                                                            this.text_color(colors.text_accent)
                                                        })
                                                        .child(Self::row_label(
                                                            &action,
                                                            is_run_menu,
                                                        )),
                                                )
                                                .when(*has_options, |this| {
                                                    this.child(
                                                        Icon::new(IconName::ChevronRight)
                                                            .size(IconSize::XSmall)
                                                            .color(Color::Muted),
                                                    )
                                                }),
                                        )
                                        .on_click(cx.listener(move |editor, _, window, cx| {
                                            cx.stop_propagation();
                                            if disabled {
                                                return;
                                            }
                                            if let Some(task) = editor.confirm_code_action(
                                                &ConfirmCodeAction {
                                                    item_ix: Some(item_ix),
                                                },
                                                window,
                                                cx,
                                            ) {
                                                task.detach_and_log_err(cx)
                                            }
                                        }))
                                        .into_any_element()
                                }
                            }
                        })
                        .collect()
                }),
            )
            .occlude()
            .max_h(max_height_in_lines as f32 * window.line_height())
            .track_scroll(&self.scroll_handle)
            .with_width_from_item(widest_item)
            .with_sizing_behavior(ListSizingBehavior::Infer)
            .into_any_element()
        };

        let footer_hint = if cfg!(target_os = "macos") {
            "⌥↩ Context actions · ↵ Apply · Esc Cancel"
        } else {
            "Alt+Enter Context actions · Enter Apply · Esc Cancel"
        };
        let footer = h_flex()
            .debug_selector(|| "code-actions-footer".into())
            .h(px(24.))
            .px(px(10.))
            .gap_2()
            .border_t_1()
            .border_color(colors.border_variant)
            .bg(colors.elevated_surface_background)
            .text_size(rems(0.75))
            .text_color(colors.text_muted)
            .child(footer_hint);

        Popover::new()
            .child(
                v_flex()
                    .occlude()
                    .when(show_header, |this| this.child(header))
                    .child(div().py_1().child(body))
                    .when(!is_run_menu, |this| this.child(footer)),
            )
            .into_any_element()
    }

    fn render_aside(
        &mut self,
        max_size: Size<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Editor>,
    ) -> Option<AnyElement> {
        let item_ix = self.selected_action_index()?;
        let action = self.actions.get(item_ix)?;

        let label = Self::row_label(&action, self.is_run_menu());
        let text_system = window.text_system();
        let mut line_wrapper = text_system.line_wrapper(
            window.text_style().font(),
            window.text_style().font_size.to_pixels(window.rem_size()),
        );
        let is_truncated = line_wrapper.truncation_range(
            &label,
            CODE_ACTION_MENU_MAX_WIDTH,
            "…",
            gpui::TruncateFrom::End,
        );

        if is_truncated.is_none() {
            return None;
        }

        Some(
            Popover::new()
                .child(
                    div()
                        .child(label)
                        .id("code_actions_menu_extended")
                        .px(MENU_ASIDE_X_PADDING / 2.)
                        .max_w(max_size.width)
                        .max_h(max_size.height)
                        .occlude(),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn test_run_menu_offers_executors_for_the_first_task(cx: &mut App) {
        for id in ["coverage", "profiler"] {
            workspace::tasks::register_run_executor(
                RunExecutor {
                    id,
                    icon: IconName::PlayFilled,
                    label: |label| format!("Run '{label}' with Coverage"),
                    supports: if id == "coverage" {
                        |task| task.command.as_deref() == Some("go")
                    } else {
                        |_| false
                    },
                    run: |_, _, _, _, _| {},
                },
                cx,
            );
        }
        let task = |label: &str| {
            let task = task::TaskTemplate {
                label: label.to_string(),
                command: "go".to_string(),
                ..Default::default()
            }
            .resolve_task("test", &TaskContext::default())
            .expect("template resolves");
            (TaskSourceKind::UserInput, task)
        };
        for unavailable in [None, Some("Not trusted".to_string())] {
            let contents = CodeActionContents::new(
                Some(ResolvedTasks {
                    templates: [task("first"), task("second")].into_iter().collect(),
                    position: Anchor::Min,
                }),
                None,
                vec![DebugScenario {
                    adapter: "Delve".into(),
                    label: "first".into(),
                    build: None,
                    config: Default::default(),
                    tcp_connection: None,
                    launched_task: None,
                }],
                TaskContext::default(),
            )
            .with_executors(unavailable.clone(), cx);
            let labels = contents
                .iter()
                .map(|item| CodeActionsMenu::row_label(&item, true))
                .collect::<Vec<_>>();
            assert_eq!(
                labels,
                [
                    "Run 'first'",
                    "Run 'second'",
                    "Debug 'first'",
                    "Run 'first' with Coverage"
                ]
            );
            let item = contents.get(3).expect("the executor");
            assert_eq!(item.label(), "Run 'first' with Coverage");
            assert_eq!(code_action_item_meta(&item).2, unavailable);
            assert!(contents.get(4).is_none());
        }
    }

    #[gpui::test]
    async fn test_run_menu_has_no_context_actions_heading(cx: &mut gpui::TestAppContext) {
        use language::Point;

        crate::editor_tests::init_test(cx, |_| {});
        let mut cx = crate::test::editor_test_context::EditorTestContext::new(cx).await;
        cx.set_state("ˇfn main() {}");

        let resolved_task = task::TaskTemplate {
            label: "go test".to_string(),
            command: "go".to_string(),
            ..Default::default()
        }
        .resolve_task("test", &TaskContext::default())
        .expect("template resolves");
        let scenario = DebugScenario {
            adapter: "Delve".into(),
            label: "go test".into(),
            build: None,
            config: Default::default(),
            tcp_connection: None,
            launched_task: None,
        };
        assert_eq!(
            CodeActionsMenu::row_label(&CodeActionsItem::DebugScenario(scenario.clone()), true),
            "Debug 'go test'"
        );
        assert_eq!(
            CodeActionsMenu::row_label(
                &CodeActionsItem::Task(TaskSourceKind::UserInput, resolved_task.clone()),
                true
            ),
            "Run 'go test'"
        );

        for (deployed_from, has_heading) in [
            (CodeActionSource::RunMenu(DisplayRow(0)), false),
            (CodeActionSource::Indicator(DisplayRow(0)), true),
        ] {
            cx.update_editor(|editor, _, cx| {
                let buffer = editor
                    .buffer()
                    .read(cx)
                    .as_singleton()
                    .expect("singleton buffer");
                let position = editor
                    .buffer()
                    .read(cx)
                    .snapshot(cx)
                    .anchor_before(Point::zero());
                let tasks = ResolvedTasks {
                    templates: [(TaskSourceKind::UserInput, resolved_task.clone())]
                        .into_iter()
                        .collect(),
                    position,
                };
                *editor.context_menu.borrow_mut() =
                    Some(CodeContextMenu::CodeActions(CodeActionsMenu::new(
                        buffer,
                        CodeActionContents::new(
                            Some(tasks),
                            None,
                            vec![scenario.clone()],
                            TaskContext::default(),
                        ),
                        Some(deployed_from.clone()),
                        false,
                    )));
                cx.notify();
            });
            cx.run_until_parked();

            assert_eq!(
                cx.debug_bounds("code-actions-header").is_some(),
                has_heading,
                "{deployed_from:?}"
            );
            assert_eq!(
                cx.debug_bounds("code-actions-footer").is_some(),
                has_heading,
                "{deployed_from:?}"
            );
        }
    }

    fn bold() -> HighlightStyle {
        FontWeight::BOLD.into()
    }

    fn colored() -> HighlightStyle {
        HighlightStyle {
            color: Some(gpui::red()),
            fade_out: Some(0.5),
            ..Default::default()
        }
    }

    #[test]
    fn test_split_completion_label_keeps_prefix_before_filter_range() {
        let ((main_text, main_highlights), (suffix_text, suffix_highlights)) =
            split_completion_label("&some_str: String", &(1..9), &[(11..17, colored())]);

        assert_eq!(main_text, "&some_str");
        assert_eq!(suffix_text, ": String");
        assert_eq!(main_highlights, vec![]);
        assert_eq!(suffix_highlights, vec![(2..8, colored())]);
    }

    #[test]
    fn test_split_completion_label_unfades_uncolored_suffix() {
        let faded = HighlightStyle {
            fade_out: Some(0.35),
            ..Default::default()
        };
        let (_, (_, suffix_highlights)) =
            split_completion_label("item detail", &(0..4), &[(4..11, faded)]);

        assert_eq!(suffix_highlights, vec![(0..7, HighlightStyle::default())]);
    }

    #[test]
    fn test_split_completion_label_splits_boundary_spanning_highlight() {
        let ((main_text, main_highlights), (suffix_text, suffix_highlights)) =
            split_completion_label(
                "await.as_deref_mut(&mut self)",
                &(6..18),
                &[(0..29, bold())],
            );

        assert_eq!(main_text, "await.as_deref_mut");
        assert_eq!(suffix_text, "(&mut self)");
        assert_eq!(main_highlights, vec![(0..18, bold())]);
        assert_eq!(suffix_highlights, vec![(0..11, bold())]);
    }

    fn test_lsp_completion(
        label: &str,
        kind: CompletionItemKind,
        detail: Option<&str>,
        label_description: Option<&str>,
        code_label_text: &str,
        filter_end: usize,
    ) -> Completion {
        Completion {
            replace_range: text::Anchor::min_max_range_for_buffer(text::BufferId::new(1).unwrap()),
            new_text: label.to_string(),
            label: CodeLabel::new(code_label_text.to_string(), 0..filter_end, vec![]),
            match_start: None,
            snippet_deduplication_key: None,
            icon_path: None,
            icon_color: None,
            documentation: None,
            confirm: None,
            insert_text_mode: None,
            source: CompletionSource::Lsp {
                insert_range: None,
                server_id: lsp::LanguageServerId(0),
                lsp_completion: Box::new(lsp::CompletionItem {
                    label: label.to_string(),
                    kind: Some(kind),
                    detail: detail.map(str::to_string),
                    label_details: label_description.map(|description| {
                        lsp::CompletionItemLabelDetails {
                            detail: None,
                            description: Some(description.to_string()),
                        }
                    }),
                    ..Default::default()
                }),
                lsp_defaults: None,
                resolved: false,
            },
            group: None,
        }
    }

    #[test]
    fn test_completion_detail_text_preserves_unimported_go_detail() {
        let func_item = test_lsp_completion(
            "After",
            CompletionItemKind::FUNCTION,
            Some("func (from \"time\")"),
            None,
            "After (from \"time\")",
            5,
        );
        assert_eq!(
            completion_detail_text(&func_item, " (from \"time\")"),
            Some("func (from \"time\")".to_string())
        );

        let const_item = test_lsp_completion(
            "ANSIC",
            CompletionItemKind::CONSTANT,
            Some("const (from \"time\")"),
            None,
            "ANSIC const (from \"time\")",
            5,
        );
        assert_eq!(
            completion_detail_text(&const_item, " const (from \"time\")"),
            Some("const (from \"time\")".to_string())
        );

        let desc_item = test_lsp_completion(
            "Duration",
            CompletionItemKind::CLASS,
            None,
            Some("time"),
            "Duration",
            8,
        );
        assert_eq!(
            completion_detail_text(&desc_item, ""),
            Some("time".to_string())
        );

        let imported_item = test_lsp_completion(
            "After",
            CompletionItemKind::FUNCTION,
            Some("func(d time.Duration) <-chan time.Time"),
            None,
            "After(d time.Duration) <-chan time.Time",
            5,
        );
        assert_eq!(
            completion_detail_text(&imported_item, "(d time.Duration) <-chan time.Time"),
            Some("(d time.Duration) <-chan time.Time".to_string())
        );
    }

    #[test]
    fn test_sort_entries_alphabetically() {
        let completions = vec![
            test_lsp_completion(
                "Duration",
                CompletionItemKind::CLASS,
                None,
                None,
                "Duration",
                8,
            ),
            test_lsp_completion(
                "after",
                CompletionItemKind::FUNCTION,
                None,
                None,
                "after",
                5,
            ),
            test_lsp_completion(
                "ANSIC",
                CompletionItemKind::CONSTANT,
                None,
                None,
                "ANSIC",
                5,
            ),
        ];
        let entries = vec![
            CompletionMenuEntry::Match(StringMatch {
                candidate_id: 0,
                score: 1.0,
                positions: vec![],
                string: "Duration".to_string(),
            }),
            CompletionMenuEntry::Divider,
            CompletionMenuEntry::Match(StringMatch {
                candidate_id: 1,
                score: 0.9,
                positions: vec![],
                string: "after".to_string(),
            }),
            CompletionMenuEntry::Match(StringMatch {
                candidate_id: 2,
                score: 0.8,
                positions: vec![],
                string: "ANSIC".to_string(),
            }),
        ];
        let sorted = sort_entries_alphabetically(&entries, &completions);
        let labels: Vec<&str> = sorted
            .iter()
            .filter_map(|entry| entry.as_match().map(|mat| mat.string.as_str()))
            .collect();
        assert_eq!(labels, vec!["after", "ANSIC", "Duration"]);
    }

    #[test]
    fn test_completion_kind_icon_paths_exist() {
        let asset_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let kinds = [
            CompletionItemKind::CONSTANT,
            CompletionItemKind::VALUE,
            CompletionItemKind::UNIT,
            CompletionItemKind::ENUM_MEMBER,
            CompletionItemKind::FUNCTION,
            CompletionItemKind::METHOD,
            CompletionItemKind::CONSTRUCTOR,
            CompletionItemKind::FIELD,
            CompletionItemKind::EVENT,
            CompletionItemKind::PROPERTY,
            CompletionItemKind::VARIABLE,
            CompletionItemKind::REFERENCE,
            CompletionItemKind::CLASS,
            CompletionItemKind::INTERFACE,
            CompletionItemKind::ENUM,
            CompletionItemKind::STRUCT,
            CompletionItemKind::TYPE_PARAMETER,
            CompletionItemKind::MODULE,
            CompletionItemKind::FOLDER,
            CompletionItemKind::SNIPPET,
        ];
        for kind in kinds {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let path = completion_kind_icon_path(kind, appearance)
                    .expect("expected icon path for completion kind");
                assert!(
                    asset_root.join(path).exists(),
                    "missing symbol icon asset: {path}"
                );
            }
        }
    }

    #[test]
    fn test_compact_keystrokes_label() {
        let enter = [KeybindingKeystroke::from_keystroke(
            gpui::Keystroke::parse("enter").unwrap(),
        )];
        let tab = [KeybindingKeystroke::from_keystroke(
            gpui::Keystroke::parse("tab").unwrap(),
        )];
        let shift_enter = [KeybindingKeystroke::from_keystroke(
            gpui::Keystroke::parse("shift-enter").unwrap(),
        )];
        assert_eq!(compact_keystrokes_label(&enter), "↵");
        assert_eq!(compact_keystrokes_label(&tab), "⇥");
        if cfg!(target_os = "macos") {
            assert_eq!(compact_keystrokes_label(&shift_enter), "⇧↵");
        } else {
            assert_eq!(compact_keystrokes_label(&shift_enter), "Shift+↵");
        }
    }

    struct DummyCodeActionProvider;

    impl CodeActionProvider for DummyCodeActionProvider {
        fn id(&self) -> Arc<str> {
            "dummy".into()
        }

        fn code_actions(
            &self,
            _: &Entity<Buffer>,
            _: Range<text::Anchor>,
            _: &mut Window,
            _: &mut App,
        ) -> Task<anyhow::Result<Vec<CodeAction>>> {
            Task::ready(Ok(Vec::new()))
        }

        fn apply_code_action(
            &self,
            _: Entity<Buffer>,
            _: CodeAction,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Task<anyhow::Result<project::ProjectTransaction>> {
            Task::ready(Ok(project::ProjectTransaction::default()))
        }
    }

    fn test_code_action(
        title: &str,
        kind: Option<lsp::CodeActionKind>,
        is_preferred: bool,
        disabled: Option<&str>,
    ) -> AvailableCodeAction {
        AvailableCodeAction {
            action: CodeAction {
                server_id: lsp::LanguageServerId(0),
                range: text::Anchor::min_max_range_for_buffer(text::BufferId::new(1).unwrap()),
                lsp_action: project::LspAction::Action(Box::new(lsp::CodeAction {
                    title: title.to_string(),
                    kind,
                    is_preferred: is_preferred.then_some(true),
                    disabled: disabled.map(|reason| lsp::CodeActionDisabled {
                        reason: reason.to_string(),
                    }),
                    ..Default::default()
                })),
                resolved: true,
            },
            provider: Rc::new(DummyCodeActionProvider),
        }
    }

    #[test]
    fn test_code_action_menu_grouping_and_ordering() {
        let contents = CodeActionContents::new(
            None,
            Some(Rc::from([
                test_code_action(
                    "Extract variable",
                    Some(lsp::CodeActionKind::REFACTOR_EXTRACT),
                    false,
                    None,
                ),
                test_code_action(
                    "Fix import",
                    Some(lsp::CodeActionKind::QUICKFIX),
                    false,
                    None,
                ),
                test_code_action(
                    "Unavailable refactor",
                    Some(lsp::CodeActionKind::REFACTOR_INLINE),
                    false,
                    Some("Cannot inline"),
                ),
                test_code_action(
                    "Preferred quick fix",
                    Some(lsp::CodeActionKind::new("quickfix.rust")),
                    true,
                    None,
                ),
                test_code_action("Convert to match", None, false, None),
            ])),
            Vec::new(),
            TaskContext::default(),
        );

        let rows = build_code_action_menu_rows(&contents, "");
        let summary: Vec<Option<(usize, CodeActionGroup, bool, bool)>> = rows
            .iter()
            .map(|row| match row {
                CodeActionsMenuRow::Item {
                    item_ix,
                    group,
                    preferred,
                    disabled_reason,
                    ..
                } => Some((*item_ix, *group, *preferred, disabled_reason.is_some())),
                CodeActionsMenuRow::Divider => None,
            })
            .collect();

        assert_eq!(
            summary,
            vec![
                Some((3, CodeActionGroup::QuickFix, true, false)),
                Some((1, CodeActionGroup::QuickFix, false, false)),
                None,
                Some((0, CodeActionGroup::Refactor, false, false)),
                Some((4, CodeActionGroup::Intention, false, false)),
                None,
                Some((2, CodeActionGroup::Disabled, false, true)),
            ]
        );
    }

    #[test]
    fn test_code_action_menu_filtering() {
        let contents = CodeActionContents::new(
            None,
            Some(Rc::from([
                test_code_action(
                    "Import std::fmt::Display",
                    Some(lsp::CodeActionKind::QUICKFIX),
                    true,
                    None,
                ),
                test_code_action(
                    "Extract function",
                    Some(lsp::CodeActionKind::REFACTOR_EXTRACT),
                    false,
                    None,
                ),
                test_code_action(
                    "Inline variable",
                    Some(lsp::CodeActionKind::REFACTOR_INLINE),
                    false,
                    None,
                ),
            ])),
            Vec::new(),
            TaskContext::default(),
        );

        let rows = build_code_action_menu_rows(&contents, "extfn");
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            rows[0],
            CodeActionsMenuRow::Item {
                item_ix: 1,
                group: CodeActionGroup::Refactor,
                ..
            }
        ));

        let empty = build_code_action_menu_rows(&contents, "zzzz");
        assert!(empty.is_empty());
    }
}
