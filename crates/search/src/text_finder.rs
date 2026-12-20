use std::{ops::Range, sync::atomic::Ordering};

use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use editor::Editor;
use gpui::{
    App, AppContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Subscription, Task, TaskExt as _, WeakEntity, actions,
};
use language::Buffer;
use picker::Picker;

use project::ProjectPath;
use settings::SeedQuerySetting;
use text::Anchor;
use ui::Window;
use workspace::{DismissDecision, ItemHandle, ModalView, Workspace, WorkspaceDb, WorkspaceId};

mod delegate;
mod render;
use delegate::{Delegate, matches_to_multibuffer};
use util::ResultExt as _;

use crate::{
    ProjectSearchView, SearchOptions, project_search::QuerySeed,
    text_finder::delegate::PopulateProjectSearch,
};

actions!(
    text_finder,
    [
        ToProjectSearch,
        /// Selects the In Project search scope.
        ScopeInProject,
        /// Selects the Module search scope.
        ScopeModule,
        /// Selects the Directory search scope.
        ScopeDirectory,
        /// Selects the named Scope search tab.
        ScopeNamed,
        /// Moves focus to the next Find in Files field.
        FocusNextField,
        /// Moves focus to the previous Find in Files field.
        FocusPreviousField,
        /// Inserts a newline into the Find in Files query.
        InsertNewline,
    ]
);

pub struct TextFinder {
    picker: Entity<Picker<Delegate>>,
    workspace_id: Option<WorkspaceId>,
    _subscription: Subscription,
    _mask_subscription: Subscription,
    _directory_subscription: Subscription,
}

/// Persists the query and active filters of the just-closed Text Finder in the per-project
/// database, keyed by workspace so the search is restored only for the project it was run in
/// (mirrors JetBrains' per-project find history). The row is removed automatically when its
/// workspace is deleted, via the `ON DELETE CASCADE` foreign key. Workspaces without a database
/// id (not yet persisted) don't participate.
pub struct TextFinderDb(ThreadSafeConnection);

impl Domain for TextFinderDb {
    const NAME: &str = stringify!(TextFinderDb);

    const MIGRATIONS: &[&str] = &[
        sql!(
            CREATE TABLE text_finder_queries (
                workspace_id INTEGER PRIMARY KEY,
                query TEXT NOT NULL,
                search_options INTEGER NOT NULL DEFAULT 0,
                FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                ON DELETE CASCADE
            ) STRICT;
        ),
        r#"
            ALTER TABLE text_finder_queries ADD COLUMN scope_tab TEXT NOT NULL DEFAULT 'project';
            ALTER TABLE text_finder_queries ADD COLUMN named_scope TEXT NOT NULL DEFAULT 'projectFiles';
            ALTER TABLE text_finder_queries ADD COLUMN module_root TEXT NOT NULL DEFAULT '';
            ALTER TABLE text_finder_queries ADD COLUMN directory TEXT NOT NULL DEFAULT '';
            ALTER TABLE text_finder_queries ADD COLUMN directory_recursive INTEGER NOT NULL DEFAULT 1;
            ALTER TABLE text_finder_queries ADD COLUMN file_mask TEXT NOT NULL DEFAULT '';
            ALTER TABLE text_finder_queries ADD COLUMN file_mask_enabled INTEGER NOT NULL DEFAULT 0;
        "#,
    ];
}

db::static_connection!(TextFinderDb, [WorkspaceDb]);

impl TextFinderDb {
    query! {
        pub async fn set_last_search(workspace_id: WorkspaceId, query: String, search_options: i64) -> Result<()> {
            INSERT INTO text_finder_queries (workspace_id, query, search_options)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(workspace_id) DO UPDATE SET query = ?2, search_options = ?3
        }
    }

    query! {
        pub fn last_search(workspace_id: WorkspaceId) -> Result<Option<(String, i64)>> {
            SELECT query, search_options
            FROM text_finder_queries
            WHERE workspace_id = ?1
        }
    }

