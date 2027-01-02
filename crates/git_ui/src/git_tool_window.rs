use crate::{
    git_graph::{self, GitGraph},
    worktrees_tab::WorktreesTab,
};
use git::{
    console::{self, ConsoleKind, ConsoleLine},
    repository::LogSource,
};
use gpui::{
    Action, Anchor, AnyElement, App, AsyncWindowContext, Context, Empty, Entity, EventEmitter,
    FocusHandle, Focusable, FollowMode, ListAlignment, ListState, Pixels, Subscription, Task,
    WeakEntity, Window, actions, list,
};
use project::{
    Project,
    git_store::{GitStore, GitStoreEvent, RepositoryId},
};
use time::{OffsetDateTime, UtcOffset};
use ui::{ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{
        DockPosition, Panel, PanelEvent, tool_window_actions, tool_window_header,
        tool_window_hide_button, tool_window_options_button, tool_window_tab,
    },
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
        /// Activates the Console tab in the Git tool window.
        ActivateConsoleTab,
        /// Activates the Worktrees tab in the Git tool window.
        ActivateWorktreesTab,
    ]
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitToolWindowTab {
    Git,
    Log,
    Console,
    Worktrees,
}

/// The Git commands that were run, as `git::console` keeps them.
struct ConsoleTab {
    lines: Vec<ConsoleLine>,
    list: ListState,
    local_offset: UtcOffset,
    _changes: Task<()>,
}

