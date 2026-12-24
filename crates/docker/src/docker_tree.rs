use crate::client::{ComposeOperation, ContainerOperation, PruneTarget};
use crate::dialogs::{ConnectionDialog, save_connection};
use crate::docker_detail::{DockerDetail, Tab};
use crate::model::DockerContainer;
use crate::operations::{Operations, Question, ask};
use crate::store::{Connection, ConnectionStatus, DockerStore};
use crate::tree::{Group, Node, NodeKey, published_ports};
use crate::{DockerSettings, set_last_connection};
use collections::HashSet;
use gpui::{
    ClipboardItem, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, MouseDownEvent,
    Pixels, Point, Subscription, WeakEntity, anchored, deferred,
};
use project::Project;
use settings::{Settings as _, SettingsContent, update_settings_file};
use ui::{
    ContextMenu, ContextMenuEntry, Disclosure, IconButton, ListItem, ListItemSpacing, Tooltip,
    prelude::*,
};
use util::ResultExt as _;
use workspace::Workspace;

const INDENT_STEP: f32 = 12.;

pub enum DockerTreeEvent {
    /// The user selected something, or the selected connection is gone.
    SelectionChanged,
}

/// A node of a connection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodePath {
    pub connection: String,
    pub key: NodeKey,
}

/// The Docker connections with their containers, images, volumes and networks.
pub struct DockerTree {
    pub(crate) store: Entity<DockerStore>,
    workspace: WeakEntity<Workspace>,
    detail: Entity<DockerDetail>,
    focus_handle: FocusHandle,
    selection: Option<NodePath>,
    /// Nodes that are not in the state of [`is_expanded_at_first`].
    toggled: HashSet<NodePath>,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    _subscription: Subscription,
}

fn is_expanded_at_first(key: &NodeKey) -> bool {
    matches!(key, NodeKey::Compose(_) | NodeKey::Group(Group::Containers))
}

impl EventEmitter<DockerTreeEvent> for DockerTree {}

