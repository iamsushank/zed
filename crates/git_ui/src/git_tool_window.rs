use crate::git_graph::{self, GitGraph};
use git::repository::{LogSource, Worktree};
use gpui::{
    Action, Anchor, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter,
    FocusHandle, Focusable, Pixels, Subscription, Task, WeakEntity, Window, actions,
};
use project::{
    Project,
    git_store::{GitStore, GitStoreEvent, RepositoryId},
};
use ui::{ContextMenu, PopoverMenu, PopoverMenuHandle, Tab, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    git_tool_window,
    [
        /// Toggles focus on the bottom Git tool window.
        ToggleFocus,
        /// Activates the Git overview tab in the Git tool window.
        ActivateGitTab,
        /// Activates the Log tab in the Git tool window.
        ActivateLogTab,
        /// Activates the Worktrees tab in the Git tool window.
        ActivateWorktreesTab,
    ]
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitToolWindowTab {
    Git,
    Log,
    Worktrees,
}

#[derive(Debug, Clone)]
enum WorktreesState {
    NotLoaded,
    Loading,
    Loaded(Vec<Worktree>),
    Error(SharedString),
}

pub fn show_commit_in_git_log(
    sha: String,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    workspace
        .update(cx, |workspace, cx| {
            if let Some(panel) = workspace.focus_panel::<GitToolWindow>(window, cx) {
                panel.update(cx, |panel, cx| {
                    panel.reveal_commit_in_log(&sha, window, cx);
                });
            }
        })
        .log_err();
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<GitToolWindow>(window, cx);
    });
    workspace.register_action(|workspace, _: &ActivateGitTab, window, cx| {
        if let Some(panel) = workspace.focus_panel::<GitToolWindow>(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.set_active_tab(GitToolWindowTab::Git, window, cx);
            });
        }
    });
    workspace.register_action(|workspace, _: &ActivateLogTab, window, cx| {
        if let Some(panel) = workspace.focus_panel::<GitToolWindow>(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.set_active_tab(GitToolWindowTab::Log, window, cx);
            });
        }
    });
    workspace.register_action(|workspace, _: &ActivateWorktreesTab, window, cx| {
        if let Some(panel) = workspace.focus_panel::<GitToolWindow>(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.set_active_tab(GitToolWindowTab::Worktrees, window, cx);
            });
        }
    });
}

pub struct GitToolWindow {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    git_store: Entity<GitStore>,
    active_tab: GitToolWindowTab,
    git_graph: Option<(RepositoryId, Entity<GitGraph>)>,
    worktrees_state: WorktreesState,
    worktrees_repo_id: Option<RepositoryId>,
    _worktrees_task: Option<Task<()>>,
    menu_handle: PopoverMenuHandle<ContextMenu>,
    height: Pixels,
    is_visible: bool,
    _subscriptions: Vec<Subscription>,
}

