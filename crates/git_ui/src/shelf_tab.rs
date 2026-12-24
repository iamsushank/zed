//! The Shelf tab of the Commit tool window.

use crate::{
    shelf_tree::{
        DiffPreviewer, TreeFile, TreeRow, count_of_files, diff_texts, file_label, indent, tree_rows,
    },
    shelf_ui::{
        RenameShelfDialog, ShelfSettings, UnshelveDialog, import_patches, repo_paths, report,
        shelved_texts, show_message, show_problem, tree_files, unshelve,
    },
};
use anyhow::{Context as _, Result};
use collections::{BTreeMap, BTreeSet, HashSet};
use git::repository::RepoPath;
use gpui::{
    Action, Anchor, AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context,
    DismissEvent, Entity, FocusHandle, Focusable, IntoElement, KeyContext, MouseButton,
    MouseDownEvent, Pixels, Point, PromptLevel, Render, ScrollStrategy, SharedString, Subscription,
    Task, UniformListScrollHandle, WeakEntity, Window, anchored, canvas, deferred, uniform_list,
};
use merge_editor::{DiffRequest, SideBySideDiffView};
use project::{
    DirectoryLister, Project,
    git_store::{GitStoreEvent, Repository},
};
use settings::Settings as _;
use shelf::{Shelf, ShelfSide, ShelvesChanged};
use std::ops::Range;
use time::{OffsetDateTime, UtcOffset};
use ui::{ContextMenu, Disclosure, Divider, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;
use zed_actions::shelf::{
    CompareWithLocal, CopyAsPatch, CreatePatch, Delete, ImportPatches, Rename, ShowDiff,
    ShowDiffInNewTab, Unshelve, UnshelveSilently,
};

/// Below this width the preview is under the list.
const STACKED_BELOW: Pixels = px(560.);

struct ShelfNode {
    repository: Entity<Repository>,
    shelf: Shelf,
    files: Vec<TreeFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum RowKey {
    Shelf(String),
    Folder(String, SharedString),
    File(String, SharedString),
}

impl RowKey {
    fn shelf_id(&self) -> &str {
        match self {
            RowKey::Shelf(id) | RowKey::Folder(id, _) | RowKey::File(id, _) => id,
        }
    }
}

struct Row {
    key: RowKey,
    node: usize,
    /// `None` for the row of the shelf.
    content: Option<TreeRow>,
}

/// What an action works on.
struct Target {
    repository: Entity<Repository>,
    shelf: Shelf,
    /// `None` for the whole shelf.
    paths: Option<Vec<String>>,
}

impl Target {
    fn all_paths(&self) -> Vec<String> {
        self.paths.clone().unwrap_or_else(|| {
            self.shelf
                .files
                .iter()
                .map(|file| file.path.clone())
                .collect()
        })
    }

    fn repo_paths(&self) -> Result<Vec<RepoPath>> {
        repo_paths(
            &self
                .all_paths()
                .into_iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        )
    }
}

enum State {
    Loading,
    Unsupported(&'static str),
    Failed(SharedString),
    Loaded,
}

pub(crate) struct ShelfTab {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    state: State,
    nodes: Vec<ShelfNode>,
    /// How many shelves could not be read.
    unreadable: usize,
    rows: Vec<Row>,
    collapsed: HashSet<RowKey>,
    selection: BTreeSet<RowKey>,
    active: Option<RowKey>,
    anchor: Option<RowKey>,
    is_grouped: bool,
    has_preview: bool,
    previewer: Entity<DiffPreviewer>,
    previewed: Option<RowKey>,
    diff_tab: Option<WeakEntity<SideBySideDiffView>>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    focus_handle: FocusHandle,
    key_context: KeyContext,
    scroll_handle: UniformListScrollHandle,
    width: Pixels,
    is_visible: bool,
    load: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for ShelfTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ShelfTab {
    /// `focus_handle` is the one that the tool window focuses for its lists.
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        focus_handle: FocusHandle,
        key_context: KeyContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let mut subscriptions = vec![cx.subscribe_in(
            &git_store,
            window,
            |this, _, event: &GitStoreEvent, window, cx| {
                if matches!(
                    event,
                    GitStoreEvent::RepositoryAdded
                        | GitStoreEvent::RepositoryRemoved(_)
                        | GitStoreEvent::ActiveRepositoryChanged(_)
                ) {
                    this.reload_if_visible(window, cx);
                }
            },
        )];
        if let Some(events) = shelf::events(cx) {
            subscriptions.push(cx.subscribe_in(
                &events,
                window,
                |this, _, _: &ShelvesChanged, window, cx| this.reload_if_visible(window, cx),
            ));
        }
        let previewer = cx.new(|_| DiffPreviewer::new(project.clone(), workspace.clone()));
        Self {
            project,
            workspace,
            state: State::Loading,
            nodes: Vec::new(),
            unreadable: 0,
            rows: Vec::new(),
            collapsed: HashSet::default(),
            selection: BTreeSet::default(),
            active: None,
            anchor: None,
            is_grouped: false,
            has_preview: true,
            previewer,
            previewed: None,
            diff_tab: None,
            context_menu: None,
            focus_handle,
            key_context,
            scroll_handle: UniformListScrollHandle::new(),
            width: px(0.),
            is_visible: false,
            load: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// The shelf is only read while its tab is shown.
    pub fn set_visible(&mut self, is_visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_visible = is_visible;
        self.reload_if_visible(window, cx);
    }

    fn reload_if_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_visible {
            self.reload(window, cx);
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.read(cx);
        if let Some(reason) = shelf::unsupported_reason(project, cx) {
            self.state = State::Unsupported(reason);
            self.nodes.clear();
            self.update_rows();
            cx.notify();
            return;
        }
        let mut stores = BTreeMap::default();
        for repository in project.git_store().read(cx).repositories().values() {
            match shelf::store_of(repository.read(cx), cx) {
                // Linked worktrees have the same shelves.
                Ok(store) => {
                    stores
                        .entry(store.root().to_path_buf())
                        .or_insert((repository.clone(), store));
                }
                Err(error) => {
                    self.state = State::Failed(format!("{error:#}").into());
                    cx.notify();
                    return;
                }
            }
        }
        // Of several worktrees, the active one is what the user looks at.
        if let Some(repository) = project.active_repository(cx)
            && let Some(store) = shelf::store_of(repository.read(cx), cx).log_err()
        {
            stores.insert(store.root().to_path_buf(), (repository, store));
        }
        let listed = cx.background_spawn(async move {
            stores
                .into_values()
                .map(|(repository, store)| Ok((repository, store.list()?)))
                .collect::<Result<Vec<_>>>()
        });
        self.load = cx.spawn_in(window, async move |this, cx| {
            let listed = listed.await;
            this.update_in(cx, |this, window, cx| {
                match listed {
                    Ok(lists) => {
                        this.state = State::Loaded;
                        this.unreadable = lists.iter().map(|(_, list)| list.unreadable.len()).sum();
                        this.nodes = lists
                            .into_iter()
                            .flat_map(|(repository, list)| {
                                list.shelves.into_iter().map(move |shelf| ShelfNode {
                                    repository: repository.clone(),
                                    files: tree_files(&shelf),
                                    shelf,
                                })
                            })
                            .collect();
                        this.nodes
                            .sort_by_key(|node| std::cmp::Reverse(node.shelf.created_ms));
                    }
                    Err(error) => {
                        this.state = State::Failed(format!("{error:#}").into());
                        this.nodes.clear();
                    }
                }
                this.update_rows();
                this.update_preview(window, cx);
                cx.notify();
            })
            .log_err();
        });
    }

    fn update_rows(&mut self) {
        let mut rows = Vec::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let id = &node.shelf.id;
            let key = RowKey::Shelf(id.clone());
            let is_collapsed = self.collapsed.contains(&key);
            rows.push(Row {
                key,
                node: index,
                content: None,
            });
            if is_collapsed {
                continue;
            }
            let files = tree_rows(&node.files, self.is_grouped, 1, |path| {
                self.collapsed
                    .contains(&RowKey::Folder(id.clone(), path.to_string().into()))
            });
            rows.extend(files.into_iter().filter_map(|content| {
                let key = match &content {
                    TreeRow::Folder { path, .. } => RowKey::Folder(id.clone(), path.clone()),
                    TreeRow::File { index, .. } => {
                        RowKey::File(id.clone(), node.files.get(*index)?.path.clone())
                    }
                };
                Some(Row {
                    key,
                    node: index,
                    content: Some(content),
                })
            }));
        }
        self.rows = rows;
        let is_shown = |key: &RowKey| self.rows.iter().any(|row| row.key == *key);
        self.selection.retain(is_shown);
        self.active = self.active.take().filter(is_shown);
        self.anchor = self.anchor.take().filter(is_shown);
    }

    fn row_of(&self, key: Option<&RowKey>) -> Option<usize> {
        let key = key?;
        self.rows.iter().position(|row| row.key == *key)
    }

    fn select_row(
        &mut self,
        index: usize,
        is_extended: bool,
        is_toggled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = index.min(self.rows.len().saturating_sub(1));
        let Some(key) = self.rows.get(index).map(|row| row.key.clone()) else {
            return;
        };
        if is_extended && let Some(anchor) = self.row_of(self.anchor.as_ref()) {
            self.selection = self.rows[anchor.min(index)..=anchor.max(index)]
                .iter()
                .map(|row| row.key.clone())
                .collect();
        } else if is_toggled {
            if !self.selection.remove(&key) {
                self.selection.insert(key.clone());
            }
            self.anchor = Some(key.clone());
        } else {
            self.selection = BTreeSet::from_iter([key.clone()]);
            self.anchor = Some(key.clone());
        }
        self.active = Some(key);
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        self.update_preview(window, cx);
        cx.notify();
    }

    fn move_selection(&mut self, distance: isize, window: &mut Window, cx: &mut Context<Self>) {
        let index = match self.row_of(self.active.as_ref()) {
            Some(index) => index.saturating_add_signed(distance),
            None => 0,
        };
        self.select_row(index, window.modifiers().shift, false, window, cx);
    }

    fn set_collapsed(&mut self, key: RowKey, is_collapsed: bool, cx: &mut Context<Self>) {
        if matches!(key, RowKey::File(..)) {
            return;
        }
        if is_collapsed {
            self.collapsed.insert(key);
        } else {
            self.collapsed.remove(&key);
        }
        self.update_rows();
        cx.notify();
    }

    fn collapse_active(&mut self, is_collapsed: bool, cx: &mut Context<Self>) {
        if let Some(key) = self.active.clone() {
            self.set_collapsed(key, is_collapsed, cx);
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.active.clone() {
            Some(RowKey::Shelf(_)) => self.unshelve(&Unshelve, window, cx),
            Some(RowKey::File(..)) => self.show_diff(&ShowDiff, window, cx),
            Some(key) => {
                let is_collapsed = self.collapsed.contains(&key);
                self.set_collapsed(key, !is_collapsed, cx);
            }
            None => {}
        }
    }

    fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed.clear();
        self.update_rows();
        cx.notify();
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed = self
            .nodes
            .iter()
            .map(|node| RowKey::Shelf(node.shelf.id.clone()))
            .collect();
        self.update_rows();
        cx.notify();
    }

    fn has_folder_selected(&self) -> bool {
        self.selection
            .iter()
            .any(|key| matches!(key, RowKey::Folder(..)))
    }

    /// The selected files of each shelf. A selected shelf includes all its files.
    fn targets(&self) -> Vec<Target> {
        self.nodes
            .iter()
            .filter_map(|node| {
                let mut paths = BTreeSet::new();
                for key in &self.selection {
                    if key.shelf_id() != node.shelf.id {
                        continue;
                    }
                    match key {
                        RowKey::Shelf(_) => {
                            return Some(Target {
                                repository: node.repository.clone(),
                                shelf: node.shelf.clone(),
                                paths: None,
                            });
                        }
                        RowKey::File(_, path) => {
                            paths.insert(path.to_string());
                        }
                        RowKey::Folder(_, folder) => {
                            let prefix = format!("{folder}/");
                            paths.extend(
                                node.files
                                    .iter()
                                    .filter(|file| file.path.starts_with(&prefix))
                                    .map(|file| file.path.to_string()),
                            );
                        }
                    }
                }
                (!paths.is_empty()).then(|| Target {
                    repository: node.repository.clone(),
                    shelf: node.shelf.clone(),
                    paths: Some(paths.into_iter().collect()),
                })
            })
            .collect()
    }

    fn single_target(&self) -> Option<Target> {
        let mut targets = self.targets();
        if targets.len() == 1 {
            targets.pop()
        } else {
            None
        }
    }

    fn update_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = match &self.active {
            Some(key @ RowKey::File(id, path)) if self.has_preview => self
                .nodes
                .iter()
                .find(|node| node.shelf.id == *id)
                .map(|node| {
                    (
                        key.clone(),
                        node.repository.clone(),
                        id.clone(),
                        path.clone(),
                    )
                }),
            _ => None,
        };
        let Some((key, repository, id, path)) = file else {
            if self.previewed.take().is_some() {
                self.previewer
                    .update(cx, |previewer, cx| previewer.clear(cx));
            }
            return;
        };
        // What is on a shelf never changes.
        if self.previewed.as_ref() == Some(&key) {
            return;
        }
        self.previewed = Some(key);
        let texts = shelved_texts(&repository, &id, &path, cx);
        self.previewer.update(cx, |previewer, cx| {
            previewer.show(
                path,
                ("Shelved base".into(), "Shelved version".into()),
                texts,
                window,
                cx,
            )
        });
    }

    fn with_workspace(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        // The workspace may be in use while it dispatches an action to its panel.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| update(workspace, window, cx))
                .log_err();
        });
    }

    fn unshelve(&mut self, _: &Unshelve, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_folder_selected() {
            return;
        }
        let Some(target) = self.single_target() else {
            return;
        };
        let project = self.project.clone();
        self.with_workspace(window, cx, move |workspace, window, cx| {
            let workspace_handle = cx.weak_entity();
            workspace.toggle_modal(window, cx, |window, cx| {
                UnshelveDialog::new(
                    project,
                    target.repository,
                    workspace_handle,
                    target.shelf,
                    target.paths,
                    window,
                    cx,
                )
            });
        });
    }

    fn unshelve_silently(
        &mut self,
        _: &UnshelveSilently,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_folder_selected() {
            return;
        }
        let Some(target) = self.single_target() else {
            return;
        };
        let Some(paths) = target.repo_paths().log_err() else {
            return;
        };
        unshelve(
            self.workspace.clone(),
            &self.project,
            &target.repository,
            &target.shelf,
            paths,
            ShelfSettings::get_global(cx).remove_applied_files,
            window,
            cx,
        );
    }

    fn show_diff(&mut self, _: &ShowDiff, window: &mut Window, cx: &mut Context<Self>) {
        self.open_diffs(ShelfSide::Base, true, window, cx);
    }

    fn show_diff_in_new_tab(
        &mut self,
        _: &ShowDiffInNewTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_diffs(ShelfSide::Base, false, window, cx);
    }

    fn compare_with_local(
        &mut self,
        _: &CompareWithLocal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_diffs(ShelfSide::Shelved, true, window, cx);
    }

    /// Opens the selected files in one tab. With the shelved version on the left side they are
    /// compared with the files of the project.
    fn open_diffs(
        &mut self,
        left_side: ShelfSide,
        is_tab_reused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut requests = Vec::new();
            let mut skipped = Vec::new();
            for target in &targets {
                for path in target.all_paths() {
                    let request = match left_side {
                        ShelfSide::Base => {
                            let texts = cx.update(|_, cx| {
                                shelved_texts(&target.repository, &target.shelf.id, &path, cx)
                            })?;
                            texts.await?.map(|(left, right)| {
                                cx.update(|_, cx| {
                                    DiffRequest::from_texts(
                                        format!("Shelf: {path}"),
                                        RepoPath::new(&path).ok(),
                                        "Shelved base",
                                        "Shelved version",
                                        left,
                                        right,
                                        cx,
                                    )
                                })
                            })
                        }
                        ShelfSide::Shelved => {
                            local_comparison(&project, target, &path, cx).await?.map(Ok)
                        }
                    };
                    match request {
                        Some(request) => requests.push(request?),
                        None => skipped.push(path),
                    }
                }
            }
            workspace.update_in(cx, |workspace, window, cx| {
                if requests.is_empty() {
                    let message = match skipped.as_slice() {
                        [path] => format!("No diff available for {path}"),
                        _ => "No diff available for these files".to_string(),
                    };
                    show_message(workspace, message, cx);
                    return;
                }
                let previous = this
                    .read_with(cx, |this, _| this.diff_tab.clone())
                    .ok()
                    .flatten()
                    .and_then(|tab| tab.upgrade())
                    .filter(|_| is_tab_reused);
                let opened = SideBySideDiffView::open_chain(requests, 0, workspace, window, cx);
                if let Some(previous) = previous
                    && let Some(pane) = workspace.pane_for(&previous)
                {
                    pane.update(cx, |pane, cx| {
                        pane.remove_item(previous.entity_id(), false, false, window, cx)
                    });
                }
                if is_tab_reused {
                    this.update(cx, |this, _| {
                        this.diff_tab = opened.map(|tab| tab.downgrade())
                    })
                    .log_err();
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn create_patch(&mut self, _: &CreatePatch, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.single_target() else {
            return;
        };
        self.with_workspace(window, cx, move |workspace, window, cx| {
            let project = workspace.project().clone();
            let fs = project.read(cx).fs().clone();
            let lister = DirectoryLister::Local(project, fs.clone());
            let name = patch_file_name(&target.shelf.name);
            let chosen = workspace.prompt_for_new_path(lister, Some(name), window, cx);
            let patch = patch_of(&target, cx);
            let written = cx.background_spawn(async move {
                let patch = patch.await?;
                let Some(path) = chosen.await?.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                fs.write(&path, &patch).await?;
                anyhow::Ok(Some(path))
            });
            report(
                cx.weak_entity(),
                "Cannot create a patch",
                written,
                |workspace, path, _, cx| {
                    if let Some(path) = path {
                        show_message(workspace, format!("Created {}", path.display()), cx);
                    }
                },
                window,
                cx,
            );
        });
    }

    fn copy_as_patch(&mut self, _: &CopyAsPatch, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let patches: Vec<_> = targets.iter().map(|target| patch_of(target, cx)).collect();
        let text = cx.background_spawn(async move {
            let mut text = Vec::new();
            for patch in patches {
                text.extend(patch.await?);
            }
            String::from_utf8(text).ok().context(
                "The patch contains text that is not Unicode, which the clipboard would damage. \
                 Use Create Patch… instead",
            )
        });
        report(
            self.workspace.clone(),
            "Cannot copy the patch",
            text,
            |workspace, text, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                show_message(workspace, "Patch copied to the clipboard", cx);
            },
            window,
            cx,
        );
    }

    fn import(&mut self, _: &ImportPatches, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self
            .single_target()
            .map(|target| target.repository)
            .or_else(|| self.project.read(cx).active_repository(cx));
        self.with_workspace(window, cx, move |workspace, window, cx| match repository {
            Some(repository) => import_patches(workspace, repository, window, cx),
            None => show_message(workspace, "The project has no Git repository", cx),
        });
    }

    fn can_rename(&self) -> bool {
        self.selection.len() == 1
            && self
                .selection
                .iter()
                .all(|key| matches!(key, RowKey::Shelf(_)))
    }

    fn rename(&mut self, _: &Rename, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_rename() {
            return;
        }
        let Some(target) = self.single_target() else {
            return;
        };
        self.with_workspace(window, cx, move |workspace, window, cx| {
            let workspace_handle = cx.weak_entity();
            workspace.toggle_modal(window, cx, |window, cx| {
                RenameShelfDialog::new(
                    target.repository,
                    workspace_handle,
                    &target.shelf,
                    window,
                    cx,
                )
            });
        });
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_folder_selected() {
            return;
        }
        let targets = self.targets();
        let what = match targets.as_slice() {
            [] => return,
            [target] => match target.paths.as_deref() {
                None => format!("“{}”", target.shelf.name),
                Some([path]) => format!("“{path}”"),
                Some(paths) => count_of_files(paths.len()),
            },
            targets if targets.iter().all(|target| target.paths.is_none()) => {
                format!("{} shelves", targets.len())
            }
            targets => format!("the selected files of {} shelves", targets.len()),
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "Delete Shelved Changes",
            Some(&format!(
                "Delete {what} from the shelf? This cannot be undone."
            )),
            &["Delete", "Cancel"],
            cx,
        );
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            if answer.await != Ok(0) {
                return;
            }
            for target in targets {
                let Some(deleted) = cx
                    .update(|_, cx| {
                        shelf::change_store(
                            &target.repository,
                            move |store| store.delete(&target.shelf.id, target.paths.as_deref()),
                            cx,
                        )
                    })
                    .log_err()
                else {
                    return;
                };
                if let Err(error) = deleted.await {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_problem(
                                workspace,
                                format!("Cannot delete from the shelf: {error:#}"),
                                cx,
                            )
                        })
                        .log_err();
                }
            }
        })
        .detach();
    }

    fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_folder = self.has_folder_selected();
        let has_selection = !self.selection.is_empty();
        let is_single = self.single_target().is_some();
        let can_rename = self.can_rename();
        let focus_handle = self.focus_handle.clone();
        let menu = ContextMenu::build(window, cx, |menu, _, _| {
            menu.context(focus_handle)
                .action_disabled_when(
                    !is_single || has_folder,
                    "Unshelve…",
                    Unshelve.boxed_clone(),
                )
                .action_disabled_when(
                    !is_single || has_folder,
                    "Unshelve Silently",
                    UnshelveSilently.boxed_clone(),
                )
                .separator()
                .action_disabled_when(!has_selection, "Show Diff", ShowDiff.boxed_clone())
                .action_disabled_when(
                    !has_selection,
                    "Show Diff in a New Tab",
                    ShowDiffInNewTab.boxed_clone(),
                )
                .action_disabled_when(
                    !has_selection,
                    "Compare with Local",
                    CompareWithLocal.boxed_clone(),
                )
                .separator()
                .action_disabled_when(!is_single, "Create Patch…", CreatePatch.boxed_clone())
                .action_disabled_when(
                    !has_selection,
                    "Copy as Patch to Clipboard",
                    CopyAsPatch.boxed_clone(),
                )
                .action("Import Patches…", ImportPatches.boxed_clone())
                .separator()
                .action_disabled_when(!can_rename, "Rename…", Rename.boxed_clone())
                .action_disabled_when(
                    !has_selection || has_folder,
                    "Delete…",
                    Delete.boxed_clone(),
                )
        });
        let menu_focus = menu.focus_handle(cx);
        window.defer(cx, move |window, cx| menu_focus.focus(window, cx));
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    this.focus_handle.focus(window, cx);
                }
                this.context_menu = None;
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_folder = self.has_folder_selected();
        let has_selection = !self.selection.is_empty();
        let is_single = self.single_target().is_some();
        let has_shelves = !self.nodes.is_empty();
        let button =
            |id: &'static str, icon: IconName, tooltip: &'static str, is_disabled: bool| {
                IconButton::new(id, icon)
                    .icon_size(IconSize::Small)
                    .disabled(is_disabled)
                    .tooltip(Tooltip::text(tooltip))
            };
        h_flex()
            .flex_none()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                button("shelf-refresh", IconName::RotateCw, "Refresh", false)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            )
            .child(Divider::vertical())
            .child(
                button(
                    "shelf-unshelve",
                    IconName::Undo,
                    "Unshelve…",
                    !is_single || has_folder,
                )
                .on_click(cx.listener(|this, _, window, cx| this.unshelve(&Unshelve, window, cx))),
            )
            .child(self.render_view_options(cx))
            .child(
                button(
                    "shelf-expand-all",
                    IconName::ListTree,
                    "Expand All",
                    !has_shelves,
                )
                .on_click(cx.listener(|this, _, _, cx| this.expand_all(cx))),
            )
            .child(
                button(
                    "shelf-collapse-all",
                    IconName::ListCollapse,
                    "Collapse All",
                    !has_shelves,
                )
                .on_click(cx.listener(|this, _, _, cx| this.collapse_all(cx))),
            )
            .child(Divider::vertical())
            .child(
                button(
                    "shelf-delete",
                    IconName::Trash,
                    "Delete…",
                    !has_selection || has_folder,
                )
                .on_click(cx.listener(|this, _, window, cx| this.delete(&Delete, window, cx))),
            )
    }

    pub(crate) fn set_grouped(&mut self, is_grouped: bool, cx: &mut Context<Self>) {
        self.is_grouped = is_grouped;
        self.update_rows();
        cx.notify();
    }

    pub(crate) fn set_preview(
        &mut self,
        has_preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.has_preview = has_preview;
        self.update_preview(window, cx);
        cx.notify();
    }

    fn render_view_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let is_grouped = self.is_grouped;
        let has_preview = self.has_preview;
        PopoverMenu::new("shelf-view-options")
            .trigger_with_tooltip(
                IconButton::new("shelf-view-options-trigger", IconName::Eye)
                    .icon_size(IconSize::Small),
                Tooltip::text("View Options"),
            )
            .anchor(Anchor::TopLeft)
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    menu.header("Group By")
                        .toggleable_entry("Directory", is_grouped, IconPosition::End, None, {
                            let this = this.clone();
                            move |_, cx| {
                                this.update(cx, |this, cx| this.set_grouped(!is_grouped, cx))
                                    .log_err();
                            }
                        })
                        .separator()
                        .toggleable_entry(
                            "Show Diff Preview",
                            has_preview,
                            IconPosition::End,
                            None,
                            move |window, cx| {
                                this.update(cx, |this, cx| {
                                    this.set_preview(!has_preview, window, cx)
                                })
                                .log_err();
                            },
                        )
                }))
            })
    }

    fn render_rows(
        &self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let is_focused = self.focus_handle.is_focused(window);
        range
            .filter_map(|index| {
                let row = self.rows.get(index)?;
                let node = self.nodes.get(row.node)?;
                let is_selected = self.selection.contains(&row.key);
                let depth = match &row.content {
                    None => 0,
                    Some(TreeRow::Folder { depth, .. } | TreeRow::File { depth, .. }) => *depth,
                };
                let is_file = matches!(row.key, RowKey::File(..));
                let is_collapsed = self.collapsed.contains(&row.key);
                let key = row.key.clone();
                Some(
                    h_flex()
                        .id(("shelf-row", index))
                        .debug_selector(move || format!("shelf-row-{index}"))
                        .h_6()
                        .w_full()
                        .gap_1()
                        .pl(indent(depth))
                        .pr_2()
                        .when(is_selected, |this| {
                            this.bg(if is_focused {
                                cx.theme().colors().element_selected
                            } else {
                                cx.theme().colors().element_hover
                            })
                        })
                        .when(!is_file, |this| {
                            this.child(
                                Disclosure::new(("shelf-toggle", index), !is_collapsed).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_collapsed(key.clone(), !is_collapsed, cx)
                                    }),
                                ),
                            )
                        })
                        .map(|this| match &row.content {
                            None => this
                                .child(
                                    Label::new(node.shelf.name.clone())
                                        .size(LabelSize::Small)
                                        .single_line(),
                                )
                                .child(
                                    Label::new(format!(
                                        "{}, {}",
                                        count_of_files(node.files.len()),
                                        format_time(node.shelf.created_ms)
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                                ),
                            Some(TreeRow::Folder { label, .. }) => this.child(
                                Label::new(label.clone())
                                    .size(LabelSize::Small)
                                    .single_line(),
                            ),
                            Some(TreeRow::File { index, .. }) => this.children(
                                node.files
                                    .get(*index)
                                    .map(|file| file_label(file, !self.is_grouped, cx)),
                            ),
                        })
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            if event.click_count() == 2 {
                                match this.rows.get(index).map(|row| row.key.clone()) {
                                    Some(RowKey::Shelf(_)) => this.unshelve(&Unshelve, window, cx),
                                    Some(RowKey::File(..)) => this.show_diff(&ShowDiff, window, cx),
                                    Some(key) => {
                                        let is_collapsed = this.collapsed.contains(&key);
                                        this.set_collapsed(key, !is_collapsed, cx);
                                    }
                                    None => {}
                                }
                                return;
                            }
                            let modifiers = event.modifiers();
                            this.select_row(
                                index,
                                modifiers.shift,
                                modifiers.secondary(cx),
                                window,
                                cx,
                            );
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                let is_selected = this
                                    .rows
                                    .get(index)
                                    .is_some_and(|row| this.selection.contains(&row.key));
                                if !is_selected {
                                    this.select_row(index, false, false, window, cx);
                                }
                                this.deploy_context_menu(event.position, window, cx);
                            }),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_message(message: impl Into<SharedString>) -> AnyElement {
        v_flex()
            .size_full()
            .p_4()
            .items_center()
            .justify_center()
            .child(Label::new(message).color(Color::Muted))
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.state {
            State::Loading => return Self::render_message("Loading…"),
            State::Unsupported(reason) => return Self::render_message(*reason),
            State::Failed(error) => return Self::render_message(error.clone()),
            State::Loaded if self.nodes.is_empty() && self.unreadable == 0 => {
                return Self::render_message("No shelved changes");
            }
            State::Loaded => {}
        }
        v_flex()
            .size_full()
            .when(self.unreadable > 0, |this| {
                this.child(
                    div().px_2().py_1().child(
                        Label::new(match self.unreadable {
                            1 => "1 shelf cannot be read. It was not deleted".to_string(),
                            count => {
                                format!("{count} shelves cannot be read. They were not deleted")
                            }
                        })
                        .size(LabelSize::Small)
                        .color(Color::Error),
                    ),
                )
            })
            .child(
                uniform_list(
                    "shelf-list",
                    self.rows.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        this.render_rows(range, window, cx)
                    }),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(&self.scroll_handle),
            )
            .into_any_element()
    }
}

