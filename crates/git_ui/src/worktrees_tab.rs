//! The worktrees of the active repository, in the Git tool window.

use crate::worktree_dialog::NewWorktreeDialog;
use git::repository::WorktreeDetails;
use git_ui_core::worktree_picker::open_worktree_paths_in_new_window;
use gpui::{
    Anchor, AnyElement, AsyncWindowContext, ClickEvent, Context, DismissEvent, Entity, FocusHandle,
    Focusable, FontWeight, MouseButton, MouseDownEvent, PathPromptOptions, Pixels, Point,
    PromptLevel, ScrollStrategy, Subscription, Task, TextRun, UniformListScrollHandle, WeakEntity,
    Window, anchored, deferred, uniform_list,
};
use project::{
    DirectoryLister, Project,
    git_store::{GitStoreEvent, Repository, RepositoryEvent},
};
use std::{
    collections::BTreeSet,
    ops::Range,
    path::{Path, PathBuf},
};
use ui::{ContextMenu, ContextMenuEntry, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{MultiWorkspace, OpenPathPromptMode, Workspace};

const COLUMN_GAP: Pixels = px(16.);
const CONTAINS_PROJECT: &str = "This worktree contains a project that is open in this window";

pub(crate) struct WorktreesTab {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    /// The repository that the list is of.
    repository: Option<Entity<Repository>>,
    worktrees: Vec<WorktreeDetails>,
    load_error: Option<SharedString>,
    mutation_error: Option<SharedString>,
    /// Folders of the project and of its repositories. Git resolves symbolic links, so these
    /// are listed with and without them.
    project_folders: Vec<PathBuf>,
    repository_folders: Vec<PathBuf>,
    selection: BTreeSet<PathBuf>,
    active: Option<PathBuf>,
    anchor: Option<PathBuf>,
    is_stale: bool,
    is_busy: bool,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    load: Task<()>,
    _subscription: Subscription,
}

type Command = fn(&mut WorktreesTab, &mut Window, &mut Context<WorktreesTab>);

/// What can be done with the selected worktrees.
#[derive(Debug, PartialEq, Eq)]
struct Abilities {
    can_create: bool,
    can_open: bool,
    can_lock: bool,
    can_remove: bool,
    can_move: bool,
    can_prune: bool,
    is_locked: bool,
    contains_project: bool,
    remove_label: &'static str,
}

impl Abilities {
    fn lock_label(&self) -> &'static str {
        if self.is_locked {
            "Unlock Worktree"
        } else {
            "Lock Worktree"
        }
    }
}

fn folder_name(worktree: &WorktreeDetails) -> SharedString {
    let path = &worktree.worktree.path;
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
        .into()
}

fn branch_label(worktree: &WorktreeDetails) -> SharedString {
    let worktree = &worktree.worktree;
    if let Some(branch) = worktree.branch_name() {
        branch.to_string().into()
    } else if worktree.sha.is_empty() {
        "(bare)".into()
    } else {
        worktree.sha.chars().take(8).collect::<String>().into()
    }
}

fn can_open(worktree: &WorktreeDetails) -> bool {
    !worktree.worktree.sha.is_empty() && !worktree.is_prunable
}

/// The chosen folder itself if it is named like the worktree, otherwise a folder inside of it.
fn move_target(path: &Path, folder: &Path) -> PathBuf {
    match path.file_name() {
        Some(name) if folder.file_name() != Some(name) => folder.join(name),
        _ => folder.to_path_buf(),
    }
}

fn contains_any(worktree: &Path, folders: &[PathBuf]) -> bool {
    folders.iter().any(|folder| folder.starts_with(worktree))
}

