use std::collections::{HashMap, HashSet};

use anyhow::Context as _;
use db::kvp::KeyValueStore;
use debugger_ui::debugger_panel::DebugPanel;
use docker::{DockerTree, DockerTreeEvent};
use gpui::{
    Action, AnyWindowHandle, App, AsyncWindowContext, ClickEvent, Context, DismissEvent, Entity,
    EntityId, EventEmitter, FocusHandle, Focusable, MouseDownEvent, Pixels, Point, ScrollHandle,
    Subscription, Task, WeakEntity, Window, actions, anchored, deferred, px,
};
use project::Project;
use run_configurations::{RunConfigurationType, config_icon};
use search::{BufferSearchBar, buffer_search::Deploy as DeployBufferSearch};
use serde::{Deserialize, Serialize};
use terminal::{TaskStatus, Terminal};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use test_runner::{TestFramework, TestRunnerPanel};
use ui::{
    Button, ButtonStyle, ContextMenu, Icon, IconButton, IconName, IconSize, Label, LabelCommon,
    LabelSize, ListItem, ListItemSpacing, Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    ToolbarItemView as _, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    item::ItemHandle,
};

use crate::model::{
    ServiceConfig, ServiceConfigNode, ServiceNodeKey, ServiceOrder, ServiceSession, ServiceStatus,
    ServiceTree, ServiceTypeGroup, SessionKind, VisibleServiceRow, build_tree,
};

actions!(
    services_panel,
    [
        /// Toggles focus on the Services tool window.
        ToggleFocus,
        /// Runs or reruns the selected service configuration.
        RunSelected,
        /// Debugs the selected service configuration.
        DebugSelected,
        /// Stops the selected running service session or group.
        StopSelected,
        /// Opens the Edit Configurations dialog for the selected service.
        EditConfiguration,
        /// Activates the selected service row (runs or focuses its output).
        ActivateSelected,
        /// Expands all groups and configurations in the Services tree.
        ExpandAll,
        /// Collapses all groups and configurations in the Services tree.
        CollapseAll,
        /// Toggles grouping configurations by type.
        ToggleGroupByType,
        /// Refreshes the list of run configurations and sessions.
        Refresh,
    ]
);

const SERVICES_PANEL_KEY: &str = "ServicesPanel";
const DEFAULT_PANEL_HEIGHT: f32 = 240.;
const TREE_PANEL_WIDTH: f32 = 280.;
const TREE_INDENT_STEP: f32 = 12.;

pub fn init(cx: &mut App) {
    docker::init(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<ServicesPanel>(window, cx);
        });
    })
    .detach();
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SerializedServicesPanel {
    group_by_type: Option<bool>,
}

type TestRunsFingerprint = Vec<(u64, bool, Option<i32>)>;

