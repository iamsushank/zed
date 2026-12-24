use crate::client::{
    ComposeOperation, ContainerOperation, DockerClient, DockerObject, NOT_INSTALLED, history_args,
    inspect_args, top_args,
};
use crate::docker_tree::{NodePath, state_color};
use crate::log_view::LogView;
use crate::model::{
    DockerContainerResourceInspect, DockerImageLayer, DockerProcessList,
    parse_container_resource_inspect, parse_container_top, parse_image_history, short_id,
};
use crate::operations::Operations;
use crate::secrets::{mask_inspection, mask_text, mask_value};
use crate::stats::{StatsView, format_bytes};
use crate::store::{ConnectionStatus, DockerStore};
use crate::tree::{Node, NodeKey, published_ports};
use anyhow::{Context as _, Result};
use editor::Editor;
use gpui::{Entity, Subscription, Task, WeakEntity};
use project::Project;
use serde_json::Value;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Overview,
    Log,
    Stats,
    Processes,
    Layers,
    Inspect,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Log => "Log",
            Self::Stats => "Statistics",
            Self::Processes => "Processes",
            Self::Layers => "Layers",
            Self::Inspect => "Inspect",
        }
    }

    fn for_node(key: &NodeKey) -> &'static [Self] {
        match key {
            NodeKey::Container(_) => &[
                Self::Overview,
                Self::Log,
                Self::Stats,
                Self::Processes,
                Self::Inspect,
            ],
            NodeKey::Image { .. } => &[Self::Overview, Self::Layers, Self::Inspect],
            NodeKey::Volume(_) | NodeKey::Network(_) => &[Self::Overview, Self::Inspect],
            NodeKey::Connection | NodeKey::Group(_) | NodeKey::Compose(_) => &[],
        }
    }
}

/// What `docker inspect` reports. It holds secrets, so only [`shown_inspection`] is displayed.
pub(crate) struct Inspection {
    value: Value,
    resources: Option<DockerContainerResourceInspect>,
}

pub(crate) enum Content {
    Empty,
    Loading,
    Failed(SharedString),
    Inspection(Inspection),
    Log(Entity<LogView>),
    Stats(Entity<StatsView>),
    Processes(DockerProcessList),
    Layers(Vec<DockerImageLayer>),
}

/// Shows the selected node of the Docker tree. The docker processes behind a tab end when another
/// tab or node is selected and when the tool window is hidden.
pub struct DockerDetail {
    store: Entity<DockerStore>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    selection: Option<NodePath>,
    pub(crate) tab: Tab,
    is_visible: bool,
    show_secrets: bool,
    show_timestamps: bool,
    pub(crate) content: Content,
    inspect_editor: Option<Entity<Editor>>,
    /// The state of the selected container when `content` was loaded.
    loaded_state: Option<String>,
    load: Option<Task<()>>,
    _subscription: Subscription,
}

fn shown_inspection(inspection: &Inspection, show_secrets: bool) -> Value {
    let mut value = inspection.value.clone();
    if !show_secrets {
        mask_inspection(&mut value);
    }
    value
}

fn text_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn parse_inspection(text: &str, object: DockerObject) -> Result<Inspection> {
    let value: Value =
        serde_json::from_str(text).context("docker inspect did not answer with JSON")?;
    let value = match value {
        Value::Array(items) => items
            .into_iter()
            .next()
            .context("docker inspect found nothing")?,
        value => value,
    };
    Ok(Inspection {
        value,
        resources: (object == DockerObject::Container)
            .then(|| parse_container_resource_inspect(text))
            .flatten(),
    })
}

impl DockerDetail {
    pub(crate) fn new(
        store: Entity<DockerStore>,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe_in(&store, window, |this, _, window, cx| {
            // A container that starts has a new log, new processes and new statistics.
            if this.is_visible && this.current_state(cx) != this.loaded_state {
                this.reload(window, cx);
            }
            cx.notify();
        });
        Self {
            store,
            workspace,
            project,
            selection: None,
            tab: Tab::Overview,
            is_visible: false,
            show_secrets: false,
            show_timestamps: false,
            content: Content::Empty,
            inspect_editor: None,
            loaded_state: None,
            load: None,
            _subscription: subscription,
        }
    }