    query! {
        pub async fn set_last_scope(
            workspace_id: WorkspaceId,
            query: String,
            search_options: i64,
            scope_tab: String,
            named_scope: String,
            module_root: String,
            directory: String,
            directory_recursive: i64,
            file_mask: String,
            file_mask_enabled: i64
        ) -> Result<()> {
            INSERT INTO text_finder_queries (
                workspace_id, query, search_options, scope_tab, named_scope, module_root,
                directory, directory_recursive, file_mask, file_mask_enabled
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(workspace_id) DO UPDATE SET
                query = ?2,
                search_options = ?3,
                scope_tab = ?4,
                named_scope = ?5,
                module_root = ?6,
                directory = ?7,
                directory_recursive = ?8,
                file_mask = ?9,
                file_mask_enabled = ?10
        }
    }

    query! {
        pub fn last_scope(
            workspace_id: WorkspaceId
        ) -> Result<Option<(String, String, String, String, i64, String, i64)>> {
            SELECT scope_tab, named_scope, module_root, directory, directory_recursive, file_mask, file_mask_enabled
            FROM text_finder_queries
            WHERE workspace_id = ?1
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PersistedScope {
    pub scope_tab: String,
    pub named_scope: String,
    pub module_root: String,
    pub directory: String,
    pub directory_recursive: bool,
    pub file_mask: String,
    pub file_mask_enabled: bool,
}

/// A query to pre-populate the Text Finder with, plus the search filters to restore alongside
/// it. `options` carries the workspace's last-used filters when there are any persisted; it is
/// `None` only the first time the finder is used in a workspace, leaving the filters at their
/// setting-derived defaults.
pub(crate) struct SearchSeed {
    query: QuerySeed,
    options: Option<SearchOptions>,
}

fn store_last_search(
    workspace_id: Option<WorkspaceId>,
    query: String,
    options: SearchOptions,
    scope: PersistedScope,
    cx: &App,
) {
    let Some(workspace_id) = workspace_id else {
        return;
    };
    let db = TextFinderDb::global(cx);
    let search_options = options.bits() as i64;
    db::write_and_log(cx, move || async move {
        db.set_last_scope(
            workspace_id,
            query,
            search_options,
            scope.scope_tab,
            scope.named_scope,
            scope.module_root,
            scope.directory,
            i64::from(scope.directory_recursive),
            scope.file_mask,
            i64::from(scope.file_mask_enabled),
        )
        .await
    });
}

fn load_last_scope(workspace_id: Option<WorkspaceId>, cx: &App) -> Option<PersistedScope> {
    let (
        scope_tab,
        named_scope,
        module_root,
        directory,
        directory_recursive,
        file_mask,
        file_mask_enabled,
    ) = TextFinderDb::global(cx)
        .last_scope(workspace_id?)
        .log_err()
        .flatten()?;
    Some(PersistedScope {
        scope_tab,
        named_scope,
        module_root,
        directory,
        directory_recursive: directory_recursive != 0,
        file_mask,
        file_mask_enabled: file_mask_enabled != 0,
    })
}

fn load_last_search(workspace_id: Option<WorkspaceId>, cx: &App) -> Option<SearchSeed> {
    let (query, search_options) = TextFinderDb::global(cx)
        .last_search(workspace_id?)
        .log_err()
        .flatten()?;
    if query.is_empty() {
        return None;
    }
    Some(SearchSeed {
        query: QuerySeed::Query(query),
        options: Some(SearchOptions::from_bits_truncate(search_options as u8)),
    })
}

pub fn init(cx: &mut App) {
    cx.observe_new(TextFinder::register).detach();
}

impl TextFinder {
    fn register(
        workspace: &mut Workspace,
        _window: Option<&mut Window>,
        _: &mut Context<Workspace>,
    ) {
        pub use zed_actions::text_finder::Toggle;
        workspace.register_action(|workspace, _: &Toggle, window, cx| {
            let Some(text_picker) = workspace.active_modal::<Self>(cx) else {
                let seed_query = Self::seed_query(workspace, window, cx);
                Self::open(seed_query, window, cx).detach();
                return;
            };

            text_picker.update(cx, |text_picker, cx| {
                text_picker.picker.update(cx, |picker, cx| {
                    picker.cycle_selection(window, cx);
                });
            })
        });
    }

    pub fn open_from_project_search<T: 'static>(
        project_search_view: Entity<ProjectSearchView>,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Task<()> {
        let project_search_item_id = project_search_view.entity_id();
        cx.spawn_in(window, async move |_, cx| {
            let workspace =
                project_search_view.read_with(cx, |view, _| WeakEntity::clone(&view.workspace));
            let delegate = Delegate::new_from_project_search(project_search_view, cx).await;
            workspace
                .update_in(cx, |workspace, window, cx| {
                    remove_project_search_tab(project_search_item_id, workspace, window, cx);
                    let workspace_id = workspace.database_id();
                    workspace.toggle_modal(window, cx, |window, cx| {
                        Self::new(delegate, None, workspace_id, window, cx)
                    });
                })
                .ok();
        })
    }

    /// Transition this text finder into a project search tab, carrying over the
    /// current results (and any in-progress search stream) instead of re-running
    /// the search. Inverse of [`Self::open_from_project_search`].
    fn to_project_search(
        &mut self,
        _: &ToProjectSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = Entity::clone(&self.picker);
        let workspace = self.weak_workspace(cx);

        let connected_task = self.take_search_task(cx);
        let project_search_view = self.project_search_view(cx);
        let query = picker.read(cx).delegate.active_query.clone();
        let search_options = picker.read(cx).delegate.search_options;

        cx.spawn_in(window, async move |this, cx| {
            let search_stream = connected_task.unwrap_or(gpui::Task::ready(None)).await;
            let matches =
                picker.update(cx, |picker, _| std::mem::take(&mut picker.delegate.matches));

            project_search_view
                .update_in(cx, |view, window, cx| {
                    view.adopt_text_finder_state(search_options, query, window, cx);
                })
                .log_err();

            this.update(cx, |_, cx| cx.emit(DismissEvent)).log_err();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.add_item_to_active_pane(
                        Box::new(project_search_view.clone()),
                        None,
                        true, // focus item
                        window,
                        cx,
                    );
                })
                .log_err();

            if let PopulateProjectSearch::SupersededByNewSearch =
                matches_to_multibuffer(&project_search_view, &matches, cx).await
            {
                return;
            }

            if let Some(stream) = search_stream {
                project_search_view.update(cx, |view, cx| {
                    view.entity
                        .update(cx, |search, cx| search.hook_up_ongoing_search(stream, cx));
                });
            }
        })
        .detach();
    }

    fn split_left(
        &mut self,
        _: &workspace::pane::SplitLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_in_split(workspace::SplitDirection::Left, window, cx);
    }

    fn split_right(
        &mut self,
        _: &workspace::pane::SplitRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_in_split(workspace::SplitDirection::Right, window, cx);
    }

    fn split_up(
        &mut self,
        _: &workspace::pane::SplitUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_in_split(workspace::SplitDirection::Up, window, cx);
    }

    fn split_down(
        &mut self,
        _: &workspace::pane::SplitDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_in_split(workspace::SplitDirection::Down, window, cx);
    }

    fn open_in_split(
        &mut self,
        direction: workspace::SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.open_in_split(direction, window, cx);
        });
    }

