//! The files of the repository as they were in one commit.

use crate::{
    commit_view::{GitBlob, build_buffer, worktree_id_for_repo_path},
    git_graph::open_or_reuse_graph,
};
use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent};
use git::{Oid, repository::LogSource, repository::RepoPath};
use gpui::{
    AnyElement, App, AsyncWindowContext, ClipboardItem, Context, DismissEvent, Entity,
    EventEmitter, FocusHandle, Focusable, MouseDownEvent, Pixels, Point, ScrollStrategy,
    SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, anchored,
    deferred, uniform_list,
};
use language::{Capability, LanguageRegistry};
use project::git_store::Repository;
use std::{collections::BTreeMap, collections::HashSet, sync::Arc};
use ui::{
    ContextMenu, FloatingSurface as _, ListItem, ListItemSpacing, Tooltip, prelude::*, spec_rems,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

#[derive(Debug, PartialEq, Eq)]
struct Node {
    name: SharedString,
    path: RepoPath,
    is_directory: bool,
    /// Directories first, each group by name.
    children: Vec<usize>,
}

#[derive(Default, Debug)]
pub(crate) struct Tree {
    nodes: Vec<Node>,
    roots: Vec<usize>,
}

#[derive(Default)]
struct Directory<'a> {
    directories: BTreeMap<&'a str, Directory<'a>>,
    files: BTreeMap<&'a str, &'a RepoPath>,
}

impl Tree {
    fn new(files: &[RepoPath]) -> Self {
        let mut root = Directory::default();
        for path in files {
            let mut directory = &mut root;
            let mut components = path.as_unix_str().split('/').peekable();
            while let Some(component) = components.next() {
                if components.peek().is_some() {
                    directory = directory.directories.entry(component).or_default();
                } else {
                    directory.files.insert(component, path);
                }
            }
        }
        let mut tree = Self::default();
        tree.roots = tree.add(&root, "");
        tree
    }

    fn add(&mut self, directory: &Directory, prefix: &str) -> Vec<usize> {
        let mut added = Vec::new();
        for (name, child) in &directory.directories {
            let path = format!("{prefix}{name}");
            let children = self.add(child, &format!("{path}/"));
            let Some(path) = RepoPath::new(&path).log_err() else {
                continue;
            };
            added.push(self.nodes.len());
            self.nodes.push(Node {
                name: name.to_string().into(),
                path,
                is_directory: true,
                children,
            });
        }
        for (name, path) in &directory.files {
            added.push(self.nodes.len());
            self.nodes.push(Node {
                name: name.to_string().into(),
                path: (*path).clone(),
                is_directory: false,
                children: Vec::new(),
            });
        }
        added
    }