impl GitToolWindow {
    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            workspace.update_in(cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let workspace_handle = workspace.weak_handle();
                cx.new(|cx| Self::new(workspace_handle, project, window, cx))
            })
        })
    }

    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let git_store = project.read(cx).git_store().clone();
        let subscription = cx.subscribe(&git_store, |this, _, event, cx| match event {
            GitStoreEvent::ActiveRepositoryChanged(_)
            | GitStoreEvent::RepositoryAdded
            | GitStoreEvent::RepositoryRemoved(_) => {
                this.worktrees_state = WorktreesState::NotLoaded;
                this.worktrees_repo_id = None;
                this._worktrees_task = None;
                let active_repo_id = this
                    .git_store
                    .read(cx)
                    .active_repository()
                    .map(|repo| repo.read(cx).id);
                if this
                    .git_graph
                    .as_ref()
                    .is_some_and(|(repo_id, _)| Some(*repo_id) != active_repo_id)
                {
                    this.git_graph = None;
                }
                cx.notify();
            }
            _ => {}
        });

        Self {
            focus_handle,
            workspace,
            project,
            git_store,
            active_tab: GitToolWindowTab::Log,
            git_graph: None,
            worktrees_state: WorktreesState::NotLoaded,
            worktrees_repo_id: None,
            _worktrees_task: None,
            menu_handle: PopoverMenuHandle::default(),
            height: px(280.),
            is_visible: false,
            _subscriptions: vec![subscription],
        }
    }

    fn active_repo_id(&self, cx: &App) -> Option<RepositoryId> {
        self.git_store
            .read(cx)
            .active_repository()
            .map(|repo| repo.read(cx).id)
    }

    pub fn reveal_commit_in_log(&mut self, sha: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab != GitToolWindowTab::Log {
            self.set_active_tab(GitToolWindowTab::Log, window, cx);
        } else {
            self.ensure_active_tab_loaded(window, cx);
        }
        if let Some((_, graph)) = &self.git_graph {
            graph.update(cx, |graph, cx| {
                graph.select_commit_by_sha(sha, cx);
            });
        }
    }

    fn set_active_tab(
        &mut self,
        tab: GitToolWindowTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.ensure_active_tab_loaded(window, cx);
        cx.notify();
    }

    fn ensure_active_tab_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_visible {
            return;
        }
        match self.active_tab {
            GitToolWindowTab::Log => {
                self.ensure_git_graph(window, cx);
            }
            GitToolWindowTab::Worktrees => {
                self.ensure_worktrees_loaded(cx);
            }
            GitToolWindowTab::Git => {}
        }
    }

    fn ensure_git_graph(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<GitGraph>> {
        let repo_id = self.active_repo_id(cx)?;
        if let Some((existing_id, graph)) = &self.git_graph
            && *existing_id == repo_id
        {
            return Some(graph.clone());
        }
        let git_store = self.git_store.clone();
        let workspace = self.workspace.clone();
        let graph = cx.new(|cx| {
            GitGraph::new_embedded(
                repo_id,
                git_store,
                workspace,
                Some(LogSource::Branch("HEAD".into())),
                window,
                cx,
            )
        });
        self.git_graph = Some((repo_id, graph.clone()));
        Some(graph)
    }

    fn ensure_worktrees_loaded(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.git_store.read(cx).active_repository() else {
            self.worktrees_state = WorktreesState::Error("No repository open".into());
            self.worktrees_repo_id = None;
            return;
        };
        let repo_id = repository.read(cx).id;
        if self.worktrees_repo_id == Some(repo_id)
            && !matches!(self.worktrees_state, WorktreesState::NotLoaded)
        {
            return;
        }
        self.reload_worktrees(cx);
    }

    fn reload_worktrees(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.git_store.read(cx).active_repository() else {
            self.worktrees_state = WorktreesState::Error("No repository open".into());
            self.worktrees_repo_id = None;
            cx.notify();
            return;
        };
        let repo_id = repository.read(cx).id;
        self.worktrees_repo_id = Some(repo_id);
        self.worktrees_state = WorktreesState::Loading;
        let future = repository.update(cx, |repo, _| repo.worktrees());
        self._worktrees_task = Some(cx.spawn(async move |this, cx| {
            let result = future.await;
            this.update(cx, |this, cx| {
                if this.worktrees_repo_id != Some(repo_id) {
                    return;
                }
                this.worktrees_state = match result {
                    Ok(Ok(worktrees)) => WorktreesState::Loaded(worktrees),
                    Ok(Err(error)) => WorktreesState::Error(error.to_string().into()),
                    Err(_) => WorktreesState::Error("Failed to load worktrees".into()),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.active_tab;
        let pill = |id: &'static str,
                    label: &'static str,
                    tab: GitToolWindowTab,
                    action: Box<dyn Action>| {
            let active = active_tab == tab;
            let focus_handle = self.focus_handle.clone();
            h_flex()
                .id(id)
                .cursor_pointer()
                .px_2p5()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(if active {
                    cx.theme().colors().border_focused
                } else {
                    gpui::transparent_black()
                })
                .when(active, |this| this.bg(cx.theme().status().info_background))
                .when(!active, |this| {
                    this.hover(|style| style.bg(cx.theme().colors().element_hover))
                })
                .child(Label::new(label).color(if active { Color::Default } else { Color::Muted }))
                .tooltip(Tooltip::for_action_title_in(
                    format!("Show {label} Tab"),
                    action.as_ref(),
                    &focus_handle,
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_active_tab(tab, window, cx);
                }))
        };

        let panel = cx.weak_entity();
        h_flex()
            .h(Tab::container_height(cx))
            .w_full()
            .px_2()
            .gap_1()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .gap_1()
                    .child(pill(
                        "git-tool-window-git-tab",
                        "Git",
                        GitToolWindowTab::Git,
                        ActivateGitTab.boxed_clone(),
                    ))
                    .child(pill(
                        "git-tool-window-log-tab",
                        "Log",
                        GitToolWindowTab::Log,
                        ActivateLogTab.boxed_clone(),
                    ))
                    .child(pill(
                        "git-tool-window-worktrees-tab",
                        "Worktrees",
                        GitToolWindowTab::Worktrees,
                        ActivateWorktreesTab.boxed_clone(),
                    )),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        PopoverMenu::new("git-tool-window-menu")
                            .trigger_with_tooltip(
                                IconButton::new("git-tool-window-menu-trigger", IconName::Ellipsis)
                                    .icon_size(IconSize::Small),
                                Tooltip::text("More Actions"),
                            )
                            .with_handle(self.menu_handle.clone())
                            .menu(move |window, cx| {
                                let panel = panel.clone();
                                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                                    menu.action("Fetch", git::Fetch.boxed_clone())
                                        .action("Pull", git::Pull.boxed_clone())
                                        .action("Push", git::Push.boxed_clone())
                                        .separator()
                                        .action("Open Git Graph Tab", git_graph::Open.boxed_clone())
                                        .entry("Refresh", None, move |_, cx| {
                                            panel
                                                .update(cx, |this, cx| match this.active_tab {
                                                    GitToolWindowTab::Log => {
                                                        if let Some((_, graph)) = &this.git_graph {
                                                            graph.update(cx, |graph, cx| {
                                                                graph.refresh(cx);
                                                            });
                                                        }
                                                    }
                                                    GitToolWindowTab::Worktrees => {
                                                        this.reload_worktrees(cx);
                                                    }
                                                    GitToolWindowTab::Git => {
                                                        cx.notify();
                                                    }
                                                })
                                                .ok();
                                        })
                                }))
                            })
                            .anchor(Anchor::TopRight),
                    )
                    .child(
                        IconButton::new("hide-git-tool-window", IconName::Dash)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Hide"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::Close))),
                    ),
            )
    }

    fn render_git_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(repository) = self.git_store.read(cx).active_repository() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new("No Git repository open").color(Color::Muted))
                .into_any_element();
        };

        let repo = repository.read(cx);
        let repo_name = repo
            .work_directory_abs_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| repo.work_directory_abs_path.to_string_lossy().to_string());
        let branch_name = repo
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string())
            .unwrap_or_else(|| "Detached HEAD".to_string());
        let status_count = repo.status_summary().count;

        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Label::new(repo_name).weight(gpui::FontWeight::MEDIUM))
                    .child(Label::new(format!("on {branch_name}")).color(Color::Muted))
                    .when(status_count > 0, |this| {
                        this.child(
                            Label::new(format!("· {status_count} changed"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("git-overview-fetch", "Fetch")
                            .style(ButtonStyle::Outlined)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(git::Fetch.boxed_clone(), cx);
                            }),
                    )
                    .child(
                        Button::new("git-overview-pull", "Pull")
                            .style(ButtonStyle::Outlined)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(git::Pull.boxed_clone(), cx);
                            }),
                    )
                    .child(
                        Button::new("git-overview-push", "Push")
                            .style(ButtonStyle::Outlined)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(git::Push.boxed_clone(), cx);
                            }),
                    )
                    .child(
                        Button::new("git-overview-log", "Show Log")
                            .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_active_tab(GitToolWindowTab::Log, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_worktrees_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let body: AnyElement = match &self.worktrees_state {
            WorktreesState::NotLoaded | WorktreesState::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new("Loading worktrees…").color(Color::Muted))
                .into_any_element(),
            WorktreesState::Error(error) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new(error.clone()).color(Color::Muted))
                .into_any_element(),
            WorktreesState::Loaded(worktrees) if worktrees.is_empty() => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new("No worktrees").color(Color::Muted))
                .into_any_element(),
            WorktreesState::Loaded(worktrees) => v_flex()
                .id("git-tool-window-worktrees-list")
                .flex_1()
                .overflow_y_scroll()
                .children(worktrees.iter().enumerate().map(|(ix, worktree)| {
                    let branch_label = worktree
                        .ref_name
                        .as_deref()
                        .and_then(|name| name.strip_prefix("refs/heads/").or(Some(name)))
                        .map(|name| name.to_string())
                        .unwrap_or_else(|| worktree.sha.chars().take(7).collect::<String>());
                    let path_text = worktree.path.display().to_string();
                    h_flex()
                        .id(("git-worktree-row", ix))
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(colors.border_variant)
                        .hover(|style| style.bg(colors.element_hover))
                        .child(
                            Icon::new(IconName::GitWorktree)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(Label::new(branch_label).weight(gpui::FontWeight::MEDIUM))
                        .when(worktree.is_main, |this| {
                            this.child(
                                Label::new("main")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Accent),
                            )
                        })
                        .child(
                            Label::new(path_text)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                }))
                .into_any_element(),
        };

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .justify_between()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Label::new("Linked Worktrees")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        IconButton::new("git-worktrees-refresh", IconName::ArrowCircle)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Refresh Worktrees"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload_worktrees(cx);
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for GitToolWindow {}