pub struct ServicesPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    height: Pixels,
    is_visible: bool,
    group_by_type: bool,
    collapsed_types: HashSet<RunConfigurationType>,
    collapsed_configs: HashSet<String>,
    selected_key: Option<ServiceNodeKey>,
    configs: Vec<ServiceConfig>,
    sessions: Vec<ServiceSession>,
    order: ServiceOrder,
    tree: ServiceTree,
    docker_tree: Entity<DockerTree>,
    tree_scroll_handle: ScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    next_session_seq: u64,
    session_seqs: HashMap<String, u64>,
    terminal_handles: HashMap<u64, WeakEntity<Terminal>>,
    terminal_exit_codes: HashMap<u64, Option<i32>>,
    terminal_exit_tasks: HashMap<u64, Task<()>>,
    test_run_summaries: HashMap<u64, String>,
    last_test_runs_fingerprint: TestRunsFingerprint,
    debug_panel_observer: Option<Subscription>,
    test_runner_observer: Option<Subscription>,
    terminal_panel_observer: Option<Subscription>,
    window_handle: AnyWindowHandle,
    /// A second view of the selected terminal, alive only while this panel shows it.
    output_view: Option<Entity<TerminalView>>,
    output_search_bar: Option<Entity<BufferSearchBar>>,
    output_view_sync_task: Task<()>,
    dock_observers: Vec<Subscription>,
    center_pane_observers: HashMap<EntityId, Subscription>,
    config_refresh_task: Task<()>,
    session_refresh_task: Task<()>,
    full_refresh_task: Task<()>,
    pending_serialization: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ServicesPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        let serialized_panel = match workspace
            .read_with(&cx, |workspace, _| Self::serialization_key(workspace))
            .ok()
            .flatten()
        {
            Some(serialization_key) => {
                let kvp = cx.update(|_, cx| KeyValueStore::global(cx))?;
                cx.background_spawn(async move { kvp.read_kvp(&serialization_key) })
                    .await
                    .context("loading services panel")
                    .log_err()
                    .flatten()
                    .map(|panel| serde_json::from_str::<SerializedServicesPanel>(&panel))
                    .transpose()
                    .log_err()
                    .flatten()
            }
            None => None,
        };

        workspace.update_in(&mut cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let workspace_handle = workspace.weak_handle();
            cx.new(|cx| {
                Self::new(
                    workspace_handle,
                    project,
                    serialized_panel.as_ref(),
                    window,
                    cx,
                )
            })
        })
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        serialized: Option<&SerializedServicesPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let group_by_type = serialized
            .and_then(|state| state.group_by_type)
            .unwrap_or(true);
        let order = ServiceOrder::new();
        let tree = build_tree(&[], &[], &order);

        let mut subscriptions =
            vec![cx.observe_self(|this, cx| this.schedule_output_view_sync(cx))];
        if let Some(workspace_entity) = workspace.upgrade() {
            subscriptions.push(
                cx.subscribe(&workspace_entity, |this, _, event, cx| match event {
                    workspace::Event::ItemAdded { .. } | workspace::Event::ItemRemoved { .. } => {
                        this.schedule_session_refresh(cx);
                    }
                    workspace::Event::PaneAdded(_)
                    | workspace::Event::PaneRemoved
                    | workspace::Event::ActiveItemChanged => this.schedule_output_view_sync(cx),
                    _ => {}
                }),
            );
        }

        let docker_tree =
            cx.new(|cx| DockerTree::new(workspace.clone(), project.clone(), window, cx));
        subscriptions.push(cx.subscribe(
            &docker_tree,
            |this, docker_tree, _: &DockerTreeEvent, cx| {
                if docker_tree.read(cx).has_selection() {
                    this.selected_key = None;
                }
                cx.notify();
            },
        ));

        let mut panel = Self {
            focus_handle,
            workspace,
            project,
            height: px(DEFAULT_PANEL_HEIGHT),
            is_visible: false,
            group_by_type,
            collapsed_types: HashSet::new(),
            collapsed_configs: HashSet::new(),
            selected_key: None,
            configs: Vec::new(),
            sessions: Vec::new(),
            order,
            tree,
            docker_tree,
            tree_scroll_handle: ScrollHandle::new(),
            context_menu: None,
            next_session_seq: 1,
            session_seqs: HashMap::new(),
            terminal_handles: HashMap::new(),
            terminal_exit_codes: HashMap::new(),
            terminal_exit_tasks: HashMap::new(),
            test_run_summaries: HashMap::new(),
            last_test_runs_fingerprint: Vec::new(),
            debug_panel_observer: None,
            test_runner_observer: None,
            terminal_panel_observer: None,
            window_handle: window.window_handle(),
            output_view: None,
            output_search_bar: None,
            output_view_sync_task: Task::ready(()),
            dock_observers: Vec::new(),
            center_pane_observers: HashMap::new(),
            config_refresh_task: Task::ready(()),
            session_refresh_task: Task::ready(()),
            full_refresh_task: Task::ready(()),
            pending_serialization: Task::ready(()),
            _subscriptions: subscriptions,
        };
        panel.schedule_session_refresh(cx);
        panel
    }

    fn serialization_key(workspace: &Workspace) -> Option<String> {
        workspace
            .database_id()
            .map(|id| i64::from(id).to_string())
            .or_else(|| workspace.session_id())
            .map(|id| format!("{SERVICES_PANEL_KEY}-{id:?}"))
    }

    fn serialize(&mut self, cx: &mut Context<Self>) {
        let Some(serialization_key) = self
            .workspace
            .read_with(cx, |workspace, _| Self::serialization_key(workspace))
            .ok()
            .flatten()
        else {
            return;
        };
        let state = SerializedServicesPanel {
            group_by_type: Some(self.group_by_type),
        };
        let kvp = KeyValueStore::global(cx);
        self.pending_serialization = cx.background_spawn(async move {
            let result: anyhow::Result<()> = async {
                kvp.write_kvp(serialization_key, serde_json::to_string(&state)?)
                    .await?;
                Ok(())
            }
            .await;
            result.log_err();
        });
    }

    // Defer refreshes to a fresh foreground turn because callers like `set_active`
    // and workspace item events can run while the `Workspace` entity is borrowed.
    fn schedule_session_refresh(&mut self, cx: &mut Context<Self>) {
        self.session_refresh_task = cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| {
                this.ensure_panel_observers(cx);
                if this.is_visible {
                    this.refresh_sessions(cx);
                }
            })
            .log_err();
        });
    }

    fn schedule_full_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.full_refresh_task = cx.spawn_in(window, async move |this, cx| {
            this.update_in(cx, |this, window, cx| {
                this.ensure_panel_observers(cx);
                this.refresh_configurations(window, cx);
                this.refresh_sessions(cx);
            })
            .log_err();
        });
    }

    fn ensure_panel_observers(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        if self.dock_observers.is_empty() {
            let docks = workspace.read(cx).all_docks().map(Entity::clone);
            self.dock_observers = docks
                .iter()
                .map(|dock| cx.observe(dock, |this, _, cx| this.schedule_output_view_sync(cx)))
                .collect();
        }
        if self.terminal_panel_observer.is_none()
            && let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx)
        {
            self.terminal_panel_observer = Some(cx.observe(&terminal_panel, |this, _, cx| {
                if this.is_visible {
                    this.schedule_session_refresh(cx);
                }
            }));
        }
        if self.debug_panel_observer.is_none()
            && let Some(debug_panel) = workspace.read(cx).panel::<DebugPanel>(cx)
        {
            self.debug_panel_observer = Some(cx.observe(&debug_panel, |this, _, cx| {
                if this.is_visible {
                    this.schedule_session_refresh(cx);
                }
            }));
        }
        if self.test_runner_observer.is_none()
            && let Some(test_runner_panel) = workspace.read(cx).panel::<TestRunnerPanel>(cx)
        {
            self.test_runner_observer = Some(cx.observe(&test_runner_panel, |this, panel, cx| {
                if !this.is_visible {
                    return;
                }
                let fingerprint: TestRunsFingerprint = panel
                    .read(cx)
                    .runs()
                    .iter()
                    .map(|run| (run.id, run.running, run.exit_code))
                    .collect();
                if fingerprint != this.last_test_runs_fingerprint {
                    this.schedule_session_refresh(cx);
                }
            }));
        }
    }

    // Deferred for the same reason as session refreshes: the `Workspace` may be borrowed now.
    fn schedule_output_view_sync(&mut self, cx: &mut Context<Self>) {
        if !self.is_visible && self.output_view.is_none() {
            return;
        }
        let window_handle = self.window_handle;
        self.output_view_sync_task = cx.spawn(async move |this, cx| {
            window_handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.sync_output_view(window, cx))
                })
                .and_then(|result| result)
                .log_err();
        });
    }

    fn sync_output_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let selected_terminal = self.selected_terminal().filter(|_| self.is_visible);
        if selected_terminal.is_some() {
            self.observe_center_panes(&workspace, cx);
        }
        let wanted_terminal = selected_terminal
            .filter(|terminal| !Self::is_shown_elsewhere(terminal, workspace.read(cx), cx));
        let viewed_terminal = self
            .output_view
            .as_ref()
            .map(|view| view.read(cx).terminal());
        if wanted_terminal.as_ref() == viewed_terminal {
            return;
        }

        self.discard_output_view(window, cx);
        if let Some(terminal) = wanted_terminal {
            let workspace = self.workspace.clone();
            let project = self.project.downgrade();
            self.output_view = Some(cx.new(|cx| {
                TerminalView::new(terminal, workspace, None, project, window, cx)
                    .as_secondary_view()
            }));
        }
        cx.notify();
    }

    fn discard_output_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.output_view.take() else {
            return;
        };
        let view_had_focus = view.focus_handle(cx).contains_focused(window, cx);
        let search_had_focus = self
            .output_search_bar
            .take()
            .is_some_and(|search_bar| search_bar.focus_handle(cx).contains_focused(window, cx));
        if view_had_focus {
            // The dropped view never hears that it lost focus, so tell the process here.
            view.read(cx)
                .terminal()
                .clone()
                .update(cx, |terminal, _| terminal.focus_out());
        }
        if (view_had_focus || search_had_focus) && self.is_visible {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn observe_center_panes(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        let panes = workspace.read(cx).panes().to_vec();
        self.center_pane_observers
            .retain(|pane_id, _| panes.iter().any(|pane| pane.entity_id() == *pane_id));
        for pane in panes {
            self.center_pane_observers
                .entry(pane.entity_id())
                .or_insert_with(|| {
                    cx.observe(&pane, |this, _, cx| this.schedule_output_view_sync(cx))
                });
        }
    }

    /// Two views of one terminal that are both on screen would keep resizing it against each
    /// other.
    fn is_shown_elsewhere(terminal: &Entity<Terminal>, workspace: &Workspace, cx: &App) -> bool {
        let in_center_pane = workspace.panes().iter().any(|pane| {
            pane.read(cx)
                .active_item()
                .and_then(|item| item.act_as::<TerminalView>(cx))
                .is_some_and(|view| view.read(cx).terminal() == terminal)
        });
        in_center_pane
            || workspace
                .panel::<TerminalPanel>(cx)
                .is_some_and(|terminal_panel| {
                    workspace.all_docks().iter().any(|dock| {
                        dock.read(cx)
                            .visible_panel()
                            .is_some_and(|panel| panel.panel_id() == terminal_panel.entity_id())
                    }) && terminal_panel.read(cx).shows_terminal(terminal, cx)
                })
    }

    fn selected_session(&self) -> Option<&ServiceSession> {
        match self.selected_key.as_ref()? {
            ServiceNodeKey::Type(_) => None,
            ServiceNodeKey::Config { id } => self.tree.find_config(id)?.latest_session(),
            ServiceNodeKey::Session { id } => {
                self.tree.find_session(id).map(|(_, session)| session)
            }
        }
    }

    fn selected_terminal(&self) -> Option<Entity<Terminal>> {
        match self.selected_session()?.kind {
            SessionKind::Terminal { terminal_id } => {
                self.terminal_handles.get(&terminal_id)?.upgrade()
            }
            SessionKind::Debug { .. } | SessionKind::TestRun { .. } => None,
        }
    }

    fn deploy_output_search(
        &mut self,
        action: &DeployBufferSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.output_view.clone() else {
            cx.propagate();
            return;
        };
        let search_bar = self
            .output_search_bar
            .get_or_insert_with(|| cx.new(|cx| BufferSearchBar::new(None, window, cx)))
            .clone();
        let deployed = search_bar.update(cx, |search_bar, cx| {
            let item: &dyn ItemHandle = &view;
            search_bar.set_active_pane_item(Some(item), window, cx);
            search_bar.deploy(action, None, window, cx)
        });
        if deployed {
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    /// The live output of `session`, if it is the terminal this panel currently has a view of.
    fn render_output(
        &self,
        session: &ServiceSession,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let view = self.output_view.clone()?;
        let kind = session.kind;
        let SessionKind::Terminal { terminal_id } = kind else {
            return None;
        };
        if view.read(cx).terminal().entity_id().as_u64() != terminal_id {
            return None;
        }
        let search_bar = self
            .output_search_bar
            .clone()
            .filter(|search_bar| !search_bar.read(cx).is_dismissed());
        let open_label = Self::open_button_label(kind);

        Some(
            v_flex()
                .size_full()
                .child(
                    h_flex()
                        .flex_none()
                        .h(px(28.))
                        .px_2()
                        .gap_2()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().colors().border)
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_2()
                                .child(Label::new(session.label.clone()).truncate())
                                .child(
                                    Label::new(session.status.label())
                                        .size(LabelSize::Small)
                                        .color(Self::status_color(session.status)),
                                ),
                        )
                        .child(
                            IconButton::new("services-output-open", IconName::ArrowUpRight)
                                .icon_size(IconSize::Small)
                                .aria_label(open_label)
                                .tooltip(Tooltip::text(open_label))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_session(kind, window, cx);
                                })),
                        ),
                )
                .when_some(search_bar, |this, search_bar| {
                    this.child(
                        div()
                            .flex_none()
                            .p_1()
                            .border_b_1()
                            .border_color(cx.theme().colors().border)
                            .child(search_bar),
                    )
                })
                .child(div().flex_1().min_h_0().child(view))
                .into_any_element(),
        )
    }

    fn session_seq(&mut self, session_id: &str) -> u64 {
        if let Some(seq) = self.session_seqs.get(session_id) {
            return *seq;
        }
        let seq = self.next_session_seq;
        self.next_session_seq = self.next_session_seq.saturating_add(1);
        self.session_seqs.insert(session_id.to_string(), seq);
        seq
    }

    fn match_config(
        configs: &[ServiceConfig],
        candidate_label: &str,
    ) -> Option<(String, String, RunConfigurationType)> {
        configs
            .iter()
            .find(|config| config.id == candidate_label || config.name == candidate_label)
            .map(|config| (config.id.clone(), config.name.clone(), config.config_type))
    }

    pub fn refresh_configurations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let list_task = title_bar::list_run_configurations(&workspace, &self.project, window, cx);
        self.config_refresh_task = cx.spawn(async move |this, cx| {
            let listed = list_task.await;
            let configs: Vec<ServiceConfig> = listed
                .into_iter()
                .map(|entry| ServiceConfig {
                    id: entry.label.to_string(),
                    name: entry.display_label.to_string(),
                    config_type: entry.config_type,
                    command: None,
                    debuggable: entry.debuggable,
                })
                .collect();
            this.update(cx, |this, cx| {
                this.configs = configs;
                this.refresh_sessions(cx);
            })
            .log_err();
        });
    }

    pub fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        self.ensure_panel_observers(cx);
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };

        let mut sessions = Vec::new();
        let mut live_terminal_ids = HashSet::new();
        let mut new_terminal_handles = HashMap::new();
        let mut terminals_to_watch: Vec<(u64, Entity<Terminal>)> = Vec::new();

        if let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) {
            let terminals = terminal_panel.read(cx).task_terminals(cx);
            for terminal in terminals {
                let terminal_id = terminal.entity_id().as_u64();
                live_terminal_ids.insert(terminal_id);
                new_terminal_handles.insert(terminal_id, terminal.downgrade());

                let (full_label, task_status, stop_requested, title) = {
                    let terminal_ref = terminal.read(cx);
                    let Some(task) = terminal_ref.task() else {
                        continue;
                    };
                    (
                        task.spawned_task.full_label.clone(),
                        task.status,
                        task.stop_requested(),
                        terminal_ref.title(true),
                    )
                };

                let status = match task_status {
                    TaskStatus::Running => {
                        if !self.terminal_exit_tasks.contains_key(&terminal_id) {
                            terminals_to_watch.push((terminal_id, terminal));
                        }
                        ServiceStatus::Running
                    }
                    TaskStatus::Completed { .. } | TaskStatus::Unknown if stop_requested => {
                        ServiceStatus::Stopped
                    }
                    TaskStatus::Completed { success: true } => ServiceStatus::Finished,
                    TaskStatus::Completed { success: false } => ServiceStatus::Failed {
                        exit_code: self
                            .terminal_exit_codes
                            .get(&terminal_id)
                            .copied()
                            .flatten(),
                    },
                    // No exit code without a stop request means the process died on its own,
                    // for example from a signal.
                    TaskStatus::Unknown => ServiceStatus::Failed { exit_code: None },
                };

                let (config_id, config_name, config_type) =
                    Self::match_config(&self.configs, &full_label).unwrap_or_else(|| {
                        (
                            full_label.clone(),
                            full_label.clone(),
                            RunConfigurationType::Generic,
                        )
                    });
                let id = format!("terminal:{terminal_id}");
                let started_at_seq = self.session_seq(&id);
                let label = if title.is_empty() { full_label } else { title };
                sessions.push(ServiceSession {
                    id,
                    config_id,
                    config_name,
                    config_type,
                    label,
                    kind: SessionKind::Terminal { terminal_id },
                    status,
                    started_at_seq,
                });
            }
        }

        self.terminal_handles = new_terminal_handles;
        self.terminal_exit_tasks
            .retain(|terminal_id, _| live_terminal_ids.contains(terminal_id));
        self.terminal_exit_codes
            .retain(|terminal_id, _| live_terminal_ids.contains(terminal_id));

        for (terminal_id, terminal) in terminals_to_watch {
            let wait_task = terminal.read(cx).wait_for_completed_task(cx);
            let task = cx.spawn(async move |this, cx| {
                let exit_status = wait_task.await;
                let exit_code = exit_status.and_then(|status| status.code());
                this.update(cx, |this, cx| {
                    this.terminal_exit_tasks.remove(&terminal_id);
                    this.terminal_exit_codes.insert(terminal_id, exit_code);
                    if this.is_visible {
                        this.refresh_sessions(cx);
                    }
                })
                .log_err();
            });
            self.terminal_exit_tasks.insert(terminal_id, task);
        }

        let debug_panel = workspace.read(cx).panel::<DebugPanel>(cx);
        if let Some(debug_panel) = debug_panel {
            let summaries =
                debug_panel.update(cx, |debug_panel, cx| debug_panel.session_summaries(cx));
            for summary in summaries {
                let label_string = summary.label.to_string();
                let (config_id, config_name, config_type) =
                    Self::match_config(&self.configs, &label_string).unwrap_or_else(|| {
                        (
                            label_string.clone(),
                            label_string.clone(),
                            RunConfigurationType::Debug,
                        )
                    });
                let status = if !summary.is_terminated {
                    ServiceStatus::Running
                } else if summary.stop_requested {
                    ServiceStatus::Stopped
                } else {
                    ServiceStatus::Finished
                };
                let id = format!("debug:{}", summary.session_id);
                let started_at_seq = self.session_seq(&id);
                sessions.push(ServiceSession {
                    id,
                    config_id,
                    config_name,
                    config_type,
                    label: label_string,
                    kind: SessionKind::Debug {
                        session_id: summary.session_id,
                    },
                    status,
                    started_at_seq,
                });
            }
        }

        let mut new_test_run_summaries = HashMap::new();
        let mut new_test_runs_fingerprint = Vec::new();
        if let Some(test_runner_panel) = workspace.read(cx).panel::<TestRunnerPanel>(cx) {
            let test_runs = test_runner_panel.read(cx).runs();
            for run in test_runs {
                new_test_runs_fingerprint.push((run.id, run.running, run.exit_code));
                new_test_run_summaries.insert(run.id, run.summary_text());

                let fallback_type = match run.framework {
                    TestFramework::Go => RunConfigurationType::GoTest,
                    TestFramework::Cargo => RunConfigurationType::Cargo,
                    TestFramework::JavaScript => RunConfigurationType::Npm,
                };
                let (config_id, config_name, config_type) =
                    Self::match_config(&self.configs, &run.label)
                        .unwrap_or_else(|| (run.label.clone(), run.label.clone(), fallback_type));
                let status = if run.running {
                    ServiceStatus::Running
                } else if run.stop_requested() {
                    ServiceStatus::Stopped
                } else if run.exit_code == Some(0) {
                    ServiceStatus::Finished
                } else {
                    ServiceStatus::Failed {
                        exit_code: run.exit_code,
                    }
                };
                let id = format!("test:{}", run.id);
                let started_at_seq = self.session_seq(&id);
                sessions.push(ServiceSession {
                    id,
                    config_id,
                    config_name,
                    config_type,
                    label: run.label.clone(),
                    kind: SessionKind::TestRun { run_id: run.id },
                    status,
                    started_at_seq,
                });
            }
        }
        self.test_run_summaries = new_test_run_summaries;
        self.last_test_runs_fingerprint = new_test_runs_fingerprint;

        let active_ids: HashSet<&str> =
            sessions.iter().map(|session| session.id.as_str()).collect();
        self.session_seqs
            .retain(|id, _| active_ids.contains(id.as_str()));

        self.sessions = sessions;
        self.rebuild_tree();
        cx.notify();
    }

    pub fn group_by_type(&self) -> bool {
        self.group_by_type
    }

    pub fn tree(&self) -> &ServiceTree {
        &self.tree
    }

    pub fn selected_key(&self) -> Option<&ServiceNodeKey> {
        self.selected_key.as_ref()
    }

    pub fn select_key(&mut self, key: Option<ServiceNodeKey>, cx: &mut Context<Self>) {
        self.selected_key = key;
        self.docker_tree
            .update(cx, |docker_tree, cx| docker_tree.clear_selection(cx));
        cx.notify();
    }

    pub fn set_snapshot(
        &mut self,
        configs: Vec<ServiceConfig>,
        sessions: Vec<ServiceSession>,
        cx: &mut Context<Self>,
    ) {
        self.configs = configs;
        self.sessions = sessions;
        self.rebuild_tree();
        cx.notify();
    }

    fn rebuild_tree(&mut self) {
        self.tree = build_tree(&self.configs, &self.sessions, &self.order);
        let selection_valid = match &self.selected_key {
            Some(ServiceNodeKey::Type(config_type)) => self
                .tree
                .groups
                .iter()
                .any(|group| group.config_type == *config_type),
            Some(ServiceNodeKey::Config { id }) => self.tree.find_config(id).is_some(),
            Some(ServiceNodeKey::Session { id }) => self.tree.find_session(id).is_some(),
            None => false,
        };
        if !selection_valid {
            self.selected_key = None;
        }
    }

    pub fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed_types.clear();
        self.collapsed_configs.clear();
        cx.notify();
    }

    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed_types = self.tree.all_type_keys().into_iter().collect();
        self.collapsed_configs = self
            .tree
            .all_config_keys_with_sessions()
            .into_iter()
            .collect();
        cx.notify();
    }

    pub fn toggle_group_by_type(&mut self, cx: &mut Context<Self>) {
        self.group_by_type = !self.group_by_type;
        self.serialize(cx);
        cx.notify();
    }

    fn toggle_type_expanded(&mut self, config_type: RunConfigurationType, cx: &mut Context<Self>) {
        if !self.collapsed_types.remove(&config_type) {
            self.collapsed_types.insert(config_type);
        }
        cx.notify();
    }

    fn toggle_config_expanded(&mut self, config_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_configs.remove(config_id) {
            self.collapsed_configs.insert(config_id.to_string());
        }
        cx.notify();
    }

    fn run_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.selected_config() else {
            return;
        };
        if node.deleted {
            return;
        }
        let label = SharedString::from(node.config.id.clone());
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        title_bar::run_labeled_configuration(workspace, label, window, cx);
        self.schedule_session_refresh(cx);
    }

    fn debug_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.selected_config() else {
            return;
        };
        if node.deleted || !node.config.debuggable {
            return;
        }
        let label = SharedString::from(node.config.id.clone());
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        title_bar::debug_labeled_configuration(workspace, self.project.clone(), label, window, cx);
        self.schedule_session_refresh(cx);
    }

    fn stop_single_session(&mut self, kind: SessionKind, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        match kind {
            SessionKind::Terminal { terminal_id } => {
                if let Some(terminal) = self
                    .terminal_handles
                    .get(&terminal_id)
                    .and_then(WeakEntity::upgrade)
                {
                    terminal.update(cx, |terminal, _| terminal.kill_active_task());
                }
            }
            SessionKind::Debug { session_id } => {
                if let Some(debug_panel) = workspace.read(cx).panel::<DebugPanel>(cx) {
                    debug_panel.update(cx, |panel, cx| {
                        panel.stop_session_by_raw_id(session_id, cx);
                    });
                }
            }
            SessionKind::TestRun { run_id } => {
                if let Some(test_runner_panel) = workspace.read(cx).panel::<TestRunnerPanel>(cx) {
                    test_runner_panel.update(cx, |panel, cx| {
                        panel.stop_run_by_id(run_id, cx);
                    });
                }
            }
        }
    }

    fn stop_config_node(&mut self, node: &ServiceConfigNode, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let label = node.config.id.clone();
        let display_label = node.config.name.clone();
        let running_sessions: Vec<SessionKind> = node
            .sessions
            .iter()
            .filter(|session| session.status.is_live())
            .map(|session| session.kind)
            .collect();
        let has_terminal = running_sessions
            .iter()
            .any(|kind| matches!(kind, SessionKind::Terminal { .. }));
        if has_terminal {
            title_bar::stop_labeled_configuration(&workspace, &label, Some(&display_label), cx);
        }
        for kind in running_sessions {
            if !matches!(kind, SessionKind::Terminal { .. }) {
                self.stop_single_session(kind, cx);
            }
        }
    }

    fn stop_selected(&mut self, cx: &mut Context<Self>) {
        let Some(selected_key) = self.selected_key.clone() else {
            return;
        };
        match selected_key {
            ServiceNodeKey::Session { id } => {
                let kind = self
                    .tree
                    .find_session(&id)
                    .filter(|(_, session)| session.status.is_live())
                    .map(|(_, session)| session.kind);
                if let Some(kind) = kind {
                    self.stop_single_session(kind, cx);
                }
            }
            ServiceNodeKey::Config { id } => {
                if let Some(node) = self.tree.find_config(&id).cloned() {
                    self.stop_config_node(&node, cx);
                }
            }
            ServiceNodeKey::Type(config_type) => {
                let nodes: Vec<ServiceConfigNode> = self
                    .tree
                    .groups
                    .iter()
                    .find(|group| group.config_type == config_type)
                    .map(|group| group.configs.clone())
                    .unwrap_or_default();
                for node in nodes {
                    if node.is_running() {
                        self.stop_config_node(&node, cx);
                    }
                }
            }
        }
        self.schedule_session_refresh(cx);
    }

    fn edit_selected_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected_label = self
            .selected_config()
            .filter(|node| !node.deleted)
            .map(|node| SharedString::from(node.config.id.clone()));
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            run_configurations::open_edit_configurations(workspace, selected_label, window, cx);
        });
    }

    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected_key) = self.selected_key.clone() else {
            return;
        };
        match selected_key {
            ServiceNodeKey::Type(config_type) => {
                self.toggle_type_expanded(config_type, cx);
            }
            ServiceNodeKey::Session { id } => {
                if let Some((_, session)) = self.tree.find_session(&id) {
                    let kind = session.kind;
                    self.open_session(kind, window, cx);
                }
            }
            ServiceNodeKey::Config { id } => {
                let Some(node) = self.tree.find_config(&id) else {
                    return;
                };
                if let Some(session) = node.latest_session() {
                    let kind = session.kind;
                    self.open_session(kind, window, cx);
                } else if !node.deleted {
                    self.run_selected(window, cx);
                }
            }
        }
    }

    fn open_session(&mut self, kind: SessionKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let terminal = match kind {
            SessionKind::Terminal { terminal_id } => self
                .terminal_handles
                .get(&terminal_id)
                .and_then(WeakEntity::upgrade),
            SessionKind::Debug { .. } | SessionKind::TestRun { .. } => None,
        };
        // Bringing another panel of this dock to the front deactivates this one, which GPUI
        // refuses to do while this one is being updated.
        window.defer(cx, move |window, cx| {
            Self::reveal_session(&workspace, terminal, kind, window, cx);
        });
    }

    fn reveal_session(
        workspace: &Entity<Workspace>,
        terminal: Option<Entity<Terminal>>,
        kind: SessionKind,
        window: &mut Window,
        cx: &mut App,
    ) {
        match kind {
            SessionKind::Terminal { .. } => {
                let Some(terminal) = terminal else {
                    return;
                };
                let Some(terminal_panel) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
                    return;
                };
                let in_dock = terminal_panel.update(cx, |panel, cx| {
                    panel.activate_terminal(&terminal, window, cx)
                });
                if in_dock == Some(true) {
                    workspace.update(cx, |workspace, cx| {
                        workspace.focus_panel::<TerminalPanel>(window, cx);
                    });
                }
            }
            SessionKind::Debug { session_id } => {
                let Some(debug_panel) = workspace.read(cx).panel::<DebugPanel>(cx) else {
                    return;
                };
                workspace.update(cx, |workspace, cx| {
                    workspace.focus_panel::<DebugPanel>(window, cx);
                });
                debug_panel.update(cx, |panel, cx| {
                    panel.activate_session_by_raw_id(session_id, window, cx);
                });
            }
            SessionKind::TestRun { run_id } => {
                let Some(test_runner_panel) = workspace.read(cx).panel::<TestRunnerPanel>(cx)
                else {
                    return;
                };
                test_runner_panel.update(cx, |panel, cx| {
                    panel.activate_run_by_id(run_id, cx);
                });
                workspace.update(cx, |workspace, cx| {
                    workspace.focus_panel::<TestRunnerPanel>(window, cx);
                });
            }
        }
    }

    fn deploy_context_menu(
        &mut self,
        key: ServiceNodeKey,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_key(Some(key.clone()), cx);
        let (can_run, is_running, can_debug, can_edit, open_target) = match &key {
            ServiceNodeKey::Type(_) => return,
            ServiceNodeKey::Config { id } => {
                let Some(node) = self.tree.find_config(id) else {
                    return;
                };
                (
                    !node.deleted,
                    node.is_running(),
                    !node.deleted && node.config.debuggable,
                    !node.deleted,
                    node.latest_session().map(|session| session.kind),
                )
            }
            ServiceNodeKey::Session { id } => {
                let Some((node, session)) = self.tree.find_session(id) else {
                    return;
                };
                (
                    !node.deleted,
                    session.status.is_live(),
                    !node.deleted && node.config.debuggable,
                    !node.deleted,
                    Some(session.kind),
                )
            }
        };

        let panel_handle = cx.weak_entity();
        let focus_handle = self.focus_handle.clone();
        let context_menu = ContextMenu::build(window, cx, |mut menu, _, _| {
            menu = menu.context(focus_handle);
            if can_run {
                let run_label = if is_running { "Rerun" } else { "Run" };
                menu = menu.action(run_label, Box::new(RunSelected));
            }
            if can_debug {
                menu = menu.action("Debug", Box::new(DebugSelected));
            }
            if is_running {
                menu = menu.action("Stop", Box::new(StopSelected));
            }
            if let Some(kind) = open_target {
                let panel_for_open = panel_handle.clone();
                menu = menu.separator().entry(
                    Self::open_button_label(kind),
                    None,
                    move |window, cx| {
                        panel_for_open
                            .update(cx, |panel, cx| panel.open_session(kind, window, cx))
                            .log_err();
                    },
                );
            }
            if can_edit {
                menu = menu
                    .separator()
                    .action("Edit Configuration…", Box::new(EditConfiguration));
            }
            menu
        });

        window.focus(&context_menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&context_menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu.take();
            cx.notify();
        });
        self.context_menu = Some((context_menu, position, subscription));
        cx.notify();
    }

    fn selected_config(&self) -> Option<&ServiceConfigNode> {
        match self.selected_key.as_ref()? {
            ServiceNodeKey::Type(_) => None,
            ServiceNodeKey::Config { id } => self.tree.find_config(id),
            ServiceNodeKey::Session { id } => self.tree.find_session(id).map(|(node, _)| node),
        }
    }

    fn selected_is_running(&self) -> bool {
        match self.selected_key.as_ref() {
            Some(ServiceNodeKey::Type(config_type)) => self
                .tree
                .groups
                .iter()
                .find(|group| group.config_type == *config_type)
                .is_some_and(|group| group.running_count > 0),
            Some(ServiceNodeKey::Config { id }) => self
                .tree
                .find_config(id)
                .is_some_and(ServiceConfigNode::is_running),
            Some(ServiceNodeKey::Session { id }) => self
                .tree
                .find_session(id)
                .is_some_and(|(_, session)| session.status.is_live()),
            None => false,
        }
    }

    fn status_color(status: ServiceStatus) -> Color {
        match status {
            ServiceStatus::Running => Color::Success,
            ServiceStatus::Failed { .. } => Color::Error,
            ServiceStatus::Finished | ServiceStatus::Stopped | ServiceStatus::NotStarted => {
                Color::Muted
            }
        }
    }

    fn open_button_label(kind: SessionKind) -> &'static str {
        match kind {
            SessionKind::Terminal { .. } => "Open in Terminal",
            SessionKind::Debug { .. } => "Open in Debugger",
            SessionKind::TestRun { .. } => "Open in Test Results",
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_config = self.selected_config();
        let can_run = selected_config.is_some_and(|node| !node.deleted);
        let can_debug = selected_config.is_some_and(|node| !node.deleted && node.config.debuggable);
        let can_stop = self.selected_is_running();
        let is_running_selected = selected_config.is_some_and(ServiceConfigNode::is_running);
        let has_rows = !self.tree.is_empty();
        let group_by_type = self.group_by_type;

        h_flex()
            .id("services-panel-toolbar")
            .flex_none()
            .h(px(32.))
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                IconButton::new(
                    "services-run",
                    if is_running_selected {
                        IconName::Rerun
                    } else {
                        IconName::PlayFilled
                    },
                )
                .icon_size(IconSize::Small)
                .icon_color(if can_run {
                    Color::Success
                } else {
                    Color::Disabled
                })
                .disabled(!can_run)
                .aria_label(if is_running_selected { "Rerun" } else { "Run" })
                .tooltip(Tooltip::text(if is_running_selected {
                    "Rerun"
                } else {
                    "Run"
                }))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.run_selected(window, cx);
                })),
            )
            .child(
                IconButton::new("services-debug", IconName::Debug)
                    .icon_size(IconSize::Small)
                    .icon_color(if can_debug {
                        Color::Default
                    } else {
                        Color::Disabled
                    })
                    .disabled(!can_debug)
                    .aria_label("Debug")
                    .tooltip(Tooltip::text("Debug"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.debug_selected(window, cx);
                    })),
            )
            .child(
                IconButton::new("services-stop", IconName::Stop)
                    .icon_size(IconSize::Small)
                    .icon_color(if can_stop {
                        Color::Error
                    } else {
                        Color::Disabled
                    })
                    .disabled(!can_stop)
                    .aria_label("Stop")
                    .tooltip(Tooltip::text("Stop"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stop_selected(cx);
                    })),
            )
            .child(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .mx_1()
                    .bg(cx.theme().colors().border),
            )
            .child(
                IconButton::new("services-expand-all", IconName::ExpandVertical)
                    .icon_size(IconSize::Small)
                    .disabled(!has_rows)
                    .aria_label("Expand All")
                    .tooltip(Tooltip::text("Expand All"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.expand_all(cx);
                    })),
            )
            .child(
                IconButton::new("services-collapse-all", IconName::ListCollapse)
                    .icon_size(IconSize::Small)
                    .disabled(!has_rows)
                    .aria_label("Collapse All")
                    .tooltip(Tooltip::text("Collapse All"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.collapse_all(cx);
                    })),
            )
            .child(
                IconButton::new("services-group-by-type", IconName::ListTree)
                    .icon_size(IconSize::Small)
                    .toggle_state(group_by_type)
                    .aria_label("Group by Type")
                    .tooltip(Tooltip::text("Group by Type"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_group_by_type(cx);
                    })),
            )
    }

    // `ListItem::indent_level` adds a margin to a full-width row, which pushes the row's right
    // edge, and anything aligned there, out of the tree by the width of the indent.
    fn indent_row(indent: usize, item: ListItem) -> gpui::AnyElement {
        div()
            .w_full()
            .pl(px(indent as f32 * TREE_INDENT_STEP))
            .child(item)
            .into_any_element()
    }

    fn render_type_row(
        &self,
        group: &ServiceTypeGroup,
        row: &VisibleServiceRow,
        row_index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_expanded = row.expanded.unwrap_or(true);
        let is_selected = self.selected_key.as_ref() == Some(&row.key);
        let chevron = if is_expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let config_type = group.config_type;
        let running_detail =
            (group.running_count > 0).then(|| format!("{} running", group.running_count));
        let key_for_select = row.key.clone();

        let item = ListItem::new(("services-type", row_index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .toggle_state(is_selected)
            .start_slot(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .id(("services-type-chevron", row_index))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_type_expanded(config_type, cx);
                            }))
                            .child(
                                Icon::new(chevron)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(config_icon(config_type, None, IconSize::Small)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .overflow_hidden()
                    .child(Label::new(group.label).truncate())
                    .when_some(running_detail, |this, detail| {
                        this.child(
                            div().flex_none().child(
                                Label::new(detail)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .single_line(),
                            ),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
                if event.click_count() == 2 {
                    this.toggle_type_expanded(config_type, cx);
                }
            }));
        Self::indent_row(row.indent, item)
    }

    fn render_config_row(
        &self,
        node: &ServiceConfigNode,
        row: &VisibleServiceRow,
        row_index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_selected = self.selected_key.as_ref() == Some(&row.key);
        let key_for_select = row.key.clone();
        let key_for_menu = row.key.clone();
        let config_id_for_toggle = node.config.id.clone();
        let status_label = node.status.label();
        let label_color = if node.status.is_dim() {
            Color::Muted
        } else {
            Color::Default
        };
        let status_color = Self::status_color(node.status);
        let icon = if node.is_running() {
            Icon::new(IconName::PlayFilled)
                .size(IconSize::Small)
                .color(Color::Success)
        } else {
            config_icon(
                node.config.config_type,
                node.config.command.as_deref(),
                IconSize::Small,
            )
        };

        let item = ListItem::new(("services-config", row_index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .toggle_state(is_selected)
            .start_slot(
                h_flex()
                    .gap_1()
                    .when_some(row.expanded, |this, is_expanded| {
                        let chevron = if is_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        };
                        this.child(
                            div()
                                .id(("services-config-chevron", row_index))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_config_expanded(&config_id_for_toggle, cx);
                                }))
                                .child(
                                    Icon::new(chevron)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        )
                    })
                    .when(row.expanded.is_none(), |this| this.child(div().w(px(12.))))
                    .child(icon),
            )
            .child(
                h_flex()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        Label::new(node.config.name.clone())
                            .color(label_color)
                            .truncate(),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| format!("services-row-status-{row_index}"))
                            .child(
                                Label::new(status_label)
                                    .size(LabelSize::Small)
                                    .color(status_color)
                                    .single_line(),
                            ),
                    ),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
                if event.click_count() == 2 {
                    this.activate_selected(window, cx);
                }
            }))
            .on_secondary_mouse_down(cx.listener(
                move |this, event: &MouseDownEvent, window, cx| {
                    this.deploy_context_menu(key_for_menu.clone(), event.position, window, cx);
                },
            ));
        Self::indent_row(row.indent, item)
    }

    fn render_session_row(
        &self,
        session: &ServiceSession,
        row: &VisibleServiceRow,
        row_index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_selected = self.selected_key.as_ref() == Some(&row.key);
        let key_for_select = row.key.clone();
        let key_for_menu = row.key.clone();
        let status_label = session.status.label();
        let label_color = if session.status.is_dim() {
            Color::Muted
        } else {
            Color::Default
        };
        let status_color = Self::status_color(session.status);
        let icon = match session.kind {
            SessionKind::Terminal { .. } => IconName::Terminal,
            SessionKind::Debug { .. } => IconName::Debug,
            SessionKind::TestRun { .. } => IconName::Check,
        };

        let item = ListItem::new(("services-session", row_index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .toggle_state(is_selected)
            .start_slot(
                h_flex()
                    .gap_1()
                    .child(div().w(px(12.)))
                    .child(Icon::new(icon).size(IconSize::Small).color(status_color)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        Label::new(session.label.clone())
                            .color(label_color)
                            .truncate(),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| format!("services-row-status-{row_index}"))
                            .child(
                                Label::new(status_label)
                                    .size(LabelSize::Small)
                                    .color(status_color)
                                    .single_line(),
                            ),
                    ),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
                if event.click_count() == 2 {
                    this.activate_selected(window, cx);
                }
            }))
            .on_secondary_mouse_down(cx.listener(
                move |this, event: &MouseDownEvent, window, cx| {
                    this.deploy_context_menu(key_for_menu.clone(), event.position, window, cx);
                },
            ));
        Self::indent_row(row.indent, item)
    }

    fn render_tree_rows(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let visible_rows = self.tree.visible_rows(
            self.group_by_type,
            &self.collapsed_types,
            &self.collapsed_configs,
        );
        let mut elements = Vec::with_capacity(visible_rows.len());
        for (row_index, row) in visible_rows.iter().enumerate() {
            match &row.key {
                ServiceNodeKey::Type(config_type) => {
                    if let Some(group) = self
                        .tree
                        .groups
                        .iter()
                        .find(|group| group.config_type == *config_type)
                    {
                        elements.push(self.render_type_row(group, row, row_index, cx));
                    }
                }
                ServiceNodeKey::Config { id } => {
                    if let Some(node) = self.tree.find_config(id) {
                        elements.push(self.render_config_row(node, row, row_index, cx));
                    }
                }
                ServiceNodeKey::Session { id } => {
                    if let Some((_, session)) = self.tree.find_session(id) {
                        elements.push(self.render_session_row(session, row, row_index, cx));
                    }
                }
            }
        }
        elements
    }

    fn render_session_detail(
        &self,
        session: &ServiceSession,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let kind = session.kind;
        let test_summary = match kind {
            SessionKind::TestRun { run_id } => self.test_run_summaries.get(&run_id).cloned(),
            SessionKind::Terminal { .. } | SessionKind::Debug { .. } => None,
        };
        let detail_note = match kind {
            SessionKind::Terminal { .. } => {
                "This terminal is hosted in the Terminal panel and cannot be displayed in two places at once."
            }
            SessionKind::Debug { .. } => {
                "Debug session output and controls live in the Debugger panel."
            }
            SessionKind::TestRun { .. } => {
                "Test run output and results live in the Test Results panel."
            }
        };
        let open_label = Self::open_button_label(kind);

        v_flex()
            .flex_1()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(session.label.clone()))
                    .child(
                        Label::new(session.status.label())
                            .size(LabelSize::Small)
                            .color(Self::status_color(session.status)),
                    ),
            )
            .child(
                Label::new(format!("Configuration: {}", session.config_name))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .when_some(test_summary, |this, summary| {
                this.child(Label::new(summary).size(LabelSize::Small))
            })
            .child(
                Label::new(detail_note)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex().pt_1().child(
                    Button::new("services-open-session", open_label)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_session(kind, window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let docker_tree = self.docker_tree.read(cx);
        if docker_tree.has_selection() {
            return docker_tree.detail().clone().into_any_element();
        }
        let Some(selected_key) = self.selected_key.as_ref() else {
            return v_flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .child(
                    Label::new("Select service to view details")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        };

        match selected_key {
            ServiceNodeKey::Type(config_type) => {
                let Some(group) = self
                    .tree
                    .groups
                    .iter()
                    .find(|group| group.config_type == *config_type)
                else {
                    return div().into_any_element();
                };
                v_flex()
                    .flex_1()
                    .size_full()
                    .p_3()
                    .gap_2()
                    .child(Label::new(group.label))
                    .child(
                        Label::new(format!(
                            "{} configurations, {} running",
                            group.configs.len(),
                            group.running_count
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .into_any_element()
            }
            ServiceNodeKey::Config { id } => {
                let Some(node) = self.tree.find_config(id) else {
                    return div().into_any_element();
                };
                if let Some(session) = node.latest_session()
                    && let Some(output) = self.render_output(session, cx)
                {
                    return output;
                }
                let latest_session = node.latest_session().map(|session| session.kind);
                v_flex()
                    .flex_1()
                    .size_full()
                    .p_3()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(node.config.name.clone()))
                            .child(
                                Label::new(node.status.label())
                                    .size(LabelSize::Small)
                                    .color(Self::status_color(node.status)),
                            ),
                    )
                    .child(
                        Label::new(format!("Type: {}", node.config.config_type.label()))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .when(!node.sessions.is_empty(), |this| {
                        this.child(
                            Label::new(format!("Sessions: {}", node.sessions.len()))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .when(node.deleted, |this| {
                        this.child(
                            Label::new("Configuration was deleted")
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        )
                    })
                    .when_some(latest_session, |this, kind| {
                        this.child(
                            h_flex().pt_1().child(
                                Button::new(
                                    "services-open-config-session",
                                    Self::open_button_label(kind),
                                )
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_session(kind, window, cx);
                                    },
                                )),
                            ),
                        )
                    })
                    .into_any_element()
            }
            ServiceNodeKey::Session { id } => {
                let Some((_, session)) = self.tree.find_session(id) else {
                    return div().into_any_element();
                };
                self.render_output(session, cx)
                    .unwrap_or_else(|| self.render_session_detail(session, cx))
            }
        }
    }
}

impl Focusable for ServicesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ServicesPanel {}

impl Render for ServicesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tree_rows = self.render_tree_rows(cx);

        v_flex()
            .id("services-panel")
            .key_context("ServicesPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .on_action(cx.listener(|this, _: &RunSelected, window, cx| {
                this.run_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DebugSelected, window, cx| {
                this.debug_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &StopSelected, _, cx| {
                this.stop_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &EditConfiguration, window, cx| {
                this.edit_selected_configuration(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ActivateSelected, window, cx| {
                this.activate_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExpandAll, _, cx| {
                this.expand_all(cx);
            }))
            .on_action(cx.listener(|this, _: &CollapseAll, _, cx| {
                this.collapse_all(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleGroupByType, _, cx| {
                this.toggle_group_by_type(cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, window, cx| {
                this.refresh_configurations(window, cx);
                this.refresh_sessions(cx);
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                // Enter typed into the output or its search bar is not meant for the tree.
                if event.keystroke.key == "enter"
                    && !event.keystroke.modifiers.modified()
                    && this.focus_handle.is_focused(window)
                {
                    this.activate_selected(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_toolbar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(
                        v_flex()
                            .id("services-panel-tree")
                            .debug_selector(|| "services-panel-tree".into())
                            .w(px(TREE_PANEL_WIDTH))
                            .flex_none()
                            .h_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.tree_scroll_handle)
                            .border_r_1()
                            .border_color(cx.theme().colors().border)
                            .when(tree_rows.is_empty(), |this| {
                                this.child(
                                    div().px_2().py_1().child(
                                        Label::new("No services configured.")
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    ),
                                )
                            })
                            .children(tree_rows)
                            .child(self.docker_tree.clone()),
                    )
                    .child(
                        v_flex()
                            .id("services-panel-detail")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .on_action(cx.listener(Self::deploy_output_search))
                            .child(self.render_detail(cx)),
                    ),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl Panel for ServicesPanel {
    fn persistent_name() -> &'static str {
        "ServicesPanel"
    }

    fn panel_key() -> &'static str {
        "services_panel"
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

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_visible = active;
        // The workspace may be borrowed by the caller.
        cx.defer_in(window, move |this, window, cx| {
            this.docker_tree.update(cx, |docker_tree, cx| {
                docker_tree.set_visible(active, window, cx)
            });
        });
        if active {
            self.schedule_full_refresh(window, cx);
        } else if self.output_view.is_some() {
            self.discard_output_view(window, cx);
            cx.notify();
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Services)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Services")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn activation_priority(&self) -> u32 {
        15
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext, WindowHandle};
    use serde_json::json;
    use settings::{SettingsStore, TerminalDockPosition};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;
    use task::{RevealStrategy, RevealTarget, SpawnInTerminal, TaskId, TaskTemplate};
    use workspace::{AppState, MultiWorkspace, SaveIntent};

    struct RecordingTerminalProvider {
        spawned_labels: Arc<parking_lot::Mutex<Vec<String>>>,
    }

    impl workspace::TerminalProvider for RecordingTerminalProvider {
        fn spawn(
            &self,
            task: SpawnInTerminal,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Task<Option<anyhow::Result<std::process::ExitStatus>>> {
            self.spawned_labels.lock().push(task.label);
            Task::ready(Some(Ok(std::process::ExitStatus::default())))
        }
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            init(cx);
        });
    }

    async fn create_panel_with_workspace(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<Project>,
        Entity<ServicesPanel>,
        gpui::AnyWindowHandle,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree("/project", json!({ "main.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        let app_state = cx.update(AppState::test);
        let (workspace, window_cx) = cx.add_window_view(|window, cx| {
            Workspace::new(None, project.clone(), app_state.clone(), window, cx)
        });
        let panel = window_cx.update(|window, cx| {
            let project = workspace.read(cx).project().clone();
            let workspace_handle = workspace.downgrade();
            let panel =
                cx.new(|cx| ServicesPanel::new(workspace_handle, project, None, window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.add_panel(panel.clone(), window, cx);
            });
            panel
        });
        let window_handle = window_cx.window_handle();
        (workspace, project, panel, window_handle)
    }

    #[gpui::test]
    async fn test_toggle_focus_from_workspace_does_not_panic(cx: &mut TestAppContext) {
        let (workspace, _project, panel, window_handle) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window_handle, cx);

        let did_focus = workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_panel_focus::<ServicesPanel>(window, cx)
        });
        cx.run_until_parked();

        assert!(did_focus);
        assert!(panel.read_with(cx, |panel, _| panel.is_visible));
    }

    #[gpui::test]
    async fn test_status_stays_inside_the_tree_beside_a_long_name(cx: &mut TestAppContext) {
        let (workspace, _project, panel, window_handle) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window_handle, cx);

        let configuration = |id: &str, name: String| ServiceConfig {
            id: id.to_string(),
            name,
            config_type: RunConfigurationType::Generic,
            command: Some("echo".to_string()),
            debuggable: false,
        };
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<ServicesPanel>(window, cx);
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            let configurations = [
                configuration("short", "a".to_string()),
                configuration("long", "a very long configuration name ".repeat(8)),
            ];
            panel.group_by_type = true;
            panel.tree = build_tree(&configurations, &[], &ServiceOrder::default());
            cx.notify();
        });
        cx.run_until_parked();

        let tree = cx.debug_bounds("services-panel-tree").unwrap();
        let short = cx.debug_bounds("services-row-status-1").unwrap();
        let long = cx.debug_bounds("services-row-status-2").unwrap();
        assert!(long.right() <= tree.right(), "{long:?} leaves {tree:?}");
        assert_eq!(long.size.width, short.size.width);
    }

    #[gpui::test]
    async fn test_docker_shares_the_panel(cx: &mut TestAppContext) {
        let fake_docker = docker::test_support::FakeDocker::new();
        let (workspace, _project, panel, window_handle) = create_panel_with_workspace(cx).await;
        let executable = fake_docker.executable().to_string_lossy().into_owned();
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.docker.get_or_insert_default().path = Some(executable);
                });
            });
        });
        let cx = &mut VisualTestContext::from_window(window_handle, cx);
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<ServicesPanel>(window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("docker-tree").is_some());

        panel.update(cx, |panel, cx| {
            let configuration = ServiceConfig {
                id: "service".to_string(),
                name: "service".to_string(),
                config_type: RunConfigurationType::Generic,
                command: Some("echo".to_string()),
                debuggable: false,
            };
            panel.set_snapshot(vec![configuration], Vec::new(), cx);
            panel.select_key(
                Some(ServiceNodeKey::Config {
                    id: "service".to_string(),
                }),
                cx,
            );
        });
        cx.run_until_parked();

        let row = cx.debug_bounds("docker-row-Docker").expect("a Docker row");
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("docker-connection-status").is_some());
        assert!(panel.read_with(cx, |panel, _| panel.selected_key.is_none()));

        panel.update(cx, |panel, cx| {
            panel.select_key(
                Some(ServiceNodeKey::Config {
                    id: "service".to_string(),
                }),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("docker-connection-status").is_none());
        // Selecting and showing it runs nothing.
        assert_eq!(fake_docker.calls(), Vec::<String>::new());
    }

    #[gpui::test]
    async fn test_run_action_with_real_workspace(cx: &mut TestAppContext) {
        let (workspace, project, panel, window_handle) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window_handle, cx);

        let spawned_labels = Arc::new(parking_lot::Mutex::new(Vec::new()));
        workspace.update(cx, |workspace, _| {
            workspace.set_terminal_provider(RecordingTerminalProvider {
                spawned_labels: spawned_labels.clone(),
            });
        });

        let task_inventory = project
            .read_with(cx, |project, cx| {
                project.task_store().read(cx).task_inventory().cloned()
            })
            .expect("task inventory");
        let worktree_id = project.read_with(cx, |project, cx| {
            project
                .visible_worktrees(cx)
                .next()
                .expect("worktree")
                .read(cx)
                .id()
        });
        let tasks_json = serde_json::to_string(&vec![TaskTemplate {
            label: "build service".to_string(),
            command: "echo".to_string(),
            args: vec!["ok".to_string()],
            ..Default::default()
        }])
        .expect("serialize tasks");
        task_inventory.update(cx, |inventory, _| {
            inventory
                .update_file_based_tasks(
                    project::task_store::TaskSettingsLocation::Worktree(
                        settings::SettingsLocation {
                            worktree_id,
                            path: util::rel_path::rel_path(".zed"),
                        },
                    ),
                    Some(&tasks_json),
                )
                .expect("update tasks");
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.refresh_configurations(window, cx);
        });
        cx.run_until_parked();

        assert!(
            panel.read_with(cx, |panel, _| panel
                .tree()
                .find_config("build service")
                .is_some()),
            "expected 'build service' configuration in tree"
        );

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<ServicesPanel>(window, cx);
        });
        cx.run_until_parked();

        panel.update_in(cx, |panel, window, cx| {
            panel.select_key(
                Some(ServiceNodeKey::Config {
                    id: "build service".to_string(),
                }),
                cx,
            );
            let focus_handle = panel.focus_handle(cx);
            window.focus(&focus_handle, cx);
        });
        cx.run_until_parked();
        cx.dispatch_action(RunSelected);
        cx.run_until_parked();

        assert_eq!(*spawned_labels.lock(), vec!["build service"]);
    }

    struct LiveWorkspace {
        workspace_window: WindowHandle<MultiWorkspace>,
        workspace: Entity<Workspace>,
        panel: Entity<ServicesPanel>,
        terminal_panel: Entity<TerminalPanel>,
        debug_panel: Entity<DebugPanel>,
        test_runner_panel: Entity<TestRunnerPanel>,
        directory: tempfile::TempDir,
    }

    async fn live_workspace(cx: &mut TestAppContext) -> LiveWorkspace {
        cx.executor().allow_parking();
        debugger_ui::tests::init_test(cx);
        cx.update(init);
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree("/project", json!({ "main.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        let workspace_window = debugger_ui::tests::init_test_workspace(&project, cx).await;
        let (workspace, panel, terminal_panel, debug_panel, test_runner_panel) = workspace_window
            .update(cx, |multi_workspace, window, cx| {
                let workspace = multi_workspace.workspace().clone();
                let (panel, terminal_panel, debug_panel, test_runner_panel) =
                    workspace.update(cx, |workspace, cx| {
                        let workspace_handle = workspace.weak_handle();
                        let project = workspace.project().clone();
                        let panel = cx.new(|cx| {
                            ServicesPanel::new(
                                workspace_handle.clone(),
                                project.clone(),
                                None,
                                window,
                                cx,
                            )
                        });
                        let test_runner_panel =
                            cx.new(|cx| TestRunnerPanel::new(workspace_handle, project, cx));
                        workspace.add_panel(panel.clone(), window, cx);
                        workspace.add_panel(test_runner_panel.clone(), window, cx);
                        (
                            panel,
                            workspace.panel::<TerminalPanel>(cx),
                            workspace.panel::<DebugPanel>(cx),
                            test_runner_panel,
                        )
                    });
                (
                    workspace,
                    panel,
                    terminal_panel.expect("terminal panel"),
                    debug_panel.expect("debug panel"),
                    test_runner_panel,
                )
            })
            .expect("window");
        cx.run_until_parked();
        LiveWorkspace {
            workspace_window,
            workspace,
            panel,
            terminal_panel,
            debug_panel,
            test_runner_panel,
            directory: tempfile::tempdir().expect("temporary directory"),
        }
    }

    impl LiveWorkspace {
        fn open_services(&self, cx: &mut VisualTestContext) {
            self.workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_panel::<ServicesPanel>(window, cx);
            });
            cx.run_until_parked();
        }

        async fn spawn_task(
            &self,
            label: &str,
            command: &str,
            reveal_target: RevealTarget,
            cx: &mut VisualTestContext,
        ) -> Entity<Terminal> {
            let task = SpawnInTerminal {
                id: TaskId(label.to_string()),
                full_label: label.to_string(),
                label: label.to_string(),
                command_label: label.to_string(),
                command: Some(command.to_string()),
                cwd: Some(self.directory.path().to_path_buf()),
                reveal: RevealStrategy::Never,
                reveal_target,
                ..Default::default()
            };
            let spawned = self
                .terminal_panel
                .update_in(cx, |panel, window, cx| panel.spawn_task(&task, window, cx));
            let terminal = spawned.await.expect("spawn task").upgrade();
            cx.run_until_parked();
            terminal.expect("live terminal")
        }

        fn viewed_terminal(&self, cx: &mut VisualTestContext) -> Option<EntityId> {
            cx.run_until_parked();
            self.panel.read_with(cx, |panel, cx| {
                panel
                    .output_view
                    .as_ref()
                    .map(|view| view.read(cx).terminal().entity_id())
            })
        }

        fn select(&self, key: ServiceNodeKey, cx: &mut VisualTestContext) {
            self.panel
                .update(cx, |panel, cx| panel.select_key(Some(key), cx));
            cx.run_until_parked();
        }

        fn activate_terminal(&self, terminal: &Entity<Terminal>, cx: &mut VisualTestContext) {
            self.terminal_panel.update_in(cx, |panel, window, cx| {
                panel.activate_terminal(terminal, window, cx)
            });
            cx.run_until_parked();
        }

        fn toggle_dock(&self, position: DockPosition, cx: &mut VisualTestContext) {
            self.workspace.update_in(cx, |workspace, window, cx| {
                workspace.toggle_dock(position, window, cx);
            });
            cx.run_until_parked();
        }

        fn status(&self, session_id: &str, cx: &mut VisualTestContext) -> Option<ServiceStatus> {
            self.panel.read_with(cx, |panel, _| {
                panel
                    .tree()
                    .find_session(session_id)
                    .map(|(_, session)| session.status)
            })
        }

        /// Waits for real processes, whose events arrive from other threads and are then
        /// batched on the test clock.
        fn wait_for_status(
            &self,
            session_id: &str,
            expected: ServiceStatus,
            cx: &mut VisualTestContext,
        ) {
            for _ in 0..1000 {
                cx.run_until_parked();
                if self.status(session_id, cx) == Some(expected) {
                    return;
                }
                cx.executor().advance_clock(Duration::from_millis(10));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(self.status(session_id, cx), Some(expected), "{session_id}");
        }

        fn stop(&self, session_id: &str, cx: &mut VisualTestContext) {
            self.select(
                ServiceNodeKey::Session {
                    id: session_id.to_string(),
                },
                cx,
            );
            self.panel.update(cx, |panel, cx| panel.stop_selected(cx));
            cx.run_until_parked();
        }
    }

    fn session_key(terminal: &Entity<Terminal>) -> ServiceNodeKey {
        ServiceNodeKey::Session {
            id: terminal_session_id(terminal),
        }
    }

    fn terminal_session_id(terminal: &Entity<Terminal>) -> String {
        format!("terminal:{}", terminal.entity_id().as_u64())
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_output_view_follows_the_selection(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);
        let first = live
            .spawn_task("first", "sleep 30", RevealTarget::Dock, cx)
            .await;
        let second = live
            .spawn_task("second", "sleep 30", RevealTarget::Dock, cx)
            .await;
        assert_eq!(live.viewed_terminal(cx), None);

        live.select(session_key(&first), cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));
        let first_view = live.panel.read_with(cx, |panel, cx| {
            let view = panel.output_view.as_ref().expect("output view");
            assert!(view.read(cx).is_secondary_view());
            assert_eq!(view.read(cx).terminal(), &first);
            view.downgrade()
        });

        live.select(session_key(&second), cx);
        assert_eq!(live.viewed_terminal(cx), Some(second.entity_id()));
        first_view.assert_released();

        live.select(
            ServiceNodeKey::Config {
                id: "first".to_string(),
            },
            cx,
        );
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));

        live.toggle_dock(DockPosition::Bottom, cx);
        assert_eq!(live.viewed_terminal(cx), None);
        live.toggle_dock(DockPosition::Bottom, cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));

        live.workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<TerminalPanel>(window, cx);
        });
        assert_eq!(live.viewed_terminal(cx), None);
        live.open_services(cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));

        let (pane, item_id) = live.terminal_panel.read_with(cx, |panel, cx| {
            let pane = panel.pane().expect("terminal pane");
            let item_id = pane
                .read(cx)
                .items_of_type::<TerminalView>()
                .find(|view| view.read(cx).terminal() == &first)
                .map(|view| view.entity_id())
                .expect("tab of the first terminal");
            (pane, item_id)
        });
        pane.update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(item_id, SaveIntent::Skip, window, cx)
        })
        .await
        .expect("close terminal tab");
        assert_eq!(live.viewed_terminal(cx), None);
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_typing_and_searching_in_the_output(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);
        let terminal = live
            .spawn_task("echoes", "cat", RevealTarget::Dock, cx)
            .await;
        live.select(session_key(&terminal), cx);
        live.panel.update_in(cx, |panel, window, cx| {
            let view = panel.output_view.as_ref().expect("output view");
            window.focus(&view.focus_handle(cx), cx);
        });
        cx.run_until_parked();

        cx.simulate_input("typed");
        cx.simulate_keystrokes("enter");
        let mut content = String::new();
        for _ in 0..1000 {
            cx.run_until_parked();
            content = terminal.read_with(cx, |terminal, _| terminal.get_content());
            // Once echoed by the terminal and once printed back by `cat`.
            if content.matches("typed").count() == 2 {
                break;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(content.matches("typed").count(), 2, "{content}");
        assert_eq!(
            live.viewed_terminal(cx),
            Some(terminal.entity_id()),
            "Enter typed into the output must not activate the tree row"
        );

        cx.dispatch_action(DeployBufferSearch::find());
        cx.run_until_parked();
        live.panel.read_with(cx, |panel, cx| {
            let search_bar = panel.output_search_bar.as_ref().expect("search bar");
            assert!(!search_bar.read(cx).is_dismissed());
        });

        live.panel.update_in(cx, |panel, window, cx| {
            window.focus(&panel.focus_handle, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(
            live.viewed_terminal(cx),
            None,
            "Enter on the focused tree opens the session in the Terminal panel"
        );
        assert!(!live.panel.read_with(cx, |panel, _| panel.is_visible));
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_opening_a_session_in_a_panel_of_the_same_dock(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);
        let terminal = live
            .spawn_task("server", "sleep 30", RevealTarget::Dock, cx)
            .await;
        live.test_runner_panel
            .update_in(cx, |panel, window, cx| {
                let task = SpawnInTerminal {
                    label: "tests".to_string(),
                    command: Some("true".to_string()),
                    cwd: Some(live.directory.path().to_path_buf()),
                    ..Default::default()
                };
                panel.start_task(task, TestFramework::Cargo, window, cx)
            })
            .detach();
        cx.run_until_parked();

        for session_id in [terminal_session_id(&terminal), "test:1".to_string()] {
            live.open_services(cx);
            live.wait_for_status(
                &session_id,
                if session_id == "test:1" {
                    ServiceStatus::Finished
                } else {
                    ServiceStatus::Running
                },
                cx,
            );
            live.panel.update_in(cx, |panel, window, cx| {
                panel.select_key(Some(ServiceNodeKey::Session { id: session_id }), cx);
                panel.activate_selected(window, cx);
            });
            cx.run_until_parked();
            assert!(!live.panel.read_with(cx, |panel, _| panel.is_visible));
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_no_output_view_while_shown_in_another_dock(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.terminal.get_or_insert_default().dock =
                        Some(TerminalDockPosition::Right);
                });
            });
        });
        cx.run_until_parked();
        live.open_services(cx);
        let first = live
            .spawn_task("first", "sleep 30", RevealTarget::Dock, cx)
            .await;
        let second = live
            .spawn_task("second", "sleep 30", RevealTarget::Dock, cx)
            .await;
        live.select(session_key(&first), cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));

        live.workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<TerminalPanel>(window, cx);
        });
        assert_eq!(
            live.viewed_terminal(cx),
            Some(first.entity_id()),
            "the other tab is in front"
        );
        live.activate_terminal(&first, cx);
        assert_eq!(live.viewed_terminal(cx), None);
        live.activate_terminal(&second, cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));

        live.select(session_key(&second), cx);
        assert_eq!(live.viewed_terminal(cx), None);
        live.toggle_dock(DockPosition::Right, cx);
        assert_eq!(live.viewed_terminal(cx), Some(second.entity_id()));
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_no_output_view_while_shown_in_a_center_pane(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);
        let first = live
            .spawn_task("first", "sleep 30", RevealTarget::Center, cx)
            .await;
        let second = live
            .spawn_task("second", "sleep 30", RevealTarget::Center, cx)
            .await;

        live.select(session_key(&first), cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));
        live.activate_terminal(&first, cx);
        assert_eq!(live.viewed_terminal(cx), None);
        live.activate_terminal(&second, cx);
        assert_eq!(live.viewed_terminal(cx), Some(first.entity_id()));
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_terminal_session_statuses(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);

        let stopped = live
            .spawn_task("stopped", "sleep 30", RevealTarget::Dock, cx)
            .await;
        let succeeds = live
            .spawn_task("succeeds", "sleep 1", RevealTarget::Dock, cx)
            .await;
        let fails = live
            .spawn_task("fails", "sleep 1; exit 3", RevealTarget::Dock, cx)
            .await;
        let signalled = live
            .spawn_task("signalled", "sleep 1; kill -9 $$", RevealTarget::Dock, cx)
            .await;

        live.stop(&terminal_session_id(&stopped), cx);
        live.wait_for_status(&terminal_session_id(&stopped), ServiceStatus::Stopped, cx);
        live.wait_for_status(&terminal_session_id(&succeeds), ServiceStatus::Finished, cx);
        live.wait_for_status(
            &terminal_session_id(&fails),
            ServiceStatus::Failed { exit_code: Some(3) },
            cx,
        );
        live.wait_for_status(
            &terminal_session_id(&signalled),
            ServiceStatus::Failed { exit_code: None },
            cx,
        );
    }

    // The fake adapter's request handlers must return the protocol's own large error type.
    #[expect(clippy::result_large_err)]
    #[gpui::test]
    async fn test_debug_session_statuses(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let start = |cx: &mut TestAppContext| {
            let session =
                debugger_ui::tests::start_debug_session(&live.workspace_window, cx, |client| {
                    client.on_request::<dap::requests::Threads, _>(|_, _| {
                        Ok(dap::ThreadsResponse {
                            threads: vec![dap::Thread {
                                id: 1,
                                name: "main".into(),
                            }],
                        })
                    });
                    client.on_request::<dap::requests::StackTrace, _>(|_, _| {
                        Ok(dap::StackTraceResponse {
                            stack_frames: Vec::new(),
                            total_frames: None,
                        })
                    });
                })
                .expect("start debug session");
            let client = session
                .update(cx, |session, _| session.adapter_client())
                .expect("adapter client");
            (session, client)
        };

        let (stopped, stopped_client) = start(cx);
        stopped_client
            .fake_event(dap::messages::Events::Stopped(dap::StoppedEvent {
                reason: dap::StoppedEventReason::Pause,
                description: None,
                thread_id: Some(1),
                preserve_focus_hint: None,
                text: None,
                all_threads_stopped: None,
                hit_breakpoint_ids: None,
            }))
            .await;
        cx.run_until_parked();
        let (finished, finished_client) = start(cx);

        let session_id = |session: &Entity<project::debugger::session::Session>,
                          cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| format!("debug:{}", session.session_id().0))
        };
        let stopped_id = session_id(&stopped, cx);
        let finished_id = session_id(&finished, cx);
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);
        assert_eq!(live.status(&stopped_id, cx), Some(ServiceStatus::Running));
        assert_eq!(live.status(&finished_id, cx), Some(ServiceStatus::Running));

        live.stop(&stopped_id, cx);
        finished_client
            .fake_event(dap::messages::Events::Terminated(None))
            .await;
        cx.run_until_parked();
        live.panel
            .update(cx, |panel, cx| panel.refresh_sessions(cx));

        assert_eq!(live.status(&stopped_id, cx), Some(ServiceStatus::Stopped));
        assert_eq!(live.status(&finished_id, cx), Some(ServiceStatus::Finished));
        assert!(
            live.debug_panel
                .update(cx, |panel, cx| panel.session_summaries(cx))
                .iter()
                .all(|summary| summary.is_terminated)
        );

        live.panel.update_in(cx, |panel, window, cx| {
            panel.select_key(Some(ServiceNodeKey::Session { id: stopped_id }), cx);
            panel.activate_selected(window, cx);
        });
        cx.run_until_parked();
        assert!(!live.panel.read_with(cx, |panel, _| panel.is_visible));
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_test_run_statuses(cx: &mut TestAppContext) {
        let live = live_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(live.workspace_window.into(), cx);
        live.open_services(cx);

        for (label, command) in [
            ("stopped", "exec sleep 30"),
            ("succeeds", "true"),
            ("fails", "exit 3"),
        ] {
            let task = SpawnInTerminal {
                label: label.to_string(),
                command: Some(command.to_string()),
                cwd: Some(live.directory.path().to_path_buf()),
                ..Default::default()
            };
            live.test_runner_panel
                .update_in(cx, |panel, window, cx| {
                    panel.start_task(task, TestFramework::Cargo, window, cx)
                })
                .detach();
            cx.run_until_parked();
        }

        // Starting a run brings the test results to the front.
        live.open_services(cx);
        live.wait_for_status("test:1", ServiceStatus::Running, cx);
        live.stop("test:1", cx);
        live.wait_for_status("test:1", ServiceStatus::Stopped, cx);
        live.wait_for_status("test:2", ServiceStatus::Finished, cx);
        live.wait_for_status("test:3", ServiceStatus::Failed { exit_code: Some(3) }, cx);
    }
}