    /// The nodes in the order of the list, each with its depth. With a query, the matching files
    /// without their directories.
    fn rows(&self, expanded: &HashSet<usize>, query: &str) -> Vec<(usize, usize)> {
        if !query.is_empty() {
            let query = query.to_lowercase();
            return self
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| {
                    !node.is_directory && node.path.as_unix_str().to_lowercase().contains(&query)
                })
                .map(|(index, _)| (index, 0))
                .collect();
        }
        let mut rows = Vec::new();
        let mut pending = self
            .roots
            .iter()
            .rev()
            .map(|&index| (index, 0))
            .collect::<Vec<_>>();
        while let Some((index, depth)) = pending.pop() {
            rows.push((index, depth));
            if expanded.contains(&index)
                && let Some(node) = self.nodes.get(index)
            {
                pending.extend(node.children.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
        rows
    }
}

enum Files {
    Loading,
    Loaded(Arc<Tree>),
    Failed(SharedString),
}

pub(crate) struct RevisionBrowser {
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    commit: Oid,
    files: Files,
    expanded: HashSet<usize>,
    /// Kept up to date with the expanded directories and the search, not made for each frame.
    rows: Vec<(usize, usize)>,
    selected: Option<usize>,
    pub(crate) search: Entity<Editor>,
    preview: Option<(usize, Result<Entity<Editor>, SharedString>)>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _load: Task<()>,
    _preview_load: Task<()>,
    _subscription: Subscription,
}

impl RevisionBrowser {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        repository: Entity<Repository>,
        commit: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search repository files", window, cx);
            editor
        });
        let subscription = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.update_rows(cx);
            }
        });
        let files = repository.update(cx, |repository, _| repository.revision_files(commit));
        let load = cx.spawn(async move |this, cx| {
            let tree = cx
                .background_spawn(async move { anyhow::Ok(Arc::new(Tree::new(&files.await??))) })
                .await;
            this.update(cx, |this, cx| {
                this.files = match tree {
                    Ok(tree) => Files::Loaded(tree),
                    Err(error) => Files::Failed(error.to_string().into()),
                };
                this.update_rows(cx);
            })
            .log_err();
        });
        Self {
            workspace,
            repository,
            commit,
            files: Files::Loading,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            search,
            preview: None,
            context_menu: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _load: load,
            _preview_load: Task::ready(()),
            _subscription: subscription,
        }
    }

    /// The names in the list.
    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<SharedString> {
        self.rows
            .iter()
            .filter_map(|(index, _)| Some(self.node(*index)?.name.clone()))
            .collect()
    }

    fn tree(&self) -> Option<&Arc<Tree>> {
        match &self.files {
            Files::Loaded(tree) => Some(tree),
            Files::Loading | Files::Failed(_) => None,
        }
    }

    fn node(&self, index: usize) -> Option<&Node> {
        self.tree()?.nodes.get(index)
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).text(cx);
        self.rows = self
            .tree()
            .map(|tree| tree.rows(&self.expanded, query.trim()))
            .unwrap_or_default();
        cx.notify();
    }

    /// Opens or closes a directory, or shows a file beside the list.
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(is_directory) = self.node(index).map(|node| node.is_directory) else {
            return;
        };
        self.selected = Some(index);
        if is_directory {
            if !self.expanded.remove(&index) {
                self.expanded.insert(index);
            }
            self.update_rows(cx);
        } else {
            self.show_preview(index, window, cx);
            cx.notify();
        }
    }

    fn move_selection(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        let position = self
            .selected
            .and_then(|selected| self.rows.iter().position(|(index, _)| *index == selected));
        let next = match position {
            Some(position) => position
                .saturating_add_signed(offset)
                .min(self.rows.len().saturating_sub(1)),
            None => 0,
        };
        let Some(&(index, _)) = self.rows.get(next) else {
            return;
        };
        self.selected = Some(index);
        self.scroll_handle
            .scroll_to_item(next, ScrollStrategy::Nearest);
        if self.node(index).is_some_and(|node| !node.is_directory) {
            self.show_preview(index, window, cx);
        }
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        match self.node(index).map(|node| node.is_directory) {
            Some(true) => self.choose(index, window, cx),
            Some(false) => self.open_in_editor(index, window, cx),
            None => {}
        }
    }

    /// The text of a file of the commit in a buffer that cannot be edited.
    fn load_buffer(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Entity<language::Buffer>>>> {
        let node = self.node(index)?;
        let path = node.path.clone();
        let display_name = format!("{} - {}", self.commit.display_short(), node.name);
        let workspace = self.workspace.upgrade()?;
        let project = workspace.read(cx).project().clone();
        let languages: Arc<LanguageRegistry> = project.read(cx).languages().clone();
        let worktree_id =
            worktree_id_for_repo_path(self.repository.read(cx), project.read(cx), &path, cx)?;
        let commit = self.commit;
        let content = self.repository.update(cx, |repository, cx| {
            repository.load_file_at_revision(commit, path.clone(), cx)
        });
        Some(
            cx.spawn_in(window, async move |_, cx: &mut AsyncWindowContext| {
                let text = content
                    .await?
                    .context("This file cannot be shown, because it is not text")?;
                let blob = Arc::new(GitBlob {
                    path,
                    worktree_id,
                    is_deleted: false,
                    is_binary: false,
                    display_name,
                });
                let buffer = build_buffer(text, blob, &languages, cx).await?;
                cx.update(|_, cx| {
                    buffer.update(cx, |buffer, cx| buffer.set_capability(Capability::Read, cx))
                })?;
                Ok(buffer)
            }),
        )
    }

    fn show_preview(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .preview
            .as_ref()
            .is_some_and(|(shown, _)| *shown == index)
        {
            return;
        }
        self.preview = None;
        let Some(buffer) = self.load_buffer(index, window, cx) else {
            return;
        };
        self._preview_load = cx.spawn_in(window, async move |this, cx| {
            let buffer = buffer.await;
            this.update_in(cx, |this, window, cx| {
                let editor = buffer
                    .map(|buffer| {
                        cx.new(|cx| {
                            let mut editor = Editor::for_buffer(buffer, None, window, cx);
                            editor.set_read_only(true);
                            editor
                        })
                    })
                    .map_err(|error| error.to_string().into());
                this.preview = Some((index, editor));
                cx.notify();
            })
            .log_err();
        });
    }

    fn open_in_editor(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(buffer) = self.load_buffer(index, window, cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let buffer = buffer.await?;
            // The dialog goes first, as it would otherwise keep the focus from the new tab.
            this.update(cx, |_, cx| cx.emit(DismissEvent))?;
            workspace.update_in(cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let editor = cx.new(|cx| {
                    let mut editor = Editor::for_buffer(buffer, Some(project), window, cx);
                    editor.set_read_only(true);
                    editor
                });
                workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn show_history(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.node(index).map(|node| node.path.clone()) else {
            return;
        };
        let repository = self.repository.read(cx).id;
        let workspace = self.workspace.clone();
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let git_store = workspace.project().read(cx).git_store().clone();
                    open_or_reuse_graph(
                        workspace,
                        repository,
                        git_store,
                        LogSource::Path(path),
                        None,
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }

    fn deploy_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.node(index) else {
            return;
        };
        let path = node.path.as_unix_str().to_string();
        let is_directory = node.is_directory;
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let open = this.clone();
            let history = this.clone();
            menu.item(
                ui::ContextMenuEntry::new("Open Revision in Editor")
                    .disabled(is_directory)
                    .handler(move |window, cx| {
                        open.update(cx, |this, cx| this.open_in_editor(index, window, cx))
                            .log_err();
                    }),
            )
            .entry("Copy Path", None, move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
            })
            .entry("Show History", None, move |window, cx| {
                history
                    .update(cx, |this, cx| this.show_history(index, window, cx))
                    .log_err();
            })
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                this.context_menu = None;
                window.focus(&this.focus_handle, cx);
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let &(index, depth) = self.rows.get(row)?;
        let node = self.node(index)?;
        let is_flat = !self.search.read(cx).text(cx).trim().is_empty();
        let icon = if !node.is_directory {
            IconName::File
        } else if self.expanded.contains(&index) {
            IconName::FolderOpen
        } else {
            IconName::Folder
        };
        let directory = is_flat
            .then(|| {
                let path = node.path.as_unix_str();
                path.rsplit_once('/')
                    .map(|(directory, _)| directory.to_string())
            })
            .flatten();
        Some(
            ListItem::new(("revision-file", index))
                .spacing(ListItemSpacing::Dense)
                .indent_level(depth)
                .indent_step_size(px(16.))
                .toggle_state(self.selected == Some(index))
                .start_slot(Icon::new(icon).size(IconSize::Medium).color(Color::Muted))
                .child(
                    h_flex()
                        .debug_selector(|| format!("revision-{}", node.path.as_unix_str()))
                        .gap_1p5()
                        .child(Label::new(node.name.clone()))
                        .children(directory.map(|directory| {
                            Label::new(directory)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                        })),
                )
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        let is_directory = this.node(index).is_some_and(|node| node.is_directory);
                        if event.click_count() >= 2 && !is_directory {
                            this.open_in_editor(index, window, cx);
                        } else {
                            this.choose(index, window, cx);
                            window.focus(&this.focus_handle, cx);
                        }
                    }),
                )
                .on_secondary_mouse_down(cx.listener(
                    move |this, event: &MouseDownEvent, window, cx| {
                        this.selected = Some(index);
                        this.deploy_context_menu(index, event.position, window, cx);
                        cx.stop_propagation();
                    },
                )),
        )
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: SharedString| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Label::new(text).color(Color::Muted))
                .into_any_element()
        };
        let Some((index, editor)) = &self.preview else {
            return message("Select a file to view its repository version".into());
        };
        let index = *index;
        match editor {
            Err(error) => message(error.clone()),
            Ok(editor) => {
                v_flex()
                    .size_full()
                    .child(
                        h_flex()
                            .flex_none()
                            .justify_between()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(cx.theme().colors().border)
                            .children(self.node(index).map(|node| {
                                Label::new(node.path.as_unix_str().to_string()).truncate()
                            }))
                            .child(
                                IconButton::new("open-revision", IconName::ArrowUpRight)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text("Open Revision in Editor"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_in_editor(index, window, cx)
                                    })),
                            ),
                    )
                    .child(div().flex_1().min_h_0().child(editor.clone()))
                    .into_any_element()
            }
        }
    }
}