impl Focusable for GitToolWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.active_tab == GitToolWindowTab::Log
            && let Some((_, graph)) = &self.git_graph
        {
            return graph.focus_handle(cx);
        }
        self.focus_handle.clone()
    }
}

impl Render for GitToolWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.project.read(cx).is_via_collab() {
            return div().into_any_element();
        }
        self.is_visible = true;

        let body: AnyElement = match self.active_tab {
            GitToolWindowTab::Git => self.render_git_overview(cx),
            GitToolWindowTab::Log => {
                if let Some(graph) = self.ensure_git_graph(window, cx) {
                    div().size_full().child(graph).into_any_element()
                } else {
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Label::new("No Git repository open").color(Color::Muted))
                        .into_any_element()
                }
            }
            GitToolWindowTab::Worktrees => {
                self.ensure_worktrees_loaded(cx);
                self.render_worktrees_tab(cx)
            }
        };

        v_flex()
            .id("git-tool-window")
            .key_context("GitToolWindow")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_tab_bar(cx))
            .child(div().flex_1().min_h_0().w_full().child(body))
            .into_any_element()
    }
}

impl Panel for GitToolWindow {
    fn persistent_name() -> &'static str {
        "GitToolWindow"
    }

    fn panel_key() -> &'static str {
        "git_tool_window"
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
            cx.notify();
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<ui::IconName> {
        Some(ui::IconName::GitBranch)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Git")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn activation_priority(&self) -> u32 {
        12
    }
}