impl Focusable for DockerTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DockerTree {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = cx.new(|cx| DockerStore::new(project.clone(), cx));
        let detail =
            cx.new(|cx| DockerDetail::new(store.clone(), workspace.clone(), project, window, cx));
        let subscription = cx.observe(&store, |this, store, cx| {
            let is_gone = this.selection.as_ref().is_some_and(|selection| {
                store.read(cx).connection(&selection.connection).is_none()
            });
            if is_gone {
                this.clear_selection(cx);
                cx.emit(DockerTreeEvent::SelectionChanged);
            }
            cx.notify();
        });
        Self {
            store,
            workspace,
            detail,
            focus_handle: cx.focus_handle(),
            selection: None,
            toggled: HashSet::default(),
            context_menu: None,
            _subscription: subscription,
        }
    }

    /// What is selected, in full.
    pub fn detail(&self) -> &Entity<DockerDetail> {
        &self.detail
    }

    pub fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.take().is_some() {
            self.detail.update(cx, |detail, cx| detail.clear(cx));
            cx.notify();
        }
    }

    /// Docker only runs while the tree can be seen.
    pub fn set_visible(&mut self, is_visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.store
            .update(cx, |store, cx| store.set_visible(is_visible, cx));
        self.detail
            .update(cx, |detail, cx| detail.set_visible(is_visible, window, cx));
    }

    pub(crate) fn select(
        &mut self,
        path: NodePath,
        tab: Option<Tab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        set_last_connection(&path.connection, cx);
        self.detail.update(cx, |detail, cx| {
            detail.select(path.clone(), tab, window, cx)
        });
        self.selection = Some(path);
        cx.emit(DockerTreeEvent::SelectionChanged);
        cx.notify();
    }

    fn is_expanded(&self, path: &NodePath) -> bool {
        is_expanded_at_first(&path.key) != self.toggled.contains(path)
    }

    pub(crate) fn toggle(&mut self, path: NodePath, cx: &mut Context<Self>) {
        if path.key == NodeKey::Connection {
            self.store.update(cx, |store, cx| {
                let is_expanded = store
                    .connection(&path.connection)
                    .is_some_and(|connection| connection.is_expanded);
                store.set_expanded(&path.connection, !is_expanded, cx);
            });
        } else {
            if !self.toggled.remove(&path) {
                self.toggled.insert(path);
            }
            cx.notify();
        }
    }

    fn operations(&self, connection: &str) -> Operations {
        Operations {
            store: self.store.clone(),
            workspace: self.workspace.clone(),
            connection: connection.to_owned(),
        }
    }

    fn deploy_context_menu(
        &mut self,
        path: NodePath,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(path.clone(), None, window, cx);
        let Some(menu) = self.context_menu_for(&path, window, cx) else {
            return;
        };
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn context_menu_for(
        &self,
        path: &NodePath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ContextMenu>> {
        let operations = self.operations(&path.connection);
        let filters = DockerSettings::get_global(cx).filters();
        let tree = cx.weak_entity();
        let connection = self.store.read(cx).connection(&path.connection)?;
        let node = connection.snapshot.find(&path.key);
        let builder: Box<dyn FnOnce(ContextMenu) -> ContextMenu> = match (&path.key, node) {
            (NodeKey::Connection, _) => {
                let is_supported = self.store.read(cx).unsupported_reason(cx).is_none();
                let is_connected = connection.is_connected();
                let is_disconnected = connection.status == ConnectionStatus::Disconnected;
                let settings = connection.settings.clone();
                let is_configured = DockerSettings::get_global(cx).is_configured(&path.connection);
                Box::new(move |menu| {
                    connection_menu(
                        menu,
                        operations,
                        settings,
                        ConnectionMenuState {
                            is_supported,
                            is_connected,
                            is_disconnected,
                            is_configured,
                        },
                    )
                })
            }
            (_, Some(Node::Group(group, _))) => {
                Box::new(move |menu| group_menu(menu, operations, group, filters))
            }
            (_, Some(Node::Compose(project, _))) => {
                let project = project.to_owned();
                let has_files = !connection
                    .snapshot
                    .compose_project(&project)
                    .files
                    .is_empty();
                Box::new(move |menu| compose_menu(menu, operations, project, has_files))
            }
            (_, Some(Node::Container(container))) => {
                let container = container.clone();
                let path = path.clone();
                Box::new(move |menu| container_menu(menu, operations, container, path, tree))
            }
            (_, Some(Node::Image(image))) => {
                let reference = image.reference();
                let key = path.key.clone();
                Box::new(move |menu| {
                    menu.entry("Run…", None, {
                        let operations = operations.clone();
                        let reference = reference.clone();
                        move |window, cx| operations.run_image_dialog(reference.clone(), window, cx)
                    })
                    .entry("Add Tag…", None, {
                        let operations = operations.clone();
                        let reference = reference.clone();
                        move |window, cx| operations.tag_dialog(reference.clone(), window, cx)
                    })
                    .entry("Copy Name", None, copy(reference))
                    .separator()
                    .entry("Remove…", None, move |window, cx| {
                        operations.remove(key.clone(), window, cx)
                    })
                })
            }
            (_, Some(Node::Volume(volume))) => {
                let name = volume.name.clone();
                let key = path.key.clone();
                Box::new(move |menu| {
                    menu.entry("Copy Name", None, copy(name)).separator().entry(
                        "Remove…",
                        None,
                        move |window, cx| operations.remove(key.clone(), window, cx),
                    )
                })
            }
            (_, Some(Node::Network(network))) => {
                let name = network.name.clone();
                // Docker's own networks can't be removed.
                let is_built_in = matches!(name.as_str(), "bridge" | "host" | "none");
                let key = path.key.clone();
                Box::new(move |menu| {
                    menu.entry("Copy Name", None, copy(name)).separator().item(
                        ContextMenuEntry::new("Remove…")
                            .disabled(is_built_in)
                            .handler(move |window, cx| operations.remove(key.clone(), window, cx)),
                    )
                })
            }
            (_, None) => return None,
        };
        Some(ContextMenu::build(window, cx, |menu, _, _| builder(menu)))
    }

    fn render_row(&self, path: NodePath, row: Row, cx: &mut Context<Self>) -> gpui::AnyElement {
        let is_selected = self.selection.as_ref() == Some(&path);
        let selector = format!("docker-row-{}", row.label);
        let id = SharedString::from(format!("docker-{}-{:?}", path.connection, path.key));
        div()
            .debug_selector(move || selector)
            .w_full()
            .min_w_0()
            .pl(px(INDENT_STEP * row.depth as f32))
            .child(
                ListItem::new(id.clone())
                    .inset(true)
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(is_selected)
                    .start_slot(
                        h_flex()
                            .gap_1()
                            .map(|this| match row.expanded {
                                Some(is_expanded) => this.child(
                                    Disclosure::new(
                                        SharedString::from(format!("{id}-toggle")),
                                        is_expanded,
                                    )
                                    .on_click({
                                        let path = path.clone();
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle(path.clone(), cx);
                                        })
                                    }),
                                ),
                                None => this.child(div().w(px(16.))),
                            })
                            .child(
                                Icon::new(row.icon)
                                    .size(IconSize::Small)
                                    .color(row.icon_color),
                            ),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1p5()
                            .child(Label::new(row.label).single_line().color(row.label_color))
                            .child(
                                Label::new(row.detail)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                    )
                    .on_click({
                        let path = path.clone();
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            this.select(path.clone(), None, window, cx);
                            if event.click_count() == 2 && row.expanded.is_some() {
                                this.toggle(path.clone(), cx);
                            }
                        })
                    })
                    .on_secondary_mouse_down(cx.listener(
                        move |this, event: &MouseDownEvent, window, cx| {
                            this.deploy_context_menu(path.clone(), event.position, window, cx);
                            cx.stop_propagation();
                        },
                    )),
            )
            .into_any_element()
    }

    fn rows(&self, connection: &Connection, cx: &App) -> Vec<(NodePath, Row)> {
        let filters = DockerSettings::get_global(cx).filters();
        let path = |key: NodeKey| NodePath {
            connection: connection.settings.name.clone(),
            key,
        };
        let detail = match &connection.status {
            ConnectionStatus::Disconnected => "not connected".to_owned(),
            ConnectionStatus::Connecting => "connecting…".to_owned(),
            ConnectionStatus::Connected { server_version, .. } => server_version.clone(),
            ConnectionStatus::NotInstalled => "not installed".to_owned(),
            ConnectionStatus::Unavailable(_) => "not running".to_owned(),
        };
        let mut rows = vec![(
            path(NodeKey::Connection),
            Row {
                depth: 0,
                label: connection.settings.name.clone(),
                detail,
                icon: IconName::Server,
                icon_color: match &connection.status {
                    ConnectionStatus::Connected { .. } => Color::Success,
                    ConnectionStatus::NotInstalled | ConnectionStatus::Unavailable(_) => {
                        Color::Warning
                    }
                    _ => Color::Muted,
                },
                label_color: Color::Default,
                expanded: Some(connection.is_expanded),
            },
        )];
        if !connection.is_expanded || !connection.is_connected() {
            return rows;
        }
        for root in connection.snapshot.roots(filters) {
            let root_path = path(root.key());
            let is_expanded = self.is_expanded(&root_path);
            rows.push((root_path, Row::new(&root, connection, 1, Some(is_expanded))));
            if is_expanded {
                for child in connection.snapshot.children(&root, filters) {
                    rows.push((path(child.key()), Row::new(&child, connection, 2, None)));
                }
            }
        }
        rows
    }
}

