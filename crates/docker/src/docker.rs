//! Docker in the Services tool window, driven through the `docker` command line tool: containers,
//! images, volumes, networks and Compose projects, and running Dockerfiles and Compose files from
//! the editor.

pub mod client;
pub mod connection;
pub mod container_files;
mod dialogs;
mod docker_detail;
mod docker_tree;
mod editor_actions;
mod log_view;
pub mod model;
mod operations;
pub mod process;
mod secrets;
mod stats;
mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod tree;
#[cfg(test)]
#[path = "tests.rs"]
mod view_tests;

pub use docker_detail::DockerDetail;
pub use docker_tree::{DockerTree, DockerTreeEvent};

use client::DockerClient;
use connection::DockerEndpoint;
use gpui::{App, Global, actions};
use process::ProcessRegistry;
use project::{Project, trusted_worktrees::TrustedWorktrees};
use settings::{DockerConnectionContent, RegisterSetting, Settings};
use tree::Filters;
use workspace::Workspace;

actions!(
    docker,
    [
        /// Adds a Docker connection to the Services tool window.
        AddConnection,
        /// Pulls a Docker image.
        PullImage,
        /// Starts the services of the Compose file in the editor.
        ComposeUp,
        /// Stops the services of the Compose file in the editor.
        ComposeStop,
        /// Removes the containers and networks of the Compose file in the editor.
        ComposeDown,
        /// Shows the logs of the Compose file in the editor.
        ComposeLogs,
        /// Builds an image from the Dockerfile in the editor.
        BuildImage,
        /// Builds an image from the Dockerfile in the editor and runs a container from it.
        RunDockerfile,
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectionSettings {
    pub name: String,
    pub endpoint: DockerEndpoint,
}

impl ConnectionSettings {
    /// The connection to show when none is configured.
    fn standard() -> Self {
        Self {
            name: "Docker".to_owned(),
            endpoint: DockerEndpoint::Default,
        }
    }

    pub(crate) fn from_content(content: &DockerConnectionContent) -> Self {
        let text = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| shellexpand::tilde(value).into_owned())
        };
        let endpoint = if let Some(name) = text(&content.context) {
            DockerEndpoint::Context { name }
        } else if let Some(host) = text(&content.host) {
            DockerEndpoint::Tcp {
                host,
                tls_cert_dir: text(&content.tls_certificates),
            }
        } else if let Some(path) = text(&content.socket) {
            DockerEndpoint::Socket { path }
        } else {
            DockerEndpoint::Default
        };
        Self {
            name: content.name.trim().to_owned(),
            endpoint,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, RegisterSetting)]
pub(crate) struct DockerSettings {
    pub executable: Option<String>,
    /// As written in the settings; [`DockerSettings::connections`] are the ones to show.
    configured: Vec<ConnectionSettings>,
    show_stopped_containers: bool,
    show_untagged_images: bool,
}

impl DockerSettings {
    pub fn connections(&self) -> Vec<ConnectionSettings> {
        if self.configured.is_empty() {
            vec![ConnectionSettings::standard()]
        } else {
            self.configured.clone()
        }
    }

    pub fn is_configured(&self, name: &str) -> bool {
        self.configured
            .iter()
            .any(|connection| connection.name == name)
    }

    pub fn filters(&self) -> Filters {
        Filters {
            show_stopped_containers: self.show_stopped_containers,
            show_untagged_images: self.show_untagged_images,
        }
    }
}

impl Settings for DockerSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let docker = content.docker.clone().unwrap_or_default();
        let mut configured: Vec<ConnectionSettings> = Vec::new();
        for connection in docker.connections.unwrap_or_default() {
            let connection = ConnectionSettings::from_content(&connection);
            // The name identifies the connection.
            if !connection.name.is_empty()
                && !configured.iter().any(|other| other.name == connection.name)
            {
                configured.push(connection);
            }
        }
        Self {
            executable: docker.path,
            configured,
            show_stopped_containers: docker.show_stopped_containers.unwrap_or(true),
            show_untagged_images: docker.show_untagged_images.unwrap_or(true),
        }
    }
}

#[derive(Default)]
struct DockerGlobal {
    processes: ProcessRegistry,
    /// The connection that was used last, which the actions of the editor use too.
    last_connection: Option<String>,
}

impl Global for DockerGlobal {}

pub fn init(cx: &mut App) {
    cx.default_global::<DockerGlobal>();
    cx.on_app_quit(|cx| {
        cx.global::<DockerGlobal>().processes.close();
        async {}
    })
    .detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| editor_actions::register(workspace))
        .detach();
    cx.observe_new(editor_actions::observe_editor).detach();
}

/// Why Docker can't be used for a project.
pub(crate) fn unsupported_reason(project: &Project, cx: &App) -> Option<&'static str> {
    if project.is_via_collab() {
        Some("Docker is not available in projects that others share with you.")
    } else if !project.is_local() {
        Some("Docker is only available for projects on this computer.")
    } else if TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx) {
        Some("Docker is not available in Restricted Mode. Trust this project to use it.")
    } else {
        None
    }
}

fn client_for(connection: &ConnectionSettings, cx: &mut App) -> DockerClient {
    let processes = cx.default_global::<DockerGlobal>().processes.clone();
    DockerClient::new(
        connection.endpoint.clone(),
        DockerSettings::get_global(cx).executable.clone(),
        processes,
        cx.background_executor().clone(),
    )
}

fn set_last_connection(name: &str, cx: &mut App) {
    cx.default_global::<DockerGlobal>().last_connection = Some(name.to_owned());
}

/// The connection for actions that don't belong to one.
fn preferred_connection(cx: &App) -> ConnectionSettings {
    let connections = DockerSettings::get_global(cx).connections();
    let last_connection = cx
        .try_global::<DockerGlobal>()
        .and_then(|global| global.last_connection.as_ref());
    connections
        .iter()
        .find(|connection| Some(&connection.name) == last_connection)
        .or_else(|| connections.first())
        .cloned()
        .unwrap_or_else(ConnectionSettings::standard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_from_the_settings() {
        let content =
            |content: DockerConnectionContent| ConnectionSettings::from_content(&content).endpoint;
        assert_eq!(
            content(DockerConnectionContent::default()),
            DockerEndpoint::Default
        );
        assert_eq!(
            content(DockerConnectionContent {
                socket: Some(" /var/run/docker.sock ".into()),
                ..Default::default()
            }),
            DockerEndpoint::Socket {
                path: "/var/run/docker.sock".into()
            }
        );
        assert_eq!(
            content(DockerConnectionContent {
                host: Some("tcp://build:2376".into()),
                tls_certificates: Some("/certs".into()),
                ..Default::default()
            }),
            DockerEndpoint::Tcp {
                host: "tcp://build:2376".into(),
                tls_cert_dir: Some("/certs".into())
            }
        );
        assert_eq!(
            content(DockerConnectionContent {
                context: Some("orbstack".into()),
                host: Some(" ".into()),
                ..Default::default()
            }),
            DockerEndpoint::Context {
                name: "orbstack".into()
            }
        );
    }
}