    fn weak_workspace(&self, cx: &App) -> WeakEntity<Workspace> {
        let workspace = WeakEntity::clone(
            &self
                .picker
                .read(cx)
                .delegate
                .project_search_view
                .read(cx)
                .workspace,
        );
        workspace
    }

    fn take_search_task(
        &self,
        cx: &mut App,
    ) -> Option<Task<Option<project::SearchResults<project::search::SearchResult>>>> {
        self.picker
            .read(cx)
            .delegate
            .text_finder_turning_into_project_search
            .store(true, Ordering::Relaxed);
        self.picker
            .update(cx, |p, _| p.delegate.in_progress_search.take_connected())
    }

    /// Guess the query the user probably wants for pre-populating the search input.
    fn seed_query(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<SearchSeed> {
        let last_search = load_last_search(workspace.database_id(), cx);
        let options = last_search.as_ref().and_then(|seed| seed.options);

        let query = Self::active_item_query(workspace, window, cx)
            .or_else(|| last_search.map(|seed| seed.query))?;

        Some(SearchSeed { query, options })
    }

    /// The query to seed from the focused or active item, if any.
    ///
    /// The focused pane's item is consulted before the active center pane's, so invoking the
    /// finder from a dock (e.g. with a selection in the terminal) seeds from that item even when
    /// an editor with its own selection is active in the center — the selection the user made
    /// last is the one next to the focus. When the focused item has nothing to offer (say, a
    /// focused terminal without a selection), the center item is tried so an editor selection
    /// still seeds.
    fn active_item_query(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<QuerySeed> {
        let focused_item = workspace.focused_pane(window, cx).read(cx).active_item();
        let active_item = workspace
            .active_item(cx)
            .filter(|active| match &focused_item {
                Some(focused) => focused.item_id() != active.item_id(),
                None => true,
            });

        focused_item
            .into_iter()
            .chain(active_item)
            .find_map(|item| Self::item_query(workspace, item.as_ref(), window, cx))
    }

    /// The query to seed from one item, if any.
    ///
    /// Only an explicit selection seeds from the item; the bare word under the cursor is
    /// ignored. Confirming a match jumps to (and places the cursor on) it, so seeding from the
    /// cursor on reopen would clobber the search you were in the middle of, whereas a deliberate
    /// selection (e.g. a double-click) is a clear signal to search for that text.
    fn item_query(
        workspace: &mut Workspace,
        item: &dyn ItemHandle,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<QuerySeed> {
        if let Some(project_search) = item.downcast::<ProjectSearchView>() {
            let query = project_search.read(cx).search_query_text(cx);
            if !query.is_empty() {
                return Some(QuerySeed::Query(query));
            }
        }

        if let Some(query) = crate::project_search::buffer_search_query(workspace, item, cx) {
            return Some(QuerySeed::Query(query));
        }

        if let Some(searchable_item) = item.to_searchable_item_handle(cx) {
            let query =
                searchable_item.query_suggestion(Some(SeedQuerySetting::Selection), window, cx);
            if !query.is_empty() {
                return Some(QuerySeed::Text(query));
            }
        }

        None
    }

    pub(crate) fn open(
        seed_query: Option<SearchSeed>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |workspace, cx| {
            let Ok(delegate_task) = workspace.update_in(cx, |workspace, window, cx| {
                Delegate::new(workspace, window, cx)
            }) else {
                return;
            };

            let mut delegate = delegate_task.await;
            workspace
                .update_in(cx, |workspace, window, cx| {
                    delegate.active_directory = workspace
                        .active_item(cx)
                        .and_then(|item| item.project_path(cx))
                        .and_then(|project_path| {
                            Some(ProjectPath {
                                worktree_id: project_path.worktree_id,
                                path: project_path.path.parent()?.into(),
                            })
                        });
                    if let Some(directory) = delegate.active_directory.as_ref() {
                        let path_style = workspace.project().read(cx).path_style(cx);
                        delegate.directory_text = directory.path.display(path_style).into_owned();
                        delegate.selected_module = Some(directory.worktree_id);
                    }
                    let workspace_id = workspace.database_id();
                    workspace.toggle_modal(window, cx, |window, cx| {
                        Self::new(delegate, seed_query, workspace_id, window, cx)
                    });
                })
                .ok();
        })
    }

    fn new(
        delegate: Delegate,
        seed_query: Option<SearchSeed>,
        workspace_id: Option<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project = delegate.project(cx).clone();
        let include_editor = delegate
            .project_search_view
            .read(cx)
            .included_files_editor()
            .clone();
        delegate
            .project_search_view
            .update(cx, |view, _| view.set_filters_enabled(true));
        let languages = project.read(cx).languages().clone();
        let preview = picker_preview::editor_preview(project, window, cx);
        let query_editor = cx.new(|cx| Editor::single_line(window, cx));
        let directory_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Directory (relative to project root)", window, cx);
            editor
        });
        let erased_query_editor = query_editor.update(cx, |editor, cx| editor.erased(cx));
        let picker = cx.new(|cx| {
            Picker::list_with_preview_and_query_editor(
                delegate,
                preview,
                erased_query_editor,
                window,
                cx,
            )
            .with_default_preview_layout(picker::PreviewLayout::Below, window, cx)
            .with_preview_viewport_size(0.9, 0.7, 0.4)
        });
        let picker_weak = picker.downgrade();
        let picker_focus_handle = picker.focus_handle(cx);
        picker.update(cx, |picker, cx| {
            picker.delegate.focus_handle = picker_focus_handle.clone();
            picker.delegate.query_editor = Some(query_editor.clone());
            picker.delegate.directory_editor = Some(directory_editor.clone());
            picker.delegate.hook_up_any_ongoing_search(picker_weak, cx);
            if let Some(persisted) = load_last_scope(workspace_id, cx) {
                picker.delegate.restore_persisted_scope(&persisted, cx);
            }
            if picker.delegate.directory_text.is_empty() {
                picker.delegate.seed_directory_from_active_file(cx);
            }
            let directory_text = picker.delegate.directory_text.clone();
            directory_editor.update(cx, |editor, cx| {
                editor.set_text(directory_text, window, cx);
            });
            if let Some(persisted) = load_last_scope(workspace_id, cx)
                && !persisted.file_mask.is_empty()
            {
                include_editor.update(cx, |editor, cx| {
                    editor.set_text(persisted.file_mask, window, cx);
                });
            }
            if let Some(seed_query) = seed_query {
                // Restore filters before seeding the query so the initial search runs with them.
                if let Some(options) = seed_query.options {
                    picker.delegate.search_options = options;
                }
                let query = seed_query.query.into_query(picker.delegate.search_options);
                picker.set_query(&query, window, cx);
                if query.contains('\n') {
                    picker.delegate.query_multiline = true;
                    query_editor.update(cx, |editor, _| {
                        editor.set_mode(editor::EditorMode::AutoHeight {
                            min_lines: 1,
                            max_lines: Some(3),
                        });
                    });
                }
                picker.select_query(window, cx);
            }
        });
        cx.spawn({
            let picker = picker.downgrade();
            async move |_, cx| {
                use anyhow::Context as _;

                let regex_language = languages
                    .language_for_name("regex")
                    .await
                    .context("loading regex language")?;
                picker
                    .update(cx, |picker, cx| {
                        picker.delegate.regex_language = Some(regex_language);
                        picker.delegate.adjust_query_regex_language(cx);
                    })
                    .ok();
                anyhow::Ok(())
            }
        })
        .detach_and_log_err(cx);
        let subscription = cx.subscribe(&picker, |_, _, _: &DismissEvent, cx| {
            cx.emit(DismissEvent);
        });
        let mask_subscription = cx.subscribe_in(
            &include_editor,
            window,
            |this, include_editor, event: &editor::EditorEvent, window, cx| {
                if matches!(event, editor::EditorEvent::Edited { .. }) {
                    this.picker.update(cx, |picker, cx| {
                        if !picker.delegate.file_mask_enabled
                            && !include_editor.read(cx).text(cx).is_empty()
                        {
                            picker.delegate.file_mask_enabled = true;
                        }
                        picker.refresh(window, cx);
                    });
                }
            },
        );
        let directory_subscription = cx.subscribe_in(
            &directory_editor,
            window,
            |this, _, event: &editor::EditorEvent, window, cx| {
                if matches!(event, editor::EditorEvent::Edited { .. }) {
                    this.picker.update(cx, |picker, cx| {
                        picker.delegate.sync_directory_from_editor(cx);
                        picker.refresh(window, cx);
                    });
                }
            },
        );

        Self {
            picker,
            workspace_id,
            _subscription: subscription,
            _mask_subscription: mask_subscription,
            _directory_subscription: directory_subscription,
        }
    }

