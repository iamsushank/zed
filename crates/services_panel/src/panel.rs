use std::collections::{HashMap, HashSet};

use anyhow::Context as _;
use db::kvp::KeyValueStore;
use debugger_ui::debugger_panel::DebugPanel;
use gpui::{
    Action, App, AsyncWindowContext, ClickEvent, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, MouseDownEvent, Pixels, Point, ScrollHandle, Subscription, Task,
    WeakEntity, Window, actions, anchored, deferred, px,
};
use project::Project;
use run_configurations::{RunConfigurationType, config_icon};
use serde::{Deserialize, Serialize};
use terminal::{TaskStatus, Terminal};
use terminal_view::terminal_panel::TerminalPanel;
use test_runner::{TestFramework, TestRunnerPanel};
use ui::{
    Button, ButtonStyle, ContextMenu, Icon, IconButton, IconName, IconSize, Label, LabelCommon,
    LabelSize, ListItem, ListItemSpacing, Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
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

pub fn init(cx: &mut App) {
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
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let group_by_type = serialized
            .and_then(|state| state.group_by_type)
            .unwrap_or(true);
        let order = ServiceOrder::new();
        let tree = build_tree(&[], &[], &order);

        let mut subscriptions = Vec::new();
        if let Some(workspace_entity) = workspace.upgrade() {
            subscriptions.push(cx.subscribe(&workspace_entity, |this, _, event, cx| {
                if matches!(
                    event,
                    workspace::Event::ItemAdded { .. } | workspace::Event::ItemRemoved { .. }
                ) {
                    this.schedule_session_refresh(cx);
                }
            }));
        }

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
        match kind {
            SessionKind::Terminal { terminal_id } => {
                let Some(terminal) = self
                    .terminal_handles
                    .get(&terminal_id)
                    .and_then(WeakEntity::upgrade)
                else {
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
        self.selected_key = Some(key.clone());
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

        ListItem::new(("services-type", row_index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .indent_level(row.indent)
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
                            Label::new(detail)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
                if event.click_count() == 2 {
                    this.toggle_type_expanded(config_type, cx);
                }
            }))
            .into_any_element()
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

        ListItem::new(("services-config", row_index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .indent_level(row.indent)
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
                        Label::new(status_label)
                            .size(LabelSize::Small)
                            .color(status_color),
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
            ))
            .into_any_element()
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

        ListItem::new(("services-session", row_index))
            .inset(true)
            .spacing(ListItemSpacing::Dense)
            .indent_level(row.indent)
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
                        Label::new(status_label)
                            .size(LabelSize::Small)
                            .color(status_color),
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
            ))
            .into_any_element()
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
                self.render_session_detail(session, cx)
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
                if event.keystroke.key == "enter" && !event.keystroke.modifiers.modified() {
                    this.activate_selected(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_toolbar(cx))
            .child(if self.tree.is_empty() {
                v_flex()
                    .flex_1()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(
                        Label::new("No services configured.")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .into_any_element()
            } else {
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(
                        v_flex()
                            .id("services-panel-tree")
                            .w(px(TREE_PANEL_WIDTH))
                            .flex_none()
                            .h_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.tree_scroll_handle)
                            .border_r_1()
                            .border_color(cx.theme().colors().border)
                            .children(tree_rows),
                    )
                    .child(
                        v_flex()
                            .id("services-panel-detail")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_detail(cx)),
                    )
                    .into_any_element()
            })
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
        if active {
            self.schedule_full_refresh(window, cx);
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
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::Path;
    use std::sync::Arc;
    use task::{SpawnInTerminal, TaskTemplate};
    use workspace::AppState;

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
}