struct Row {
    depth: usize,
    label: String,
    detail: String,
    icon: IconName,
    icon_color: Color,
    label_color: Color,
    expanded: Option<bool>,
}

impl Row {
    fn new(node: &Node, connection: &Connection, depth: usize, expanded: Option<bool>) -> Self {
        let busy_id = match node {
            Node::Container(container) => Some(&container.id),
            Node::Image(image) => Some(&image.id),
            Node::Volume(volume) => Some(&volume.name),
            Node::Network(network) => Some(&network.id),
            Node::Group(..) | Node::Compose(..) => None,
        };
        let progress = busy_id.and_then(|id| connection.progress(id));
        let (icon, icon_color) = match node {
            Node::Container(container) => (IconName::Box, state_color(container)),
            Node::Compose(_, containers) => (
                IconName::Blocks,
                if containers.iter().any(|container| container.running()) {
                    Color::Success
                } else {
                    Color::Muted
                },
            ),
            Node::Group(Group::Containers, _) => (IconName::Box, Color::Muted),
            Node::Group(Group::Images, _) | Node::Image(_) => (IconName::Image, Color::Muted),
            Node::Group(Group::Volumes, _) | Node::Volume(_) => (IconName::Archive, Color::Muted),
            Node::Group(Group::Networks, _) | Node::Network(_) => (IconName::Public, Color::Muted),
        };
        let is_stopped = matches!(node, Node::Container(container) if !container.running());
        Self {
            depth,
            label: node.label(),
            detail: progress.map_or_else(|| node.detail(), str::to_owned),
            icon,
            icon_color,
            label_color: if is_stopped {
                Color::Muted
            } else {
                Color::Default
            },
            expanded,
        }
    }
}

