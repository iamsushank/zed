//! The state of the Docker connections that one window shows.

use crate::client::{ContainerOperation, DockerClient, DockerObject, Listing, events_args};
use crate::model::{DockerAvailability, parse_event};
use crate::process::{LineSplitter, ProcessStream, StreamEvent};
use crate::tree::Snapshot;
use crate::{
    ConnectionSettings, DockerSettings, client_for, set_last_connection, unsupported_reason,
};
use anyhow::{Result, anyhow};
use collections::{HashMap, HashSet};
use gpui::{Context, Entity, Subscription, Task};
use project::{Project, trusted_worktrees::TrustedWorktrees};
use settings::{Settings as _, SettingsStore};
use std::collections::BTreeMap;
use std::time::Duration;

/// Starting one Compose project reports dozens of events within moments.
const EVENTS_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected {
        server_version: String,
        context: Option<String>,
    },
    NotInstalled,
    Unavailable(String),
}

pub struct Connection {
    pub settings: ConnectionSettings,
    pub status: ConnectionStatus,
    pub snapshot: Snapshot,
    /// Lists that failed although the daemon answered.
    pub errors: BTreeMap<&'static str, String>,
    pub is_expanded: bool,
    /// What is happening to a container, image, volume or network right now, by its id.
    busy: HashMap<String, &'static str>,
    /// Keeps the lists current. Dropping it ends its docker processes.
    watch: Option<Task<()>>,
}

impl Connection {
    fn new(settings: ConnectionSettings) -> Self {
        Self {
            settings,
            status: ConnectionStatus::Disconnected,
            snapshot: Snapshot::default(),
            errors: BTreeMap::new(),
            is_expanded: false,
            busy: HashMap::default(),
            watch: None,
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.status, ConnectionStatus::Connected { .. })
    }

    pub fn progress(&self, id: &str) -> Option<&'static str> {
        self.busy.get(id).copied()
    }

    fn disconnect(&mut self) {
        self.watch = None;
        self.status = ConnectionStatus::Disconnected;
        self.snapshot = Snapshot::default();
        self.errors.clear();
        self.is_expanded = false;
    }

    fn fail(&mut self, status: ConnectionStatus) {
        self.status = status;
        self.snapshot = Snapshot::default();
        self.errors.clear();
    }

    fn update_lists(&mut self, listing: Listing) {
        fn apply<T>(
            errors: &mut BTreeMap<&'static str, String>,
            label: &'static str,
            target: &mut Vec<T>,
            result: Option<Result<Vec<T>, String>>,
        ) {
            match result {
                Some(Ok(items)) => {
                    errors.remove(label);
                    *target = items;
                }
                Some(Err(error)) => {
                    errors.insert(label, error);
                }
                None => {}
            }
        }
        let snapshot = &mut self.snapshot;
        let errors = &mut self.errors;
        apply(
            errors,
            "Containers",
            &mut snapshot.containers,
            listing.containers,
        );
        apply(errors, "Images", &mut snapshot.images, listing.images);
        apply(errors, "Volumes", &mut snapshot.volumes, listing.volumes);
        apply(errors, "Networks", &mut snapshot.networks, listing.networks);
    }
}

pub struct DockerStore {
    project: Entity<Project>,
    connections: Vec<Connection>,
    is_visible: bool,
    _subscriptions: Vec<Subscription>,
}