impl Focusable for WorktreesTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorktreesTab {
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let subscription = cx.subscribe(&git_store, |this, _, event, cx| match event {
            GitStoreEvent::ActiveRepositoryChanged(_)
            | GitStoreEvent::RepositoryAdded
            | GitStoreEvent::RepositoryRemoved(_)
            | GitStoreEvent::RepositoryUpdated(
                _,
                RepositoryEvent::GitWorktreeListChanged | RepositoryEvent::HeadChanged,
                true,
            ) => this.mark_stale(cx),
            _ => {}
        });
        Self {
            project,
            workspace,
            repository: None,
            worktrees: Vec::new(),
            load_error: None,
            mutation_error: None,
            project_folders: Vec::new(),
            repository_folders: Vec::new(),
            selection: BTreeSet::new(),
            active: None,
            anchor: None,
            is_stale: true,
            is_busy: false,
            context_menu: None,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            load: Task::ready(()),
            _subscription: subscription,
        }
    }

    /// Reads the worktrees again when the tab is next drawn, so never while it is hidden.
    pub fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.is_stale = true;
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.is_stale = false;
        let project = self.project.read(cx);
        let repository = project.active_repository(cx);
        if self.repository != repository {
            self.worktrees.clear();
            self.load_error = None;
            self.mutation_error = None;
            self.set_selection(None);
            self.repository = repository.clone();
        }
        let Some(repository) = repository else {
            self.load = Task::ready(());
            return;
        };
        let mut project_folders = project
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect::<Vec<_>>();
        let mut repository_folders = project
            .repositories(cx)
            .values()
            .map(|repository| repository.read(cx).work_directory_abs_path.to_path_buf())
            .collect::<Vec<_>>();
        let fs = project.is_local().then(|| project.fs().clone());
        let details = repository.update(cx, |repository, _| repository.worktree_details());
        self.load = cx.spawn(async move |this, cx| {
            if let Some(fs) = fs {
                for folders in [&mut project_folders, &mut repository_folders] {
                    let mut resolved = Vec::new();
                    for folder in folders.iter() {
                        // A folder that was deleted has no other path.
                        if let Ok(path) = fs.canonicalize(folder).await
                            && path != *folder
                        {
                            resolved.push(path);
                        }
                    }
                    folders.extend(resolved);
                }
            }
            let details = details.await.map_err(anyhow::Error::from).flatten();
            this.update(cx, |this, cx| {
                this.project_folders = project_folders;
                this.repository_folders = repository_folders;
                match details {
                    Ok(worktrees) => {
                        this.worktrees = worktrees;
                        this.load_error = None;
                    }
                    Err(error) => {
                        this.worktrees.clear();
                        this.load_error = Some(format!("{error:#}").into());
                    }
                }
                let is_listed = |path: &PathBuf| {
                    this.worktrees
                        .iter()
                        .any(|worktree| worktree.worktree.path == *path)
                };
                this.selection.retain(is_listed);
                this.active = this.active.take().filter(is_listed);
                this.anchor = this.anchor.take().filter(is_listed);
                cx.notify();
            })
            .log_err();
        });
    }

    fn set_selection(&mut self, path: Option<PathBuf>) {
        self.selection = path.iter().cloned().collect();
        self.active = path.clone();
        self.anchor = path;
    }

    fn row_of(&self, path: Option<&PathBuf>) -> Option<usize> {
        let path = path?;
        self.worktrees
            .iter()
            .position(|worktree| worktree.worktree.path == *path)
    }

    fn select_row(
        &mut self,
        index: usize,
        is_extended: bool,
        is_toggled: bool,
        cx: &mut Context<Self>,
    ) {
        let index = index.min(self.worktrees.len().saturating_sub(1));
        let Some(path) = self
            .worktrees
            .get(index)
            .map(|worktree| worktree.worktree.path.clone())
        else {
            return;
        };
        if is_extended && let Some(anchor) = self.row_of(self.anchor.as_ref()) {
            self.selection = self
                .worktrees
                .iter()
                .take(anchor.max(index) + 1)
                .skip(anchor.min(index))
                .map(|worktree| worktree.worktree.path.clone())
                .collect();
        } else if is_toggled {
            if !self.selection.remove(&path) {
                self.selection.insert(path.clone());
            }
            self.anchor = Some(path.clone());
        } else {
            self.selection = BTreeSet::from_iter([path.clone()]);
            self.anchor = Some(path.clone());
        }
        self.active = Some(path);
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn move_selection(&mut self, distance: isize, window: &mut Window, cx: &mut Context<Self>) {
        let index = match self.row_of(self.active.as_ref()) {
            Some(index) => index.saturating_add_signed(distance),
            None => 0,
        };
        self.select_row(index, window.modifiers().shift, false, cx);
    }

    fn selected(&self) -> impl Iterator<Item = &WorktreeDetails> {
        self.worktrees
            .iter()
            .filter(|worktree| self.selection.contains(&worktree.worktree.path))
    }

    /// The selected worktree if it is the only one.
    fn current(&self) -> Option<&WorktreeDetails> {
        let mut selected = self.selected();
        let current = selected.next()?;
        selected.next().is_none().then_some(current)
    }

    fn abilities(&self) -> Abilities {
        let current = self.current();
        let count = self.selected().count();
        let contains_project = self
            .selected()
            .any(|worktree| contains_any(&worktree.worktree.path, &self.project_folders));
        let can_modify = !self.is_busy
            && count > 0
            && !contains_project
            && self
                .selected()
                .all(|worktree| !worktree.worktree.is_main && !worktree.is_prunable);
        let can_remove = can_modify && self.selected().all(|worktree| !worktree.is_locked);
        Abilities {
            can_create: !self.is_busy && self.repository.is_some(),
            can_open: current.is_some_and(can_open),
            can_lock: can_modify && current.is_some(),
            can_remove,
            can_move: can_remove && current.is_some(),
            can_prune: !self.is_busy && self.worktrees.iter().any(|worktree| worktree.is_prunable),
            is_locked: current.is_some_and(|worktree| worktree.is_locked),
            contains_project,
            remove_label: if count > 1 {
                "Remove Worktrees"
            } else {
                "Remove Worktree"
            },
        }
    }

    /// Other projects of this window lose their files as well if their folder goes away.
    fn ensure_not_open(&self, path: &Path, window: &Window, cx: &App) -> anyhow::Result<()> {
        let mut folders = self.project_folders.clone();
        let mut add_folders = |project: &Entity<Project>| {
            folders.extend(
                project
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf()),
            );
        };
        add_folders(&self.project);
        if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
            for workspace in multi_workspace.read(cx).workspaces() {
                add_folders(workspace.read(cx).project());
            }
        }
        anyhow::ensure!(!contains_any(path, &folders), CONTAINS_PROJECT);
        Ok(())
    }

    /// Runs one change at a time. `run` returns the path to select, or `None` if the user
    /// decided against it.
    fn mutate<F>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(WeakEntity<Self>, Entity<Repository>, &mut AsyncWindowContext) -> F,
    ) where
        F: Future<Output = anyhow::Result<Option<Selection>>> + 'static,
    {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        cx.notify();
        let result = run(
            cx.weak_entity(),
            repository.clone(),
            &mut window.to_async(cx),
        );
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| {
                this.is_busy = false;
                // The user may have switched to another repository in the meantime.
                if this.repository.as_ref() == Some(&repository) {
                    match result {
                        Ok(None) => {}
                        Ok(Some(selection)) => {
                            this.mutation_error = None;
                            match selection {
                                Selection::Keep => {}
                                Selection::Set(path) => this.set_selection(path),
                            }
                        }
                        Err(error) => {
                            log::error!("Failed to change the worktrees: {error:?}");
                            this.mutation_error = Some(format!("{error:#}").into());
                        }
                    }
                }
                this.reload(cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(worktree) = self.current().filter(|worktree| can_open(worktree)) else {
            return;
        };
        let path = worktree.worktree.path.clone();
        if self.repository_folders.contains(&path) {
            return;
        }
        let action = zed_actions::SwitchWorktree {
            display_name: folder_name(worktree).to_string(),
            path,
        };
        self.workspace
            .update(cx, |workspace, cx| {
                git_ui_core::worktree_service::handle_switch_worktree(
                    workspace, &action, window, None, cx,
                );
            })
            .log_err();
    }

    fn open_in_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(worktree) = self.current().filter(|worktree| can_open(worktree)) else {
            return;
        };
        let paths = vec![worktree.worktree.path.clone()];
        self.workspace
            .update(cx, |workspace, cx| {
                open_worktree_paths_in_new_window(workspace, paths, window, cx);
            })
            .log_err();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let local = self
            .workspace
            .read_with(cx, |workspace, cx| {
                let project = workspace.project().read(cx);
                project.active_repository(cx).filter(|_| project.is_local())
            })
            .ok()
            .flatten();
        let Some(repository) = local else {
            window.dispatch_action(Box::new(zed_actions::git::Worktree), cx);
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    NewWorktreeDialog::show(workspace, repository, None, window, cx)
                })
                .log_err();
        });
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.abilities().can_remove {
            return;
        }
        let paths = self
            .selected()
            .map(|worktree| worktree.worktree.path.clone())
            .collect::<Vec<_>>();
        let question = match paths.as_slice() {
            [path] => format!(
                "Remove the worktree at {}? Its folder is deleted.",
                path.display()
            ),
            _ => format!(
                "Remove these worktrees and delete their folders?\n{}",
                lines(&paths)
            ),
        };
        self.mutate(window, cx, |this, repository, cx| {
            let mut cx = cx.clone();
            async move {
                if !ask(&question, "Remove", &mut cx).await? {
                    return Ok(None);
                }
                for path in paths {
                    this.update_in(&mut cx, |this, window, cx| {
                        this.ensure_not_open(&path, window, cx)
                    })??;
                    let removed = repository
                        .update(&mut cx, |repository, _| {
                            repository.remove_worktree(path.clone(), false)
                        })
                        .await?;
                    let Err(error) = removed else {
                        continue;
                    };
                    // Git also refuses to force this, but only after the folder was deleted.
                    let is_locked = repository
                        .update(&mut cx, |repository, _| repository.worktree_details())
                        .await??
                        .iter()
                        .any(|worktree| worktree.is_locked && worktree.worktree.path == path);
                    if is_locked {
                        return Err(error);
                    }
                    let question =
                        format!("{error:#}\n\nRemove it anyway, discarding its changes?");
                    if !ask(&question, "Force Remove", &mut cx).await? {
                        return Err(error);
                    }
                    this.update_in(&mut cx, |this, window, cx| {
                        this.ensure_not_open(&path, window, cx)
                    })??;
                    repository
                        .update(&mut cx, |repository, _| {
                            repository.remove_worktree(path, true)
                        })
                        .await??;
                }
                Ok(Some(Selection::Set(None)))
            }
        });
    }

    fn move_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.abilities().can_move {
            return;
        }
        let Some(from) = self
            .current()
            .map(|worktree| worktree.worktree.path.clone())
        else {
            return;
        };
        let project = self.project.clone();
        let chosen = self.workspace.update(cx, |workspace, cx| {
            let lister = if project.read(cx).is_local() {
                DirectoryLister::Local(project.clone(), project.read(cx).fs().clone())
            } else {
                DirectoryLister::Project(project.clone())
            };
            workspace.prompt_for_open_path(
                PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Move Worktree".into()),
                },
                lister,
                OpenPathPromptMode::SelectPath,
                window,
                cx,
            )
        });
        let Some(chosen) = chosen.log_err() else {
            return;
        };
        self.mutate(window, cx, |this, repository, cx| {
            let mut cx = cx.clone();
            async move {
                // The prompt drops its sender when it is cancelled.
                let Some(folder) = chosen
                    .await
                    .ok()
                    .flatten()
                    .and_then(|chosen| chosen.paths.into_iter().next())
                else {
                    return Ok(None);
                };
                let to = move_target(&from, &folder);
                if to == from {
                    return Ok(None);
                }
                let question = format!(
                    "Move the worktree at {} to {}?",
                    from.display(),
                    to.display()
                );
                if !ask(&question, "Move", &mut cx).await? {
                    return Ok(None);
                }
                this.update_in(&mut cx, |this, window, cx| {
                    this.ensure_not_open(&from, window, cx)
                })??;
                repository
                    .update(&mut cx, |repository, _| {
                        repository.rename_worktree(from, to.clone())
                    })
                    .await??;
                Ok(Some(Selection::Set(Some(to))))
            }
        });
    }

    fn toggle_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let abilities = self.abilities();
        let Some(path) = self
            .current()
            .filter(|_| abilities.can_lock)
            .map(|worktree| worktree.worktree.path.clone())
        else {
            return;
        };
        self.mutate(window, cx, |_, repository, cx| {
            let mut cx = cx.clone();
            async move {
                repository
                    .update(&mut cx, |repository, _| {
                        repository.set_worktree_locked(path, !abilities.is_locked)
                    })
                    .await??;
                Ok(Some(Selection::Keep))
            }
        });
    }

    fn prune(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.abilities().can_prune {
            return;
        }
        let paths = self
            .worktrees
            .iter()
            .filter(|worktree| worktree.is_prunable)
            .map(|worktree| worktree.worktree.path.clone())
            .collect::<Vec<_>>();
        let question = format!(
            "Remove Git records for these missing worktrees?\n{}",
            lines(&paths)
        );
        self.mutate(window, cx, |_, repository, cx| {
            let mut cx = cx.clone();
            async move {
                if !ask(&question, "Prune", &mut cx).await? {
                    return Ok(None);
                }
                repository
                    .update(&mut cx, |repository, _| repository.prune_worktrees())
                    .await??;
                Ok(Some(Selection::Keep))
            }
        });
    }

    fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let abilities = self.abilities();
        let this = cx.weak_entity();
        let entry =
            |label: &'static str, icon: Option<IconName>, is_enabled: bool, run: Command| {
                let this = this.clone();
                let entry = ContextMenuEntry::new(label).disabled(!is_enabled).handler(
                    move |window, cx| {
                        this.update(cx, |this, cx| run(this, window, cx)).log_err();
                    },
                );
                match icon {
                    Some(icon) => entry.icon(icon),
                    None => entry,
                }
            };
        let lock_icon = if abilities.is_locked {
            IconName::LockOff
        } else {
            IconName::Lock
        };
        let menu = ContextMenu::build(window, cx, |menu, _, _| {
            menu.item(entry(
                "Open in New Window",
                Some(IconName::Folder),
                abilities.can_open,
                Self::open_in_new_window,
            ))
            .item(entry(
                "New Worktree…",
                Some(IconName::Plus),
                abilities.can_create,
                Self::create,
            ))
            .separator()
            .item(entry(
                abilities.lock_label(),
                Some(lock_icon),
                abilities.can_lock,
                Self::toggle_lock,
            ))
            .item(entry(
                "Move Worktree…",
                None,
                abilities.can_move,
                Self::move_worktree,
            ))
            .item(entry(
                abilities.remove_label,
                None,
                abilities.can_remove,
                Self::remove,
            ))
            .item(entry(
                "Prune Worktrees…",
                None,
                abilities.can_prune,
                Self::prune,
            ))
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
        let abilities = self.abilities();
        let button = |id: &'static str,
                      icon: IconName,
                      tooltip: &'static str,
                      is_enabled: bool,
                      run: Command| {
            div().debug_selector(move || id.into()).child(
                IconButton::new(id, icon)
                    .icon_size(IconSize::Small)
                    .disabled(!is_enabled)
                    .tooltip(Tooltip::text(tooltip))
                    .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx))),
            )
        };
        v_flex()
            .id("worktrees-toolbar")
            .flex_none()
            .h_full()
            .items_center()
            .px_1()
            .py_1()
            .gap_0p5()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .overflow_y_scroll()
            .child(button(
                "worktrees-refresh",
                IconName::ArrowCircle,
                "Refresh",
                true,
                |this, _, cx| this.mark_stale(cx),
            ))
            .child(button(
                "worktrees-new",
                IconName::Plus,
                "New Worktree…",
                abilities.can_create,
                Self::create,
            ))
            .child(button(
                "worktrees-remove",
                IconName::Dash,
                if abilities.contains_project {
                    "Cannot remove a worktree containing the open project."
                } else {
                    abilities.remove_label
                },
                abilities.can_remove,
                Self::remove,
            ))
            .child(button(
                "worktrees-move",
                IconName::ArrowUpRight,
                if abilities.contains_project {
                    "Cannot move a worktree containing the open project."
                } else {
                    "Move Worktree…"
                },
                abilities.can_move,
                Self::move_worktree,
            ))
            .child(button(
                "worktrees-open-in-new-window",
                IconName::Folder,
                "Open in New Window",
                abilities.can_open,
                Self::open_in_new_window,
            ))
            .child(button(
                "worktrees-lock",
                if abilities.is_locked {
                    IconName::LockOff
                } else {
                    IconName::Lock
                },
                abilities.lock_label(),
                abilities.can_lock,
                Self::toggle_lock,
            ))
            .child(button(
                "worktrees-prune",
                IconName::Trash,
                "Prune Worktrees…",
                abilities.can_prune,
                Self::prune,
            ))
    }

    /// The widths of the folder and branch columns, which fit their widest entries.
    fn column_widths(&self, window: &Window, cx: &App) -> (Pixels, Pixels) {
        let font_size = TextSize::Small.rems(cx).to_pixels(window.rem_size());
        let mut font = window.text_style().font();
        let mut widest = |label: fn(&WorktreeDetails) -> SharedString, weight| {
            font.weight = weight;
            self.worktrees
                .iter()
                .map(|worktree| {
                    let label = label(worktree);
                    let run = TextRun {
                        len: label.len(),
                        font: font.clone(),
                        color: gpui::black(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    window
                        .text_system()
                        .shape_line(label, font_size, &[run], None)
                        .width
                        .ceil()
                })
                .fold(px(0.), Pixels::max)
                + COLUMN_GAP * 2.
        };
        (
            widest(folder_name, FontWeight::SEMIBOLD),
            widest(branch_label, FontWeight::NORMAL),
        )
    }

    fn render_rows(
        &self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let is_focused = self.focus_handle.is_focused(window);
        let (name_width, branch_width) = self.column_widths(window, cx);
        let rows = range.filter_map(|index| Some((index, self.worktrees.get(index)?)));
        rows.map(|(index, worktree)| {
            let path = &worktree.worktree.path;
            let path_label = SharedString::from(path.display().to_string());
            let is_current = self.repository_folders.contains(path);
            h_flex()
                .id(("worktree-row", index))
                .debug_selector(move || format!("worktree-row-{index}"))
                .h_6()
                .w_full()
                .gap_1()
                .px_2()
                .when(self.selection.contains(path), |this| {
                    this.bg(if is_focused {
                        cx.theme().colors().element_selected
                    } else {
                        cx.theme().colors().element_hover
                    })
                })
                .child(div().flex_none().size_4().when(is_current, |this| {
                    this.child(
                        Icon::new(IconName::Check)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                }))
                .child(
                    h_flex()
                        .flex_none()
                        .w(name_width)
                        .max_w(relative(0.35))
                        .min_w_0()
                        .pr(COLUMN_GAP)
                        .gap_1()
                        .child(
                            Label::new(folder_name(worktree))
                                .size(LabelSize::Small)
                                .when(worktree.worktree.is_main, |this| {
                                    this.weight(FontWeight::SEMIBOLD)
                                })
                                .truncate(),
                        )
                        .when(worktree.is_locked, |this| {
                            this.child(
                                div()
                                    .id(("worktree-locked", index))
                                    .flex_none()
                                    .child(Icon::new(IconName::Lock).size(IconSize::XSmall))
                                    .tooltip(Tooltip::text("locked")),
                            )
                        })
                        .when(worktree.is_prunable, |this| {
                            this.child(
                                div()
                                    .id(("worktree-prunable", index))
                                    .flex_none()
                                    .child(
                                        Icon::new(IconName::Warning)
                                            .size(IconSize::XSmall)
                                            .color(Color::Warning),
                                    )
                                    .tooltip(Tooltip::text("prunable")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .w(branch_width)
                        .max_w(relative(0.3))
                        .pr(COLUMN_GAP)
                        .child(
                            Label::new(branch_label(worktree))
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                )
                .child(
                    div()
                        .id(("worktree-path", index))
                        .flex_1()
                        .min_w_0()
                        .child(
                            Label::new(path_label.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                        .tooltip(Tooltip::text(path_label)),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    if event.click_count() == 2 {
                        this.open(window, cx);
                        return;
                    }
                    let modifiers = event.modifiers();
                    this.select_row(index, modifiers.shift, modifiers.secondary(cx), cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let is_selected = this.worktrees.get(index).is_some_and(|worktree| {
                            this.selection.contains(&worktree.worktree.path)
                        });
                        if !is_selected {
                            this.select_row(index, false, false, cx);
                        }
                        this.deploy_context_menu(event.position, window, cx);
                    }),
                )
                .into_any_element()
        })
        .collect()
    }
}

enum Selection {
    Keep,
    Set(Option<PathBuf>),
}

fn lines(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn ask(
    question: &str,
    confirm: &'static str,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<bool> {
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            question,
            None,
            &[confirm, "Cancel"],
            cx,
        )
    })?;
    Ok(answer.await == Ok(0))
}

impl Render for WorktreesTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_stale {
            self.reload(cx);
        }
        let error = |message: SharedString| {
            div().px_2().py_1().child(
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Error),
            )
        };
        v_flex()
            .id("git-worktrees")
            .key_context("GitWorktrees")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.move_selection(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.move_selection(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, _, cx| {
                this.select_row(0, false, false, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectLast, _, cx| {
                this.select_row(this.worktrees.len(), false, false, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.open(window, cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .child(self.render_toolbar(cx))
                    .child(if self.repository.is_some() {
                        uniform_list(
                            "worktrees-list",
                            self.worktrees.len(),
                            cx.processor(|this, range: Range<usize>, window, cx| {
                                this.render_rows(range, window, cx)
                            }),
                        )
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .track_scroll(&self.scroll_handle)
                        .into_any_element()
                    } else {
                        h_flex()
                            .flex_1()
                            .h_full()
                            .justify_center()
                            .child(Label::new("No Git repository open").color(Color::Muted))
                            .into_any_element()
                    }),
            )
            .children(self.load_error.clone().map(error))
            .children(self.mutation_error.clone().map(error))
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(Anchor::BottomLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

#[cfg(test)]
impl WorktreesTab {
    /// Folder, branch and marks of each row.
    pub(crate) fn row_labels(&self) -> Vec<String> {
        self.worktrees
            .iter()
            .map(|worktree| {
                let mut label = format!("{} {}", folder_name(worktree), branch_label(worktree));
                if self.repository_folders.contains(&worktree.worktree.path) {
                    label.push_str(" current");
                }
                if worktree.is_locked {
                    label.push_str(" locked");
                }
                if worktree.is_prunable {
                    label.push_str(" prunable");
                }
                label
            })
            .collect()
    }

    pub(crate) fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection.iter().cloned().collect()
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.mutation_error.as_ref().map(|error| error.to_string())
    }
}
