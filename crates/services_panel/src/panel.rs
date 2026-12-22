use std::collections::HashSet;

use anyhow::Context as _;
use db::kvp::KeyValueStore;
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Pixels, ScrollHandle, Task, WeakEntity, Window, actions, px,
};
use project::Project;
use run_configurations::{RunConfigurationType, config_icon};
use serde::{Deserialize, Serialize};
use ui::{
    Icon, IconButton, IconName, IconSize, Label, LabelCommon, LabelSize, ListItem, ListItemSpacing,
    Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::model::{
    ServiceConfig, ServiceConfigNode, ServiceNodeKey, ServiceOrder, ServiceSession, ServiceStatus,
    ServiceTree, ServiceTypeGroup, VisibleServiceRow, build_tree,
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

pub struct ServicesPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    #[allow(dead_code)]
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
    pending_serialization: Task<()>,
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

        Self {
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
            pending_serialization: Task::ready(()),
        }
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

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_config = self.selected_config();
        let can_run = selected_config.is_some_and(|node| !node.deleted);
        let can_debug =
            selected_config.is_some_and(|node| !node.deleted && node.config.debuggable);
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
                .on_click(cx.listener(|_, _, window, cx| {
                    window.dispatch_action(RunSelected.boxed_clone(), cx);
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
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(DebugSelected.boxed_clone(), cx);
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
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(StopSelected.boxed_clone(), cx);
                    })),
            )
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(cx.theme().colors().border))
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
        let running_detail = (group.running_count > 0)
            .then(|| format!("{} running", group.running_count));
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
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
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
                    .when(row.expanded.is_none(), |this| {
                        this.child(div().w(px(12.)))
                    })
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
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
            }))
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
        let status_label = session.status.label();
        let label_color = if session.status.is_dim() {
            Color::Muted
        } else {
            Color::Default
        };
        let status_color = Self::status_color(session.status);
        let icon = match session.kind {
            crate::model::SessionKind::Terminal { .. } => IconName::Terminal,
            crate::model::SessionKind::Debug { .. } => IconName::Debug,
            crate::model::SessionKind::TestRun { .. } => IconName::Check,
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
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_key(Some(key_for_select.clone()), cx);
            }))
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

    fn render_detail(&self, _cx: &mut Context<Self>) -> impl IntoElement {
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
                        Label::new(format!(
                            "Type: {}",
                            node.config.config_type.label()
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .when(node.deleted, |this| {
                        this.child(
                            Label::new("Configuration was deleted")
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        )
                    })
                    .into_any_element()
            }
            ServiceNodeKey::Session { id } => {
                let Some((_, session)) = self.tree.find_session(id) else {
                    return div().into_any_element();
                };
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
                    .into_any_element()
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
            .child(self.render_toolbar(cx))
            .child(
                if self.tree.is_empty() {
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
                },
            )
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

    fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_visible = active;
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