pub(crate) fn state_color(container: &DockerContainer) -> Color {
    match container.state.as_str() {
        "running" if container.status.contains("(unhealthy)") => Color::Error,
        "running" => Color::Success,
        "paused" | "restarting" => Color::Warning,
        "dead" => Color::Error,
        _ => Color::Muted,
    }
}

fn copy(text: String) -> impl Fn(&mut Window, &mut App) + 'static {
    move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
}

fn update_docker_settings(
    workspace: &WeakEntity<Workspace>,
    cx: &mut App,
    update: impl FnOnce(&mut SettingsContent) + Send + 'static,
) {
    let fs = workspace.read_with(cx, |workspace, _| workspace.app_state().fs.clone());
    if let Some(fs) = fs.log_err() {
        update_settings_file(fs, cx, move |settings, _| update(settings));
    }
}

struct ConnectionMenuState {
    is_supported: bool,
    is_connected: bool,
    is_disconnected: bool,
    is_configured: bool,
}

fn connection_menu(
    menu: ContextMenu,
    operations: Operations,
    settings: crate::ConnectionSettings,
    state: ConnectionMenuState,
) -> ContextMenu {
    let entry =
        |label: &'static str, is_enabled: bool, handler: fn(&Operations, &mut Window, &mut App)| {
            let operations = operations.clone();
            ContextMenuEntry::new(label)
                .disabled(!is_enabled)
                .handler(move |window, cx| handler(&operations, window, cx))
        };
    let menu = if state.is_disconnected {
        menu.item(entry("Connect", state.is_supported, |operations, _, cx| {
            operations
                .store
                .update(cx, |store, cx| store.connect(&operations.connection, cx));
        }))
    } else {
        menu.item(entry("Disconnect", true, |operations, _, cx| {
            operations
                .store
                .update(cx, |store, cx| store.disconnect(&operations.connection, cx));
        }))
        .item(entry("Refresh", true, |operations, _, cx| {
            operations
                .store
                .update(cx, |store, cx| store.refresh(&operations.connection, cx));
        }))
    };
    menu.separator()
        .item(entry(
            "Pull Image…",
            state.is_connected,
            |operations, window, cx| operations.pull_dialog(window, cx),
        ))
        .item(entry(
            "Remove Everything Unused…",
            state.is_connected,
            |operations, window, cx| operations.prune(PruneTarget::System, window, cx),
        ))
        .separator()
        .entry("Edit Connection…", None, {
            let workspace = operations.workspace.clone();
            move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        ConnectionDialog::open(workspace, Some(settings.clone()), window, cx);
                    })
                    .log_err();
            }
        })
        .entry("Add Connection…", None, {
            let workspace = operations.workspace.clone();
            move |window, cx| open_connection_dialog(&workspace, window, cx)
        })
        .item(entry(
            "Remove Connection…",
            state.is_configured,
            |operations, window, cx| remove_connection(operations.clone(), window, cx),
        ))
}

pub(crate) fn open_connection_dialog(
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    workspace
        .update(cx, |workspace, cx| {
            ConnectionDialog::open(workspace, None, window, cx);
        })
        .log_err();
}

