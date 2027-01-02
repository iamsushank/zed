use crate::{
    git_graph::{self, GitGraph},
    worktrees_tab::WorktreesTab,
};
use editor::{Editor, HighlightKey, actions::MoveToEnd};
use git::{
    console::{self, ConsoleKind, ConsoleLine},
    repository::LogSource,
};
use gpui::{
    Action, Anchor, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter,
    FocusHandle, Focusable, HighlightStyle, Pixels, Subscription, Task, TextStyleRefinement,
    WeakEntity, Window, actions,
};
use language::{Point, language_settings::SoftWrap};
use multi_buffer::MultiBufferRow;
use project::{
    Project,
    git_store::{GitStore, GitStoreEvent, RepositoryId},
};
use settings::CurrentLineHighlight;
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
        /// Opens another Log in a tab of the Git tool window.
        OpenLogTab,
    ]
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitToolWindowTab {
    Git,
    Log,
    /// One of the further Log tabs, by its id.
    FurtherLog(usize),
    Console,
    Worktrees,
}

/// A Log in a tab of its own, which can be closed.
struct FurtherLog {
    id: usize,
    label: SharedString,
    repo_id: RepositoryId,
    graph: Entity<GitGraph>,
}

/// The Git commands that were run, as `git::console` keeps them, in a read-only editor so that
/// their text can be selected and copied.
struct ConsoleTab {
    editor: Entity<Editor>,
    /// The ids and kinds of the lines in the editor, one for each of its rows.
    lines: Vec<(u64, ConsoleKind)>,
    local_offset: UtcOffset,
    _changes: Task<()>,
}

impl ConsoleTab {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let changes = console::changes();
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_read_only(true);
            editor.set_show_gutter(false, cx);
            editor.set_show_wrap_guides(false, cx);
            editor.set_show_indent_guides(false, cx);
            editor.set_show_edit_predictions(Some(false), window, cx);
            editor.set_current_line_highlight(Some(CurrentLineHighlight::None));
            editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_size: Some(spec_rems(12.).into()),
                ..Default::default()
            });
            editor.set_placeholder_text("Git commands run by the IDE appear here.", window, cx);
            editor
        });
        let mut this = Self {
            editor,
            lines: Vec::new(),
            local_offset: UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
            _changes: cx.spawn_in(window, async move |this, cx| {
                while changes.recv().await.is_ok() {
                    let updated = this.update_in(cx, |this, window, cx| {
                        this.read_lines(window, cx);
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }),
        };
        this.read_lines(window, cx);
        this
    }

    fn line_text(&self, line: &ConsoleLine) -> String {
        if line.kind == ConsoleKind::Command {
            let time = OffsetDateTime::from(line.time).to_offset(self.local_offset);
            format!(
                "{:02}:{:02}:{:02}  {}",
                time.hour(),
                time.minute(),
                time.second(),
                line.text
            )
        } else {
            line.text.to_string()
        }
    }

    /// Edits only the rows that changed, so that the selection and the scroll position stay.
    fn read_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lines = console::lines();
        let first_id = lines.first().map(|line| line.id);
        let dropped = first_id.map_or(self.lines.len(), |first_id| {
            self.lines.partition_point(|(id, _)| *id < first_id)
        });
        let kept = self.lines.len() - dropped;
        let added = lines.get(kept..).unwrap_or_default();
        if dropped == 0 && added.is_empty() {
            return;
        }

        let mut text = String::new();
        for (index, line) in added.iter().enumerate() {
            if kept > 0 || index > 0 {
                text.push('\n');
            }
            text.push_str(&self.line_text(line));
        }
        let follows = self.editor.update(cx, |editor, cx| {
            let last_row = editor.display_snapshot(cx).max_point().row().0;
            let scrolled = editor.scroll_position(cx).y;
            let follows = editor
                .visible_line_count()
                .is_none_or(|visible| scrolled + visible >= f64::from(last_row));
            let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
                return follows;
            };
            buffer.update(cx, |buffer, cx| {
                let end = buffer.len();
                if kept == 0 {
                    buffer.edit([(0..end, text)], None, cx);
                } else {
                    buffer.edit([(end..end, text)], None, cx);
                    if dropped > 0 {
                        let start = Point::new(dropped as u32, 0);
                        buffer.edit([(Point::zero()..start, "")], None, cx);
                    }
                }
            });
            follows
        });
        self.lines = lines.iter().map(|line| (line.id, line.kind)).collect();
        self.highlight_lines(cx);
        if follows {
            self.editor.update(cx, |editor, cx| {
                let has_selection = editor
                    .selections
                    .all::<Point>(&editor.display_snapshot(cx))
                    .iter()
                    .any(|selection| !selection.is_empty());
                if !has_selection {
                    editor.move_to_end(&MoveToEnd, window, cx);
                }
            });
        }
        cx.notify();
    }

    fn highlight_lines(&mut self, cx: &mut Context<Self>) {
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let styles = [
            (ConsoleKind::Command, colors.text),
            (ConsoleKind::Output, colors.text_muted),
            (ConsoleKind::Error, status.error),
            (ConsoleKind::Info, status.success),
        ];
        let lines = &self.lines;
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            for (key, (kind, color)) in styles.into_iter().enumerate() {
                let ranges = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, line_kind))| *line_kind == kind)
                    .map(|(row, _)| {
                        let row = MultiBufferRow(row as u32);
                        let end = Point::new(row.0, snapshot.line_len(row));
                        snapshot.anchor_before(Point::new(row.0, 0))..snapshot.anchor_after(end)
                    })
                    .collect();
                editor.highlight_text(
                    HighlightKey::ConsoleAnsiHighlight(key),
                    ranges,
                    HighlightStyle {
                        color: Some(color),
                        ..Default::default()
                    },
                    cx,
                );
            }
        });
    }
}