#[cfg(test)]
impl ShelfTab {
    pub(crate) fn row_labels(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| match &row.key {
                RowKey::Shelf(_) => self.nodes[row.node].shelf.name.clone(),
                RowKey::Folder(_, path) | RowKey::File(_, path) => path.to_string(),
            })
            .collect()
    }

    pub(crate) fn previewer(&self) -> &Entity<DiffPreviewer> {
        &self.previewer
    }
}

/// `None` if one of the files is not text or does not exist in the project.
async fn local_comparison(
    project: &Entity<Project>,
    target: &Target,
    path: &str,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<Option<DiffRequest>> {
    let repo_path = RepoPath::new(path)?;
    let store = cx.update(|_, cx| shelf::store_of(target.repository.read(cx), cx))??;
    let absolute_path = target.repository.read_with(cx, |repository, _| {
        repository.repo_path_to_abs_path(&repo_path)
    });
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let shelved = cx
        .background_spawn({
            let id = target.shelf.id.clone();
            let path = path.to_string();
            async move { store.file_content(&id, &path, ShelfSide::Shelved) }
        })
        .await?;
    let Some((shelved, _)) = shelved.and_then(|shelved| diff_texts(Some(shelved), None)) else {
        return Ok(None);
    };
    match fs.metadata(&absolute_path).await? {
        Some(metadata) if !metadata.is_dir && !metadata.is_symlink => {}
        _ => return Ok(None),
    }
    let bytes = fs.load_bytes(&absolute_path).await?;
    if diff_texts(Some(bytes), None).is_none() {
        return Ok(None);
    }
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(&absolute_path, cx)
        })
        .await?;
    Ok(Some(DiffRequest {
        title: format!("Shelf and Local: {path}").into(),
        repo_path: Some(repo_path),
        left_label: "Shelved version".into(),
        right_label: "Local version".into(),
        left_text: shelved,
        right_buffer: buffer,
        is_right_editable: true,
        left_path: None,
    }))
}