impl DockerStore {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe_global::<SettingsStore>(Self::on_settings_changed)];
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(&trusted_worktrees, |this, _, _, cx| {
                this.disconnect_unsupported(cx);
                cx.notify();
            }));
        }
        let connections = DockerSettings::get_global(cx)
            .connections()
            .into_iter()
            .map(Connection::new)
            .collect();
        Self {
            project,
            connections,
            is_visible: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn connections(&self) -> &[Connection] {
        &self.connections
    }

    pub fn connection(&self, name: &str) -> Option<&Connection> {
        self.connections
            .iter()
            .find(|connection| connection.settings.name == name)
    }

    fn connection_mut(&mut self, name: &str) -> Option<&mut Connection> {
        self.connections
            .iter_mut()
            .find(|connection| connection.settings.name == name)
    }

    pub fn unsupported_reason(&self, cx: &gpui::App) -> Option<&'static str> {
        unsupported_reason(self.project.read(cx), cx)
    }

    fn disconnect_unsupported(&mut self, cx: &mut Context<Self>) {
        if self.unsupported_reason(cx).is_some() {
            for connection in &mut self.connections {
                connection.disconnect();
            }
        }
    }

    fn on_settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = DockerSettings::get_global(cx).connections();
        let is_current = self
            .connections
            .iter()
            .map(|connection| &connection.settings)
            .eq(&settings);
        if !is_current {
            let mut previous = std::mem::take(&mut self.connections);
            self.connections = settings
                .into_iter()
                .map(|settings| {
                    let index = previous
                        .iter()
                        .position(|connection| connection.settings == settings);
                    match index {
                        Some(index) => previous.swap_remove(index),
                        None => Connection::new(settings),
                    }
                })
                .collect();
        }
        cx.notify();
    }

    /// Docker only runs for a tree that can be seen.
    pub fn set_visible(&mut self, is_visible: bool, cx: &mut Context<Self>) {
        if self.is_visible == is_visible {
            return;
        }
        self.is_visible = is_visible;
        let names: Vec<String> = self
            .connections
            .iter()
            .map(|connection| connection.settings.name.clone())
            .collect();
        for name in names {
            self.update_watch(&name, cx);
        }
    }

    pub fn set_expanded(&mut self, name: &str, is_expanded: bool, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection_mut(name) {
            connection.is_expanded = is_expanded;
            if is_expanded && connection.status == ConnectionStatus::Disconnected {
                self.connect(name, cx);
            } else {
                self.update_watch(name, cx);
            }
            cx.notify();
        }
    }

    pub fn connect(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.unsupported_reason(cx).is_some() {
            return;
        }
        if let Some(connection) = self.connection_mut(name) {
            connection.is_expanded = true;
            connection.status = ConnectionStatus::Connecting;
            connection.watch = None;
            set_last_connection(name, cx);
            self.update_watch(name, cx);
            cx.notify();
        }
    }

    pub fn disconnect(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection_mut(name) {
            connection.disconnect();
            cx.notify();
        }
    }

    /// Reads every list again.
    pub fn refresh(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection_mut(name)
            && connection.status != ConnectionStatus::Disconnected
        {
            connection.watch = None;
            self.update_watch(name, cx);
        }
    }

    fn update_watch(&mut self, name: &str, cx: &mut Context<Self>) {
        let is_supported = self.unsupported_reason(cx).is_none();
        let is_visible = self.is_visible;
        let Some(connection) = self.connection_mut(name) else {
            return;
        };
        let is_wanted = is_supported
            && is_visible
            && connection.is_expanded
            && connection.status != ConnectionStatus::Disconnected;
        if !is_wanted {
            connection.watch = None;
        } else if connection.watch.is_none() {
            let client = client_for(&connection.settings.clone(), cx);
            let task = cx.spawn({
                let name = name.to_owned();
                async move |this, cx| {
                    let status = match watch(&name, client, &this, cx).await {
                        Ok(status) => status,
                        Err(error) => ConnectionStatus::Unavailable(error.to_string()),
                    };
                    // Only the user or showing the tree again starts another attempt.
                    this.update(cx, |this, cx| {
                        if let Some(connection) = this.connection_mut(&name) {
                            connection.fail(status);
                            cx.notify();
                        }
                    })
                    .ok();
                }
            });
            if let Some(connection) = self.connection_mut(name) {
                connection.watch = Some(task);
            }
        }
    }

    pub fn client(&self, name: &str, cx: &mut gpui::App) -> Result<DockerClient> {
        let connection = self
            .connection(name)
            .ok_or_else(|| anyhow!("The Docker connection “{name}” does not exist"))?;
        Ok(client_for(&connection.settings, cx))
    }

    /// Runs a command that changes `ids`, which show `progress` until it ends.
    pub fn change(
        &mut self,
        name: &str,
        ids: Vec<String>,
        progress: &'static str,
        args: Result<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> Task<Result<String>> {
        if let Some(reason) = self.unsupported_reason(cx) {
            return Task::ready(Err(anyhow!(reason)));
        }
        let client = match self.client(name, cx) {
            Ok(client) => client,
            Err(error) => return Task::ready(Err(error)),
        };
        if let Some(connection) = self.connection_mut(name) {
            for id in &ids {
                connection.busy.insert(id.clone(), progress);
            }
            cx.notify();
        }
        let change = client.change(args);
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let result = change.await;
            this.update(cx, |this, cx| {
                if let Some(connection) = this.connection_mut(&name) {
                    for id in &ids {
                        connection.busy.remove(id);
                    }
                    cx.notify();
                }
            })
            .ok();
            result
        })
    }

    pub fn change_containers(
        &mut self,
        name: &str,
        ids: Vec<String>,
        operation: ContainerOperation,
        cx: &mut Context<Self>,
    ) -> Task<Result<String>> {
        let args = crate::client::container_args(operation, &ids);
        self.change(name, ids, operation.progress(), args, cx)
    }
}