impl ConsoleTab {
    fn new(cx: &mut Context<Self>) -> Self {
        let changes = console::changes();
        let list = ListState::new(0, ListAlignment::Top, px(256.));
        list.set_follow_mode(FollowMode::Tail);
        let mut this = Self {
            lines: Vec::new(),
            list,
            local_offset: UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
            _changes: cx.spawn(async move |this, cx| {
                while changes.recv().await.is_ok() {
                    let updated = this.update(cx, |this, cx| {
                        this.read_lines();
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }),
        };
        this.read_lines();
        this
    }

    /// Replaces only the rows that changed, so that the scroll position stays.
    fn read_lines(&mut self) {
        let lines = console::lines();
        let first_id = lines.first().map(|line| line.id);
        let dropped = first_id.map_or(self.lines.len(), |first_id| {
            self.lines.partition_point(|line| line.id < first_id)
        });
        self.list.splice(0..dropped, 0);
        let kept = self.lines.len() - dropped;
        self.list
            .splice(kept..kept, lines.len().saturating_sub(kept));
        self.lines = lines;
    }

    fn render_line(&self, index: usize, cx: &App) -> AnyElement {
        let Some(line) = self.lines.get(index) else {
            return Empty.into_any_element();
        };
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let color = match line.kind {
            ConsoleKind::Command => colors.text,
            ConsoleKind::Output => colors.text_muted,
            ConsoleKind::Error => status.error,
            ConsoleKind::Info => status.success,
        };
        h_flex()
            .w_full()
            .px(spec_rems(10.))
            .items_start()
            .gap(spec_rems(8.))
            .text_color(color)
            .when(line.kind == ConsoleKind::Command, |this| {
                let time = OffsetDateTime::from(line.time).to_offset(self.local_offset);
                this.pt(spec_rems(4.)).child(
                    div()
                        .flex_none()
                        .text_color(colors.text_placeholder)
                        .child(format!(
                            "{:02}:{:02}:{:02}",
                            time.hour(),
                            time.minute(),
                            time.second()
                        )),
                )
            })
            .child(div().flex_1().min_w_0().child(line.text.clone()))
            .into_any_element()
    }
}

impl Render for ConsoleTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let content = if self.lines.is_empty() {
            div()
                .px(spec_rems(10.))
                .text_color(colors.text_muted)
                .child("Git commands run by the IDE appear here.")
                .into_any_element()
        } else {
            list(
                self.list.clone(),
                cx.processor(|this, index, _, cx| this.render_line(index, cx)),
            )
            .size_full()
            .into_any_element()
        };
        h_flex()
            .size_full()
            .child(
                v_flex()
                    .w(spec_rems(28.))
                    .flex_none()
                    .h_full()
                    .pt(spec_rems(4.))
                    .items_center()
                    .border_r_1()
                    .border_color(colors.border_variant)
                    .child(
                        IconButton::new("git-console-clear", IconName::Trash)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Clear All"))
                            .on_click(|_, _, _| console::clear()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .py(spec_rems(6.))
                    .font_buffer(cx)
                    .text_size(spec_rems(12.))
                    .line_height(spec_rems(18.))
                    .child(content),
            )
    }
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
    workspace.register_action(|workspace, _: &ActivateConsoleTab, window, cx| {
        if let Some(panel) = workspace.focus_panel::<GitToolWindow>(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.set_active_tab(GitToolWindowTab::Console, window, cx);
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
    worktrees_tab: Option<Entity<WorktreesTab>>,
    console_tab: Option<Entity<ConsoleTab>>,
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
            worktrees_tab: None,
            console_tab: None,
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
                self.worktrees_tab(cx).update(cx, |tab, cx| {
                    tab.mark_stale(cx);
                    tab.focus_handle(cx).focus(window, cx);
                });
            }
            GitToolWindowTab::Git | GitToolWindowTab::Console => {}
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

    pub(crate) fn worktrees_tab(&mut self, cx: &mut Context<Self>) -> Entity<WorktreesTab> {
        self.worktrees_tab
            .get_or_insert_with(|| {
                let project = self.project.clone();
                let workspace = self.workspace.clone();
                cx.new(|cx| WorktreesTab::new(project, workspace, cx))
            })
            .clone()
    }

    fn render_tab_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.active_tab;
        let focused = self.focus_handle.contains_focused(window, cx);
        let pill = |id: &'static str,
                    label: &'static str,
                    tab: GitToolWindowTab,
                    action: Box<dyn Action>| {
            let focus_handle = self.focus_handle.clone();
            tool_window_tab(id, label, active_tab == tab, focused, cx)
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
        tool_window_header()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .gap(spec_rems(2.))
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
                        "git-tool-window-console-tab",
                        "Console",
                        GitToolWindowTab::Console,
                        ActivateConsoleTab.boxed_clone(),
                    ))
                    .child(pill(
                        "git-tool-window-worktrees-tab",
                        "Worktrees",
                        GitToolWindowTab::Worktrees,
                        ActivateWorktreesTab.boxed_clone(),
                    )),
            )
            .child(
                tool_window_actions(focused || self.menu_handle.is_deployed())
                    .child(
                        PopoverMenu::new("git-tool-window-menu")
                            .trigger_with_tooltip(
                                tool_window_options_button("git-tool-window-menu-trigger"),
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
                                                        this.worktrees_tab(cx)
                                                            .update(cx, |tab, cx| {
                                                                tab.mark_stale(cx)
                                                            });
                                                    }
                                                    GitToolWindowTab::Git
                                                    | GitToolWindowTab::Console => {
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
                        tool_window_hide_button("hide-git-tool-window")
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
}

impl EventEmitter<PanelEvent> for GitToolWindow {}

impl Focusable for GitToolWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.active_tab == GitToolWindowTab::Log
            && let Some((_, graph)) = &self.git_graph
        {
            return graph.focus_handle(cx);
        }
        if self.active_tab == GitToolWindowTab::Worktrees
            && let Some(tab) = &self.worktrees_tab
        {
            return tab.focus_handle(cx);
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
            GitToolWindowTab::Console => {
                let tab = self
                    .console_tab
                    .get_or_insert_with(|| cx.new(ConsoleTab::new))
                    .clone();
                div().size_full().child(tab).into_any_element()
            }
            GitToolWindowTab::Worktrees => {
                let tab = self.worktrees_tab(cx);
                div().size_full().child(tab).into_any_element()
            }
        };

        v_flex()
            .id("git-tool-window")
            .key_context("GitToolWindow")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_tab_bar(window, cx))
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

    fn tool_window() -> workspace::dock::ToolWindow {
        workspace::dock::ToolWindow::new("Git", ui::IconName::GitBranch, 50.)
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