    fn project_search_view(&self, cx: &mut App) -> Entity<ProjectSearchView> {
        Entity::clone(&self.picker.read(cx).delegate.project_search_view)
    }

    fn scope_in_project(
        &mut self,
        _: &ScopeInProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope_tab(delegate::FindScopeTab::InProject, window, cx);
    }

    fn scope_module(&mut self, _: &ScopeModule, window: &mut Window, cx: &mut Context<Self>) {
        self.set_scope_tab(delegate::FindScopeTab::Module, window, cx);
    }

    fn scope_directory(
        &mut self,
        _: &ScopeDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope_tab(delegate::FindScopeTab::Directory, window, cx);
    }

    fn scope_named(&mut self, _: &ScopeNamed, window: &mut Window, cx: &mut Context<Self>) {
        self.set_scope_tab(delegate::FindScopeTab::Scope, window, cx);
    }

    fn set_scope_tab(
        &mut self,
        scope: delegate::FindScopeTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.set_scope_tab(scope, window, cx);
            picker.refresh(window, cx);
        });
    }

    fn focus_next_field(
        &mut self,
        _: &FocusNextField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.focus_field(false, window, cx);
        });
    }

    fn focus_previous_field(
        &mut self,
        _: &FocusPreviousField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.focus_field(true, window, cx);
        });
    }

    fn insert_newline(&mut self, _: &InsertNewline, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.update(cx, |picker, cx| {
            picker.delegate.insert_newline(window, cx);
            picker.refresh(window, cx);
        });
    }
}