/// Connects, then keeps the lists current until the connection ends. Returns the status it ends
/// with.
async fn watch(
    name: &str,
    client: DockerClient,
    store: &gpui::WeakEntity<DockerStore>,
    cx: &mut gpui::AsyncApp,
) -> Result<ConnectionStatus> {
    let (server_version, context) = match client.availability().await {
        DockerAvailability::Ready {
            server_version,
            context,
            ..
        } => (server_version, context),
        DockerAvailability::NotInstalled => return Ok(ConnectionStatus::NotInstalled),
        DockerAvailability::DaemonDown { message, .. } => {
            return Ok(ConnectionStatus::Unavailable(message));
        }
    };
    // Before the lists are read, so that no change falls between the two.
    let mut events = Events {
        stream: client.stream(Ok(events_args())).await?,
        splitter: LineSplitter::default(),
        changed: DockerObject::ALL.into_iter().collect(),
        end: None,
    };
    loop {
        if !events.changed.is_empty() {
            let listing = client.list(events.changed.drain().collect()).await;
            store.update(cx, |store, cx| {
                if let Some(connection) = store.connection_mut(name) {
                    connection.status = ConnectionStatus::Connected {
                        server_version: server_version.clone(),
                        context: context.clone(),
                    };
                    connection.update_lists(listing);
                    cx.notify();
                }
            })?;
        }
        while events.changed.is_empty() && events.end.is_none() {
            let event = events.stream.next().await;
            events.handle(event);
        }
        if events.end.is_none() {
            cx.background_executor().timer(EVENTS_DEBOUNCE).await;
            while let Some(event) = events.stream.next_ready() {
                events.handle(Some(event));
            }
        }
        if let Some(message) = events.end {
            return Ok(ConnectionStatus::Unavailable(message));
        }
    }
}

struct Events {
    stream: ProcessStream,
    splitter: LineSplitter,
    changed: HashSet<DockerObject>,
    /// Why there are no more events.
    end: Option<String>,
}

impl Events {
    fn handle(&mut self, event: Option<StreamEvent>) {
        match event {
            Some(StreamEvent::Stdout(bytes)) => {
                for line in self.splitter.push(&bytes) {
                    if let Some(event) = parse_event(&line) {
                        self.changed.extend(DockerObject::from_noun(&event.object));
                    }
                }
            }
            Some(StreamEvent::Stderr(_)) => {}
            Some(StreamEvent::Exited { stderr_tail, .. }) => {
                self.end = Some(
                    stderr_tail
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "The connection to Docker was lost.".to_owned()),
                );
            }
            None => self.end = Some("The connection to Docker was lost.".to_owned()),
        }
    }
}