    pub(crate) fn select(
        &mut self,
        selection: NodePath,
        tab: Option<Tab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.as_ref() == Some(&selection) && tab.is_none_or(|tab| tab == self.tab) {
            return;
        }
        if self.selection.as_ref() != Some(&selection) {
            self.show_secrets = false;
        }
        let tabs = Tab::for_node(&selection.key);
        self.tab = tab
            .or(Some(self.tab))
            .filter(|tab| tabs.contains(tab))
            .unwrap_or(Tab::Overview);
        self.selection = Some(selection);
        self.reload(window, cx);
    }

    pub(crate) fn select_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.reload(window, cx);
        }
    }

    pub(crate) fn set_visible(
        &mut self,
        is_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_visible != is_visible {
            self.is_visible = is_visible;
            self.reload(window, cx);
        }
    }

    pub(crate) fn set_show_secrets(
        &mut self,
        show_secrets: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_secrets = show_secrets;
        self.update_inspect_editor(window, cx);
        cx.notify();
    }

    /// `None` when the connection or the node is gone.
    fn current_state(&self, cx: &App) -> Option<String> {
        let selection = self.selection.as_ref()?;
        let connection = self.store.read(cx).connection(&selection.connection)?;
        if !connection.is_connected() {
            return None;
        }
        Some(match connection.snapshot.find(&selection.key)? {
            Node::Container(container) => container.state.clone(),
            _ => String::new(),
        })
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.selection = None;
        self.reset(cx);
    }

    /// Ends the docker processes behind the content.
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.load = None;
        self.content = Content::Empty;
        self.inspect_editor = None;
        self.loaded_state = None;
        cx.notify();
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(cx);
        if !self.is_visible {
            return;
        }
        self.loaded_state = self.current_state(cx);
        let (Some(state), Some(selection)) = (self.loaded_state.clone(), self.selection.clone())
        else {
            return;
        };
        let (object, id) = match &selection.key {
            NodeKey::Container(id) => (DockerObject::Container, id.clone()),
            NodeKey::Image { id, .. } => (DockerObject::Image, id.clone()),
            NodeKey::Volume(name) => (DockerObject::Volume, name.clone()),
            NodeKey::Network(id) => (DockerObject::Network, id.clone()),
            NodeKey::Connection | NodeKey::Group(_) | NodeKey::Compose(_) => return,
        };
        let client = self
            .store
            .update(cx, |store, cx| store.client(&selection.connection, cx));
        let Some(client) = client.log_err() else {
            return;
        };
        let is_running = matches!(state.as_str(), "running" | "paused" | "restarting");
        match self.tab {
            Tab::Overview | Tab::Inspect => {
                self.load(
                    &client,
                    inspect_args(object, &id),
                    window,
                    cx,
                    move |text| parse_inspection(text, object).map(Content::Inspection),
                );
            }
            Tab::Log => {
                let workspace = self.workspace.clone();
                let project = self.project.clone();
                let show_timestamps = self.show_timestamps;
                let log = cx.new(|cx| {
                    LogView::new(
                        client,
                        &id,
                        show_timestamps,
                        workspace,
                        &project,
                        window,
                        cx,
                    )
                });
                self.content = Content::Log(log);
            }
            Tab::Stats | Tab::Processes if !is_running => {
                self.content = Content::Failed("The container is not running.".into());
            }
            Tab::Stats => {
                self.content = Content::Stats(cx.new(|cx| StatsView::new(client, &id, cx)));
            }
            Tab::Processes => {
                self.load(&client, top_args(&id), window, cx, |text| {
                    Ok(Content::Processes(parse_container_top(text)))
                });
            }
            Tab::Layers => {
                self.load(&client, history_args(&id), window, cx, |text| {
                    Ok(Content::Layers(parse_image_history(text)))
                });
            }
        }
    }

    fn load(
        &mut self,
        client: &DockerClient,
        args: Result<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        parse: impl FnOnce(&str) -> Result<Content> + 'static,
    ) {
        self.content = Content::Loading;
        let query = client.query(args);
        self.load = Some(cx.spawn_in(window, async move |this, cx| {
            let content = match query.await.and_then(|text| parse(&text)) {
                Ok(content) => content,
                Err(error) => Content::Failed(error.to_string().into()),
            };
            this.update_in(cx, |this, window, cx| {
                this.content = content;
                this.update_inspect_editor(window, cx);
                cx.notify();
            })
            .log_err();
        }));
    }

    fn update_inspect_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Content::Inspection(inspection), Tab::Inspect) = (&self.content, self.tab) else {
            return;
        };
        let value = shown_inspection(inspection, self.show_secrets);
        let Some(text) = serde_json::to_string_pretty(&value).log_err() else {
            return;
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_text(text, window, cx);
            editor.set_read_only(true);
            editor
        });
        let languages = self.project.read(cx).languages().clone();
        let buffer = editor.read(cx).buffer().read(cx).as_singleton();
        if let Some(buffer) = buffer {
            cx.spawn(async move |_, cx| {
                if let Some(json) = languages.language_for_name("JSON").await.log_err() {
                    buffer.update(cx, |buffer, cx| buffer.set_language(Some(json), cx));
                }
            })
            .detach();
        }
        self.inspect_editor = Some(editor);
    }

    fn operations(&self, connection: &str) -> Operations {
        Operations {
            store: self.store.clone(),
            workspace: self.workspace.clone(),
            connection: connection.to_owned(),
        }
    }

    fn render_connection(
        &self,
        name: &str,
        status: &ConnectionStatus,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let unsupported = self.store.read(cx).unsupported_reason(cx);
        let text = match (unsupported, status) {
            (Some(reason), _) => reason.to_owned(),
            (None, ConnectionStatus::Disconnected) => {
                "Connect to see the containers, images, volumes and networks. Docker is not \
                 started for you."
                    .to_owned()
            }
            (None, ConnectionStatus::Connecting) => "Connecting…".to_owned(),
            (
                None,
                ConnectionStatus::Connected {
                    server_version,
                    context,
                },
            ) => match context {
                Some(context) => format!("Docker {server_version}, context “{context}”"),
                None => format!("Docker {server_version}"),
            },
            (None, ConnectionStatus::NotInstalled) => NOT_INSTALLED.to_owned(),
            (None, ConnectionStatus::Unavailable(message)) => format!(
                "Docker is not running or can't be reached. Start it, then try again.\n\n{message}"
            ),
        };
        let can_disconnect = *status != ConnectionStatus::Disconnected;
        let connect_label = match status {
            ConnectionStatus::Disconnected => Some("Connect"),
            ConnectionStatus::NotInstalled | ConnectionStatus::Unavailable(_) => Some("Try Again"),
            _ => None,
        };
        let name = name.to_owned();
        page()
            .debug_selector(|| "docker-connection-status".into())
            .child(Label::new(name.clone()))
            .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
            .child(
                h_flex()
                    .gap_2()
                    .children(
                        connect_label
                            .filter(|_| unsupported.is_none())
                            .map(|label| {
                                let name = name.clone();
                                Button::new("docker-connect", label)
                                    .style(ButtonStyle::Filled)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.store.update(cx, |store, cx| store.connect(&name, cx));
                                    }))
                            }),
                    )
                    .when(can_disconnect, |this| {
                        this.child(Button::new("docker-disconnect", "Disconnect").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.store
                                    .update(cx, |store, cx| store.disconnect(&name, cx));
                            }),
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_actions(&self, selection: &NodePath, node: &Node) -> Vec<Button> {
        let operations = self.operations(&selection.connection);
        let key = selection.key.clone();
        match node {
            Node::Container(container) => {
                let change = |label: &'static str, operation: ContainerOperation| {
                    let operations = operations.clone();
                    let id = container.id.clone();
                    Button::new(label, label).on_click(move |_, window, cx| {
                        operations.change_containers(vec![id.clone()], operation, window, cx)
                    })
                };
                let mut buttons = match container.state.as_str() {
                    "paused" => vec![
                        change("Resume", ContainerOperation::Unpause),
                        change("Stop", ContainerOperation::Stop),
                    ],
                    _ if container.running() => vec![
                        change("Stop", ContainerOperation::Stop),
                        change("Restart", ContainerOperation::Restart),
                    ],
                    _ => vec![change("Start", ContainerOperation::Start)],
                };
                if container.state == "running" {
                    let operations = operations.clone();
                    let id = container.id.clone();
                    let name = container.name.clone();
                    buttons.push(Button::new("terminal", "Open Terminal").on_click(
                        move |_, window, cx| {
                            operations.open_terminal(id.clone(), name.clone(), false, window, cx)
                        },
                    ));
                }
                buttons.push(
                    Button::new("remove", "Remove…")
                        .on_click(move |_, window, cx| operations.remove(key.clone(), window, cx)),
                );
                buttons
            }
            Node::Image(image) => {
                let reference = image.reference();
                vec![
                    Button::new("run", "Run…").on_click({
                        let operations = operations.clone();
                        move |_, window, cx| {
                            operations.run_image_dialog(reference.clone(), window, cx)
                        }
                    }),
                    Button::new("remove", "Remove…")
                        .on_click(move |_, window, cx| operations.remove(key.clone(), window, cx)),
                ]
            }
            Node::Volume(_) => vec![
                Button::new("remove", "Remove…")
                    .on_click(move |_, window, cx| operations.remove(key.clone(), window, cx)),
            ],
            Node::Compose(project, containers) => {
                let change = |label: &'static str, operation: ComposeOperation| {
                    let operations = operations.clone();
                    let project = (*project).to_owned();
                    Button::new(label, label).on_click(move |_, window, cx| {
                        operations.compose(project.clone(), operation, window, cx)
                    })
                };
                let is_running = containers.iter().any(|container| container.running());
                vec![
                    if is_running {
                        change("Stop", ComposeOperation::Stop)
                    } else {
                        change("Start", ComposeOperation::Start)
                    },
                    change("Show Logs", ComposeOperation::Logs),
                    change("Down…", ComposeOperation::Down),
                ]
            }
            Node::Network(_) | Node::Group(..) => Vec::new(),
        }
    }

    fn render_overview(&self, node: &Node, cx: &Context<Self>) -> gpui::AnyElement {
        let show_secrets = self.show_secrets;
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut ports = Vec::new();
        let inspection = match &self.content {
            Content::Inspection(inspection) => Some(inspection),
            _ => None,
        };
        let mut add = |label: &str, value: String| {
            if !value.is_empty() {
                rows.push((label.to_owned(), value));
            }
        };
        let shown = |text: &str| {
            if show_secrets {
                text.to_owned()
            } else {
                mask_text(text)
            }
        };
        let labels = match node {
            Node::Container(container) => {
                add("Name", container.name.clone());
                add("ID", short_id(&container.id).to_owned());
                add("Image", container.image.clone());
                add("Status", container.status.clone());
                add("Created", container.created_at.clone());
                add("Command", shown(&container.command));
                add("Ports", container.ports.clone());
                add("Networks", container.networks.join(", "));
                if container.state == "running" {
                    ports = published_ports(&container.ports);
                }
                &container.labels
            }
            Node::Image(image) => {
                add("Name", image.reference());
                add("ID", short_id(&image.id).to_owned());
                add("Size", image.size.clone());
                add("Created", image.created_since.clone());
                &Default::default()
            }
            Node::Volume(volume) => {
                add("Name", volume.name.clone());
                add("Driver", volume.driver.clone());
                add("Scope", volume.scope.clone());
                add("Mount point", volume.mountpoint.clone());
                add(
                    "Compose project",
                    volume.compose_project.clone().unwrap_or_default(),
                );
                &volume.labels
            }
            Node::Network(network) => {
                add("Name", network.name.clone());
                add("ID", short_id(&network.id).to_owned());
                add("Driver", network.driver.clone());
                add("Scope", network.scope.clone());
                add("Created", network.created_at.clone());
                add(
                    "Internal",
                    if network.internal { "yes" } else { "no" }.to_owned(),
                );
                add("IPv6", if network.ipv6 { "yes" } else { "no" }.to_owned());
                add(
                    "Compose project",
                    network.compose_project.clone().unwrap_or_default(),
                );
                &network.labels
            }
            Node::Group(..) | Node::Compose(..) => &Default::default(),
        };
        let mut environment = Vec::new();
        if let Some(inspection) = inspection {
            if let Some(resources) = &inspection.resources {
                if let Some(cpus) = resources.limits.cpus {
                    add("CPU limit", format!("{cpus}"));
                }
                if let Some(memory) = resources.limits.memory_bytes {
                    add("Memory limit", format_bytes(memory as f64));
                }
                if resources.oom.oom_killed {
                    add("Ended", "The container ran out of memory.".to_owned());
                } else if !resources.oom.running
                    && let Some(exit_code) = resources.oom.exit_code
                {
                    add("Exit code", exit_code.to_string());
                }
            }
            let mounts = inspection.value.get("Mounts").and_then(Value::as_array);
            for mount in mounts.into_iter().flatten() {
                let source = match text_at(mount, "/Name") {
                    "" => text_at(mount, "/Source"),
                    name => name,
                };
                let read_only = mount.get("RW").and_then(Value::as_bool) == Some(false);
                add(
                    "Mount",
                    format!(
                        "{source} → {}{}",
                        text_at(mount, "/Destination"),
                        if read_only { " (read-only)" } else { "" }
                    ),
                );
            }
            let variables = inspection
                .value
                .pointer("/Config/Env")
                .and_then(Value::as_array);
            for variable in variables.into_iter().flatten().filter_map(Value::as_str) {
                environment.push(variable.split_once('=').unwrap_or((variable, "")));
            }
        }
        let named_rows = |pairs: Vec<(&str, &str)>| {
            pairs
                .into_iter()
                .map(|(name, value)| {
                    let value = if show_secrets {
                        value.to_owned()
                    } else {
                        mask_value(name, value).into_owned()
                    };
                    property_row(name.to_owned(), value)
                })
                .collect::<Vec<_>>()
        };
        let label_rows = named_rows(
            labels
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect(),
        );
        let environment_rows = named_rows(environment);
        let has_values = !label_rows.is_empty() || !environment_rows.is_empty();
        page()
            .children(
                rows.into_iter()
                    .map(|(label, value)| property_row(label, value)),
            )
            .when(!ports.is_empty(), |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .children(ports.into_iter().map(|(port, _)| {
                            Button::new(
                                ("docker-port", port as usize),
                                format!("Open localhost:{port}"),
                            )
                            .label_size(LabelSize::Small)
                            .on_click(move |_, _, cx| {
                                cx.open_url(&format!("http://localhost:{port}"))
                            })
                        })),
                )
            })
            .children(match &self.content {
                Content::Loading => Some(message("Loading…")),
                Content::Failed(error) => Some(message(error.clone())),
                _ => None,
            })
            .when(!environment_rows.is_empty(), |this| {
                this.child(section("Environment"))
                    .children(environment_rows)
            })
            .when(!label_rows.is_empty(), |this| {
                this.child(section("Labels")).children(label_rows)
            })
            .when(has_values, |this| {
                this.child(h_flex().child(self.render_secrets_button(cx)))
            })
            .into_any_element()
    }

    fn render_secrets_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let show_secrets = self.show_secrets;
        Button::new(
            "docker-secrets",
            if show_secrets {
                "Hide Secrets"
            } else {
                "Show Secrets"
            },
        )
        .label_size(LabelSize::Small)
        .tooltip(Tooltip::text(
            "Values that look like passwords, keys and tokens are hidden",
        ))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.set_show_secrets(!show_secrets, window, cx);
        }))
    }

    fn render_content(&self, node: &Node, cx: &Context<Self>) -> gpui::AnyElement {
        if self.tab == Tab::Overview {
            return self.render_overview(node, cx);
        }
        match &self.content {
            Content::Empty => div().into_any_element(),
            Content::Loading => page().child(message("Loading…")).into_any_element(),
            Content::Failed(error) => page().child(message(error.clone())).into_any_element(),
            Content::Log(log) => v_flex()
                .size_full()
                .child(
                    h_flex().px_2().child(
                        Button::new(
                            "docker-timestamps",
                            if self.show_timestamps {
                                "Hide Timestamps"
                            } else {
                                "Show Timestamps"
                            },
                        )
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_timestamps = !this.show_timestamps;
                            this.reload(window, cx);
                        })),
                    ),
                )
                .child(div().flex_1().min_h_0().px_2().child(log.clone()))
                .into_any_element(),
            Content::Stats(stats) => stats.clone().into_any_element(),
            Content::Processes(list) => page()
                .children((!list.titles.is_empty()).then(|| table_row(&list.titles, Color::Muted)))
                .children(list.processes.iter().map(|process| {
                    // Command lines may hold secrets.
                    let cells: Vec<String> = process.iter().map(|cell| mask_text(cell)).collect();
                    table_row(&cells, Color::Default)
                }))
                .into_any_element(),
            Content::Layers(layers) => {
                page()
                    .children(layers.iter().map(|layer| {
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(
                                div().w(px(72.)).flex_none().child(
                                    Label::new(layer.size.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                            )
                            .child(div().flex_1().min_w_0().child(
                                Label::new(mask_text(&layer.created_by)).size(LabelSize::Small),
                            ))
                    }))
                    .into_any_element()
            }
            Content::Inspection(_) => v_flex()
                .size_full()
                .child(h_flex().px_2().child(self.render_secrets_button(cx)))
                .children(
                    self.inspect_editor
                        .clone()
                        .map(|editor| div().flex_1().min_h_0().child(editor)),
                )
                .into_any_element(),
        }
    }

    #[cfg(test)]
    pub(crate) fn inspect_text(&self, cx: &App) -> Option<String> {
        self.inspect_editor
            .as_ref()
            .map(|editor| editor.read(cx).text(cx))
    }
}