impl Render for ConsoleTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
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
                    .px(spec_rems(10.))
                    .child(self.editor.clone()),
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
    further_logs: Vec<FurtherLog>,
    next_log_id: usize,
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
                let repositories = this.git_store.read(cx).repositories();
                this.further_logs
                    .retain(|log| repositories.contains_key(&log.repo_id));
                if let GitToolWindowTab::FurtherLog(id) = this.active_tab
                    && this.further_log(id).is_none()
                {
                    this.active_tab = GitToolWindowTab::Log;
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
            further_logs: Vec::new(),
            next_log_id: 0,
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
            GitToolWindowTab::FurtherLog(id) => {
                if let Some(graph) = self.further_log(id) {
                    graph.focus_handle(cx).focus(window, cx);
                }
            }
            GitToolWindowTab::Console => {
                if let Some(console_tab) = &self.console_tab {
                    console_tab
                        .read(cx)
                        .editor
                        .focus_handle(cx)
                        .focus(window, cx);
                }
            }
            GitToolWindowTab::Git => {}
        }
    }

    fn further_log(&self, id: usize) -> Option<Entity<GitGraph>> {
        self.further_logs
            .iter()
            .find(|log| log.id == id)
            .map(|log| log.graph.clone())
    }

    fn open_log_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo_id) = self.active_repo_id(cx) else {
            return;
        };
        let graph = self.new_log(repo_id, LogSource::Branch("HEAD".into()), window, cx);
        self.next_log_id += 1;
        let id = self.next_log_id;
        self.further_logs.push(FurtherLog {
            id,
            label: format!("Log: Log {}", self.further_logs.len() + 1).into(),
            repo_id,
            graph,
        });
        self.set_active_tab(GitToolWindowTab::FurtherLog(id), window, cx);
    }

    fn close_log_tab(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.further_logs.retain(|log| log.id != id);
        if self.active_tab == GitToolWindowTab::FurtherLog(id) {
            self.set_active_tab(GitToolWindowTab::Log, window, cx);
        }
        cx.notify();
    }

    /// Shows a branch or tag of another repository in the tab of `graph`, which is replaced,
    /// since a Log reads one repository.
    fn show_in_repository(
        &mut self,
        graph: &Entity<GitGraph>,
        event: &git_graph::ShowInRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repository_id = event.repository_id;
        let Some(repository) = self
            .git_store
            .read(cx)
            .repositories()
            .get(&repository_id)
            .cloned()
        else {
            return;
        };
        let replacement = self.new_log(repository_id, event.log_source.clone(), window, cx);
        if let Some(log) = self.further_logs.iter_mut().find(|log| &log.graph == graph) {
            log.repo_id = repository_id;
            log.graph = replacement;
        } else {
            self.git_graph = Some((repository_id, replacement));
            // The first Log follows the active repository.
            repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
        }
        cx.notify();
    }

    fn new_log(
        &self,
        repo_id: RepositoryId,
        log_source: LogSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<GitGraph> {
        let git_store = self.git_store.clone();
        let workspace = self.workspace.clone();
        let graph = cx.new(|cx| {
            GitGraph::new_embedded(repo_id, git_store, workspace, Some(log_source), window, cx)
        });
        cx.subscribe_in(&graph, window, |this, graph, event, window, cx| {
            this.show_in_repository(graph, event, window, cx)
        })
        .detach();
        graph
    }

    /// The Log that the window shows, if it shows one.
    fn shown_log(&self) -> Option<Entity<GitGraph>> {
        match self.active_tab {
            GitToolWindowTab::Log => self.git_graph.as_ref().map(|(_, graph)| graph.clone()),
            GitToolWindowTab::FurtherLog(id) => self.further_log(id),
            _ => None,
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
        let graph = self.new_log(repo_id, LogSource::Branch("HEAD".into()), window, cx);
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
                    .children(self.further_logs.iter().map(|log| {
                        let id = log.id;
                        tool_window_tab(
                            ("git-tool-window-further-log-tab", id),
                            log.label.clone(),
                            active_tab == GitToolWindowTab::FurtherLog(id),
                            focused,
                            cx,
                        )
                        .items_center()
                        .child(
                            IconButton::new(("git-tool-window-close-log-tab", id), IconName::Close)
                                .shape(ui::IconButtonShape::Square)
                                .size(ButtonSize::None)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text("Close Tab"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.close_log_tab(id, window, cx);
                                })),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.set_active_tab(GitToolWindowTab::FurtherLog(id), window, cx);
                            },
                        ))
                    }))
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
                                                    GitToolWindowTab::Log
                                                    | GitToolWindowTab::FurtherLog(_) => {
                                                        if let Some(graph) = this.shown_log() {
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
        if let Some(graph) = self.shown_log() {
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
            GitToolWindowTab::FurtherLog(id) => div()
                .size_full()
                .children(self.further_log(id))
                .into_any_element(),
            GitToolWindowTab::Console => {
                let tab = self
                    .console_tab
                    .get_or_insert_with(|| cx.new(|cx| ConsoleTab::new(window, cx)))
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
            .on_action(cx.listener(|this, _: &OpenLogTab, window, cx| {
                this.open_log_tab(window, cx);
            }))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shelf_tests::{git, open_prepared};
    use gpui::TestAppContext;

    #[gpui::test]
    async fn the_text_of_the_console_can_be_copied(cx: &mut TestAppContext) {
        let prepare = |root: &std::path::Path| {
            git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        };
        let (_fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let (console_tab, cx) = cx.add_window_view(ConsoleTab::new);
        console::record(ConsoleKind::Info, "first line of the copy test");
        console::record(ConsoleKind::Error, "second line of the copy test");
        cx.run_until_parked();

        console_tab.update_in(cx, |console_tab, window, cx| {
            console_tab.editor.focus_handle(cx).focus(window, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.dispatch_action(editor::actions::SelectAll);
        cx.dispatch_action(editor::actions::Copy);
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("the copied text");
        assert!(copied.contains("first line of the copy test\nsecond line of the copy test"));
    }

    #[gpui::test]
    async fn further_logs_open_in_tabs_which_can_be_closed(cx: &mut TestAppContext) {
        let prepare = |root: &std::path::Path| {
            git(root, &["commit", "-q", "--allow-empty", "-m", "base"]);
        };
        let (fixture, mut cx) = open_prepared(prepare, cx).await;
        let cx = &mut cx;
        let window = fixture.workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let handle = workspace.weak_handle();
            cx.new(|cx| GitToolWindow::new(handle, project, window, cx))
        });
        window.update_in(cx, |window_, window, cx| {
            window_.open_log_tab(window, cx);
            window_.open_log_tab(window, cx);
            let labels = window_
                .further_logs
                .iter()
                .map(|log| log.label.as_ref())
                .collect::<Vec<_>>();
            assert_eq!(labels, ["Log: Log 1", "Log: Log 2"]);
            assert_eq!(window_.active_tab, GitToolWindowTab::FurtherLog(2));

            window_.close_log_tab(2, window, cx);
            assert_eq!(window_.active_tab, GitToolWindowTab::Log);
            assert_eq!(window_.further_logs.len(), 1);
        });
    }
}