fn patch_of(target: &Target, cx: &mut App) -> Task<Result<Vec<u8>>> {
    let store = shelf::store_of(target.repository.read(cx), cx);
    let id = target.shelf.id.clone();
    let paths = target.paths.clone();
    cx.background_spawn(async move {
        let patch = store?.export(&id, paths.as_deref())?;
        if patch.is_empty() {
            anyhow::bail!("The files on disk were not changed, only what was staged of them");
        }
        Ok(patch)
    })
}

fn patch_file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    format!("{name}.patch")
}

fn format_time(timestamp_ms: i64) -> String {
    let Ok(timestamp) = OffsetDateTime::from_unix_timestamp(timestamp_ms.div_euclid(1000)) else {
        return String::new();
    };
    time_format::format_localized_timestamp(
        timestamp,
        OffsetDateTime::now_utc(),
        UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
        time_format::TimestampFormat::EnhancedAbsolute,
    )
}

impl Render for ShelfTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_stacked = self.width < STACKED_BELOW;
        let has_preview =
            self.has_preview && matches!(self.state, State::Loaded) && !self.nodes.is_empty();
        let this = cx.weak_entity();
        v_flex()
            .id("git-panel-shelf")
            .key_context(self.key_context.clone())
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.move_selection(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.move_selection(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, window, cx| {
                this.select_row(0, false, false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectLast, window, cx| {
                this.select_row(this.rows.len(), false, false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &menu::SelectChild, _, cx| this.collapse_active(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectParent, _, cx| this.collapse_active(true, cx)),
            )
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::unshelve))
            .on_action(cx.listener(Self::unshelve_silently))
            .on_action(cx.listener(Self::show_diff))
            .on_action(cx.listener(Self::show_diff_in_new_tab))
            .on_action(cx.listener(Self::compare_with_local))
            .on_action(cx.listener(Self::create_patch))
            .on_action(cx.listener(Self::copy_as_patch))
            .on_action(cx.listener(Self::import))
            .on_action(cx.listener(Self::rename))
            .on_action(cx.listener(Self::delete))
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(is_stacked, |this| this.flex_col())
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                this.update(cx, |this, cx| {
                                    let was_stacked = this.width < STACKED_BELOW;
                                    this.width = bounds.size.width;
                                    if was_stacked != (this.width < STACKED_BELOW) {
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
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(self.render_list(cx)),
                    )
                    .when(has_preview, |content| {
                        content.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .border_color(cx.theme().colors().border)
                                .map(|this| {
                                    if is_stacked {
                                        this.border_t_1()
                                    } else {
                                        this.border_l_1()
                                    }
                                })
                                .child(self.previewer.clone()),
                        )
                    }),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}