fn page() -> gpui::Stateful<gpui::Div> {
    v_flex()
        .id("docker-detail-page")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_1p5()
}

fn message(text: impl Into<SharedString>) -> Label {
    Label::new(text.into())
        .size(LabelSize::Small)
        .color(Color::Muted)
}

fn section(title: &'static str) -> impl IntoElement {
    div().pt_2().child(Label::new(title))
}

fn property_row(label: String, value: String) -> gpui::Div {
    h_flex()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(180.))
                .flex_none()
                .child(Label::new(label).size(LabelSize::Small).color(Color::Muted)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(value).size(LabelSize::Small)),
        )
}

fn table_row(cells: &[String], color: Color) -> gpui::Div {
    let last = cells.len().saturating_sub(1);
    h_flex()
        .gap_3()
        .items_start()
        .children(cells.iter().enumerate().map(|(index, cell)| {
            let label = Label::new(cell.clone()).size(LabelSize::Small).color(color);
            // The last column is the command.
            if index == last {
                div().flex_1().min_w_0().child(label)
            } else {
                div().w(px(72.)).flex_none().child(label)
            }
        }))
}

impl Render for DockerDetail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = || {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(message("Select a Docker object to view details"))
                .into_any_element()
        };
        let Some(selection) = &self.selection else {
            return empty();
        };
        let Some(connection) = self.store.read(cx).connection(&selection.connection) else {
            return empty();
        };
        if selection.key == NodeKey::Connection || !connection.is_connected() {
            return self.render_connection(&connection.settings.name, &connection.status, cx);
        }
        let Some(node) = connection.snapshot.find(&selection.key) else {
            return page()
                .child(message("It does not exist anymore."))
                .into_any_element();
        };
        let title_color = match &node {
            Node::Container(container) => state_color(container),
            _ => Color::Muted,
        };
        let tabs = Tab::for_node(&selection.key);
        v_flex()
            .size_full()
            .debug_selector(|| "docker-detail".into())
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(Label::new(node.label()).single_line())
                    .child(
                        Label::new(node.detail())
                            .size(LabelSize::Small)
                            .color(title_color)
                            .truncate(),
                    )
                    .child(div().flex_1())
                    .children(
                        self.render_actions(selection, &node)
                            .into_iter()
                            .map(|button| button.label_size(LabelSize::Small)),
                    ),
            )
            .when(!tabs.is_empty(), |this| {
                this.child(h_flex().flex_none().px_2().py_0p5().gap_1().children(
                    tabs.iter().copied().map(|tab| {
                        Button::new(tab.label(), tab.label())
                            .label_size(LabelSize::Small)
                            .toggle_state(tab == self.tab)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_tab(tab, window, cx);
                            }))
                    }),
                ))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_content(&node, cx)),
            )
            .into_any_element()
    }
}