fn remove_project_search_tab(
    project_search_item_id: gpui::EntityId,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<'_, Workspace>,
) {
    if let Some(pane) = workspace.pane_for_item_id(project_search_item_id) {
        pane.update(cx, |pane, cx| {
            pane.remove_item(project_search_item_id, false, false, window, cx);
        });
    }
}

impl ModalView for TextFinder {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        let picker = self.picker.read(cx);
        let query = picker.query(cx);
        let options = picker.delegate.search_options;
        let scope = picker.delegate.persisted_scope(cx);
        store_last_search(self.workspace_id, query, options, scope, cx);
        DismissDecision::Dismiss(true)
    }
}

impl EventEmitter<DismissEvent> for TextFinder {}

impl Focusable for TextFinder {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.read(cx).focus_handle(cx)
    }
}

#[derive(Clone)]
pub struct SearchMatch {
    pub path: ProjectPath,
    pub buffer: Entity<Buffer>,
    pub anchor_range: Range<Anchor>,
    pub range: Range<usize>,
    pub match_start_byte_column: u32,
    pub line_number: u32,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;
    use workspace::MultiWorkspace;

    use super::delegate::toggle_search_option;
    use super::*;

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

    /// Dismissal can be initiated from inside a workspace update: workspace-level
    /// action handlers (e.g. buffer search's `SearchActionsRegistrar`) call
    /// `Workspace::hide_modal` while the workspace entity is leased, which runs
    /// `on_before_dismiss` synchronously under that lease. Reading the workspace
    /// entity there panics with "cannot read workspace::Workspace while it is
    /// already being updated", so this test dismisses the finder the same way.
    #[gpui::test]
    async fn test_dismiss_from_within_workspace_update(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/dir"), json!({"one.rs": "const ONE: usize = 1;"}))
            .await;
        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        let seed_query = SearchSeed {
            query: QuerySeed::Query("ONE".to_string()),
            options: None,
        };
        workspace
            .update_in(cx, |_, window, cx| {
                TextFinder::open(Some(seed_query), window, cx)
            })
            .await;

        workspace.update(cx, |workspace, cx| {
            assert!(workspace.active_modal::<TextFinder>(cx).is_some());
        });

        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.hide_modal(window, cx));
        });

        workspace.update(cx, |workspace, cx| {
            assert!(workspace.active_modal::<TextFinder>(cx).is_none());
        });
    }

    #[gpui::test]
    async fn test_clearing_query_does_not_restore_previous_query(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/dir"), json!({"one.rs": "const ONE: usize = 1;"}))
            .await;
        let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        workspace.update(cx, |workspace, _cx| {
            workspace.set_random_database_id();
        });
        let persistence_task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.flush_serialization(window, cx)
        });
        persistence_task.await;

        let initial_query = "unique_search_query";
        let seed_query = SearchSeed {
            query: QuerySeed::Query(initial_query.to_string()),
            options: None,
        };
        workspace
            .update_in(cx, |_, window, cx| {
                TextFinder::open(Some(seed_query), window, cx)
            })
            .await;
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.hide_modal(window, cx));
        });
        cx.run_until_parked();

        let seed_query = workspace.update_in(cx, |workspace, window, cx| {
            TextFinder::seed_query(workspace, window, cx)
        });
        assert!(matches!(
            seed_query.as_ref().map(|seed| &seed.query),
            Some(QuerySeed::Query(query)) if query == initial_query
        ));
        workspace
            .update_in(cx, |_, window, cx| TextFinder::open(seed_query, window, cx))
            .await;

        let picker = workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<TextFinder>(cx)
                .expect("Text Finder should be open")
                .read(cx)
                .picker
                .clone()
        });
        picker.update_in(cx, |picker, window, cx| {
            picker.set_query("", window, cx);
        });
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.hide_modal(window, cx));
        });
        cx.run_until_parked();

        let seed_query = workspace.update_in(cx, |workspace, window, cx| {
            TextFinder::seed_query(workspace, window, cx)
        });
        assert!(seed_query.is_none());
    }

    #[gpui::test]
    async fn test_selection_seed_escaped_and_highlighted_in_regex_mode(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/dir"), json!({"one.rs": "const ONE: usize = 1;"}))
            .await;
        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(Arc::new(language::Language::new(
            language::LanguageConfig {
                name: "regex".into(),
                ..Default::default()
            },
            None,
        )));

        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        let seed_query = workspace.update_in(cx, |workspace, window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::multi_line(window, cx);
                editor.set_text("O.E(", window, cx);
                editor.select_all(&editor::actions::SelectAll, window, cx);
                editor
            });
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
            let mut seed_query = TextFinder::seed_query(workspace, window, cx).unwrap();
            seed_query.options = Some(SearchOptions::REGEX);
            seed_query
        });
        workspace
            .update_in(cx, |_, window, cx| {
                TextFinder::open(Some(seed_query), window, cx)
            })
            .await;
        cx.run_until_parked();

        let picker = workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<TextFinder>(cx)
                .expect("text finder should be open")
                .read(cx)
                .picker
                .clone()
        });

        picker.read_with(cx, |picker, cx| {
            assert_eq!(picker.query(cx), "O\\.E\\(");
            assert_eq!(
                query_language_name(&picker.delegate, cx).as_deref(),
                Some("regex"),
                "query should be highlighted as a regex while the regex filter is on"
            );
        });

        picker.update_in(cx, |picker, window, cx| {
            toggle_search_option(picker, SearchOptions::REGEX, window, cx);
        });

        picker.read_with(cx, |picker, cx| {
            assert_eq!(
                query_language_name(&picker.delegate, cx),
                None,
                "highlighting should be dropped once the regex filter is off"
            );
        });
    }

    fn query_language_name(delegate: &Delegate, cx: &App) -> Option<String> {
        let query_buffer = delegate
            .query_editor
            .as_ref()?
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()?;
        Some(query_buffer.read(cx).language()?.name().to_string())
    }

    #[gpui::test]
    async fn test_persists_selected_scope_tab(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/dir"), json!({"one.rs": "const ONE: usize = 1;"}))
            .await;
        let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        workspace.update(cx, |workspace, _cx| {
            workspace.set_random_database_id();
        });
        let persistence_task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.flush_serialization(window, cx)
        });
        persistence_task.await;

        workspace
            .update_in(cx, |_, window, cx| TextFinder::open(None, window, cx))
            .await;
        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .active_modal::<TextFinder>(cx)
                .expect("Text Finder should be open")
                .update(cx, |finder, cx| {
                    finder.picker.update(cx, |picker, cx| {
                        picker.delegate.scope = delegate::FindScopeTab::Directory;
                        picker.delegate.directory_text = "src".to_string();
                        picker.delegate.directory_recursive = false;
                        picker.delegate.file_mask_enabled = true;
                        if let Some(directory_editor) = picker.delegate.directory_editor.clone() {
                            directory_editor.update(cx, |editor, cx| {
                                editor.set_text("src", window, cx);
                            });
                        }
                    });
                });
        });
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.hide_modal(window, cx));
        });
        cx.run_until_parked();

        workspace
            .update_in(cx, |_, window, cx| TextFinder::open(None, window, cx))
            .await;
        workspace.update(cx, |workspace, cx| {
            let finder = workspace
                .active_modal::<TextFinder>(cx)
                .expect("Text Finder should be open");
            finder.read_with(cx, |finder, cx| {
                let picker = finder.picker.read(cx);
                assert_eq!(picker.delegate.scope, delegate::FindScopeTab::Directory);
                assert_eq!(picker.delegate.directory_text, "src");
                assert!(!picker.delegate.directory_recursive);
                assert!(picker.delegate.file_mask_enabled);
            });
        });
    }
}