fn remove_connection(operations: Operations, window: &mut Window, cx: &mut App) {
    let question = Question {
        title: format!("Remove the connection “{}”?", operations.connection),
        detail: "Only the entry in your settings is removed. Nothing changes in Docker.".into(),
        answers: vec!["Remove"],
    };
    window
        .spawn(cx, async move |cx| {
            if ask(&question, cx).await.is_some() {
                cx.update(|_, cx| {
                    save_connection(
                        &operations.workspace,
                        Some(operations.connection.clone()),
                        None,
                        cx,
                    );
                })
                .log_err();
            }
        })
        .detach();
}

fn group_menu(
    menu: ContextMenu,
    operations: Operations,
    group: Group,
    filters: crate::tree::Filters,
) -> ContextMenu {
    let prune = |label: &'static str, target: PruneTarget| {
        let operations = operations.clone();
        ContextMenuEntry::new(label).handler(move |window, cx| operations.prune(target, window, cx))
    };
    match group {
        Group::Containers => {
            let workspace = operations.workspace.clone();
            let is_shown = filters.show_stopped_containers;
            menu.toggleable_entry(
                "Show Stopped Containers",
                is_shown,
                IconPosition::Start,
                None,
                move |_, cx| {
                    update_docker_settings(&workspace, cx, move |settings| {
                        settings
                            .docker
                            .get_or_insert_default()
                            .show_stopped_containers = Some(!is_shown);
                    })
                },
            )
            .separator()
            .item(prune("Remove Stopped…", PruneTarget::Containers))
        }
        Group::Images => {
            let workspace = operations.workspace.clone();
            let is_shown = filters.show_untagged_images;
            menu.entry("Pull Image…", None, {
                let operations = operations.clone();
                move |window, cx| operations.pull_dialog(window, cx)
            })
            .toggleable_entry(
                "Show Untagged Images",
                is_shown,
                IconPosition::Start,
                None,
                move |_, cx| {
                    update_docker_settings(&workspace, cx, move |settings| {
                        settings.docker.get_or_insert_default().show_untagged_images =
                            Some(!is_shown);
                    })
                },
            )
            .separator()
            .item(prune("Remove Untagged…", PruneTarget::DanglingImages))
            .item(prune("Remove Unused…", PruneTarget::UnusedImages))
        }
        Group::Networks => menu.item(prune("Remove Unused…", PruneTarget::Networks)),
        Group::Volumes => menu.item(prune("Remove Unused…", PruneTarget::Volumes)),
    }
}

fn compose_menu(
    menu: ContextMenu,
    operations: Operations,
    project: String,
    has_files: bool,
) -> ContextMenu {
    let entry = |label: &'static str, operation: ComposeOperation| {
        let operations = operations.clone();
        let project = project.clone();
        ContextMenuEntry::new(label)
            .handler(move |window, cx| operations.compose(project.clone(), operation, window, cx))
    };
    menu.item(entry("Up", ComposeOperation::Up).disabled(!has_files))
        .item(entry("Start", ComposeOperation::Start))
        .item(entry("Stop", ComposeOperation::Stop))
        .item(entry("Restart", ComposeOperation::Restart))
        .item(entry("Show Logs", ComposeOperation::Logs))
        .separator()
        .item(entry("Down…", ComposeOperation::Down))
        .item(entry(
            "Down with Volumes…",
            ComposeOperation::DownWithVolumes,
        ))
}