impl EventEmitter<DismissEvent> for RevisionBrowser {}
impl ModalView for RevisionBrowser {}

impl Focusable for RevisionBrowser {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for RevisionBrowser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = (viewport.width * 0.9).min(px(1000.));
        let height = (viewport.height * 0.7).min(px(640.));
        let list = match &self.files {
            Files::Loading => Label::new("Loading…")
                .color(Color::Muted)
                .into_any_element(),
            Files::Failed(error) => Label::new(error.clone())
                .color(Color::Error)
                .into_any_element(),
            Files::Loaded(_) => uniform_list(
                "revision-files",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.filter_map(|row| this.render_row(row, cx)).collect()
                }),
            )
            .track_scroll(&self.scroll_handle)
            .size_full()
            .into_any_element(),
        };
        v_flex()
            .dialog_surface(cx)
            .w(width)
            .track_focus(&self.focus_handle)
            .key_context("GitRevisionBrowser menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.move_selection(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.move_selection(1, window, cx)
            }))
            .child(ui::dialog_title_bar(format!(
                "Repository at {}",
                self.commit.display_short()
            )))
            .child(
                ui::dialog_body()
                    .child(ui::dialog_field(cx).child(self.search.clone()))
                    .child(
                        h_flex()
                            .h(height)
                            .w_full()
                            .items_stretch()
                            .child(div().w(spec_rems(300.)).flex_none().h_full().child(list))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .border_l_1()
                                    .border_color(cx.theme().colors().border)
                                    .child(self.render_preview(cx)),
                            ),
                    ),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(anchored().position(*position).child(menu.clone())).with_priority(1)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_come_before_files() {
        let files = ["b", "a/z", "a/b/c"]
            .into_iter()
            .filter_map(|path| RepoPath::new(path).ok())
            .collect::<Vec<_>>();
        let tree = Tree::new(&files);
        let names = |expanded: &HashSet<usize>, query: &str| {
            tree.rows(expanded, query)
                .into_iter()
                .filter_map(|(index, depth)| Some((tree.nodes.get(index)?.name.to_string(), depth)))
                .collect::<Vec<_>>()
        };
        let row = |name: &str, depth| (name.to_string(), depth);
        assert_eq!(names(&HashSet::new(), ""), [row("a", 0), row("b", 0)]);
        let all = (0..tree.nodes.len()).collect();
        assert_eq!(
            names(&all, ""),
            [
                row("a", 0),
                row("b", 1),
                row("c", 2),
                row("z", 1),
                row("b", 0)
            ]
        );
        assert_eq!(names(&HashSet::new(), "A/"), [row("c", 0), row("z", 0)]);
    }
}