fn container_menu(
    menu: ContextMenu,
    operations: Operations,
    container: DockerContainer,
    path: NodePath,
    tree: WeakEntity<DockerTree>,
) -> ContextMenu {
    let change = |label: &'static str, operation: ContainerOperation| {
        let operations = operations.clone();
        let id = container.id.clone();
        ContextMenuEntry::new(label).handler(move |window, cx| {
            operations.change_containers(vec![id.clone()], operation, window, cx)
        })
    };
    let terminal = |label: &'static str, as_root: bool| {
        let operations = operations.clone();
        let id = container.id.clone();
        let name = container.name.clone();
        ContextMenuEntry::new(label)
            .disabled(container.state != "running")
            .handler(move |window, cx| {
                operations.open_terminal(id.clone(), name.clone(), as_root, window, cx)
            })
    };
    let show = |label: &'static str, tab: Tab| {
        let tree = tree.clone();
        let path = path.clone();
        ContextMenuEntry::new(label).handler(move |window, cx| {
            tree.update(cx, |tree, cx| {
                tree.select(path.clone(), Some(tab), window, cx)
            })
            .log_err();
        })
    };
    let menu = match container.state.as_str() {
        "paused" => menu
            .item(change("Resume", ContainerOperation::Unpause))
            .item(change("Stop", ContainerOperation::Stop)),
        _ if container.running() => menu
            .item(change("Stop", ContainerOperation::Stop))
            .item(change("Restart", ContainerOperation::Restart))
            .item(change("Pause", ContainerOperation::Pause)),
        _ => menu.item(change("Start", ContainerOperation::Start)),
    };
    let mut menu = menu
        .separator()
        .item(terminal("Open Terminal", false))
        .item(terminal("Open Terminal as Root", true))
        .item(show("Show Log", Tab::Log))
        .item(show("Show Statistics", Tab::Stats).disabled(!container.running()))
        .item(show("Inspect", Tab::Inspect));
    if container.state == "running" {
        for (port, _) in published_ports(&container.ports) {
            menu = menu.entry(format!("Open localhost:{port}"), None, move |_, cx| {
                cx.open_url(&format!("http://localhost:{port}"))
            });
        }
    }
    let key = NodeKey::Container(container.id.clone());
    menu.separator()
        .entry("Copy Name", None, copy(container.name.clone()))
        .entry("Copy ID", None, copy(container.id.clone()))
        .separator()
        .entry("Remove…", None, move |window, cx| {
            operations.remove(key.clone(), window, cx)
        })
}

impl Render for DockerTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let mut sections = Vec::new();
        for connection in store.connections() {
            let message = match &connection.status {
                _ if !connection.is_expanded => None,
                ConnectionStatus::NotInstalled => Some((
                    "The docker command line tool was not found.".to_owned(),
                    true,
                )),
                ConnectionStatus::Unavailable(_) => Some((
                    "Docker is not running or can't be reached.".to_owned(),
                    true,
                )),
                _ if connection.errors.is_empty() => None,
                _ => Some((
                    connection
                        .errors
                        .iter()
                        .map(|(label, error)| format!("{label}: {error}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    false,
                )),
            };
            sections.push((
                connection.settings.name.clone(),
                self.rows(connection, cx),
                message,
            ));
        }
        let mut elements = Vec::new();
        for (name, rows, message) in sections {
            for (path, row) in rows {
                elements.push(self.render_row(path, row, cx));
            }
            if let Some((message, can_retry)) = message {
                elements.push(
                    v_flex()
                        .debug_selector(|| "docker-message".into())
                        .pl(px(INDENT_STEP * 2. + 16.))
                        .pr_2()
                        .py_1()
                        .gap_1()
                        .child(
                            Label::new(message)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .when(can_retry, |this| {
                            this.child(
                                h_flex().child(
                                    Button::new(
                                        SharedString::from(format!("docker-retry-{name}")),
                                        "Try Again",
                                    )
                                    .label_size(LabelSize::Small)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.store
                                                .update(cx, |store, cx| store.connect(&name, cx));
                                        },
                                    )),
                                ),
                            )
                        })
                        .into_any_element(),
                );
            }
        }
        let workspace = self.workspace.clone();
        v_flex()
            .id("docker-tree")
            .debug_selector(|| "docker-tree".into())
            .key_context("DockerTree")
            .track_focus(&self.focus_handle)
            .w_full()
            .child(
                h_flex()
                    .px_2()
                    .pt_1()
                    .justify_between()
                    .child(
                        Label::new("Docker")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        IconButton::new("docker-add-connection", IconName::Plus)
                            .icon_size(IconSize::XSmall)
                            .aria_label("Add Docker Connection")
                            .tooltip(Tooltip::text("Add Docker Connection"))
                            .on_click(move |_, window, cx| {
                                open_connection_dialog(&workspace, window, cx)
                            }),
                    ),
            )
            .children(elements)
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
