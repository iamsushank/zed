//! What the Docker tree shows for one connection, from its listings.

use crate::client::ComposeProject;
use crate::model::{DockerContainer, DockerImage, DockerNetwork, DockerVolume, short_id};
use collections::HashSet;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub containers: Vec<DockerContainer>,
    pub images: Vec<DockerImage>,
    pub volumes: Vec<DockerVolume>,
    pub networks: Vec<DockerNetwork>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filters {
    pub show_stopped_containers: bool,
    pub show_untagged_images: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Containers,
    Images,
    Networks,
    Volumes,
}

impl Group {
    pub const ALL: [Self; 4] = [
        Self::Containers,
        Self::Images,
        Self::Networks,
        Self::Volumes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Containers => "Containers",
            Self::Images => "Images",
            Self::Networks => "Networks",
            Self::Volumes => "Volumes",
        }
    }
}

/// Identifies a node of a connection, also after its listings were read again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeKey {
    Connection,
    Group(Group),
    Compose(String),
    Container(String),
    /// Every tag of an image is a node of its own, with the same id.
    Image {
        id: String,
        reference: String,
    },
    Volume(String),
    Network(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node<'a> {
    Group(Group, usize),
    Compose(&'a str, Vec<&'a DockerContainer>),
    Container(&'a DockerContainer),
    Image(&'a DockerImage),
    Volume(&'a DockerVolume),
    Network(&'a DockerNetwork),
}

impl Node<'_> {
    pub fn key(&self) -> NodeKey {
        match self {
            Self::Group(group, _) => NodeKey::Group(*group),
            Self::Compose(project, _) => NodeKey::Compose((*project).to_owned()),
            Self::Container(container) => NodeKey::Container(container.id.clone()),
            Self::Image(image) => NodeKey::Image {
                id: image.id.clone(),
                reference: image.reference(),
            },
            Self::Volume(volume) => NodeKey::Volume(volume.name.clone()),
            Self::Network(network) => NodeKey::Network(network.id.clone()),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Group(group, _) => group.label().to_owned(),
            Self::Compose(project, _) => format!("Compose: {project}"),
            Self::Container(container) => match &container.compose_service {
                Some(service) if container.compose_project.is_some() => service.clone(),
                _ => container.name.clone(),
            },
            Self::Image(image) => image.reference(),
            Self::Volume(volume) => volume.name.clone(),
            Self::Network(network) => network.name.clone(),
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Group(_, count) => count.to_string(),
            Self::Compose(_, containers) => {
                let running = containers
                    .iter()
                    .filter(|container| container.running())
                    .count();
                format!("{running}/{} running", containers.len())
            }
            Self::Container(container) => {
                let other = if container.compose_service.is_some() {
                    &container.name
                } else {
                    &container.image
                };
                format!("{} · {other}", container.status)
            }
            Self::Image(image) => format!("{} · {}", image.size, image.created_since),
            Self::Volume(volume) => volume.driver.clone(),
            Self::Network(network) => network.driver.clone(),
        }
    }
}

pub fn is_untagged(image: &DockerImage) -> bool {
    let missing = |text: &str| text.is_empty() || text == "<none>";
    missing(&image.repository) && missing(&image.tag)
}

impl Snapshot {
    /// The nodes directly below the connection.
    pub fn roots(&self, filters: Filters) -> Vec<Node<'_>> {
        let mut projects: BTreeMap<&str, Vec<&DockerContainer>> = BTreeMap::new();
        for container in &self.containers {
            if let Some(project) = &container.compose_project {
                projects.entry(project).or_default().push(container);
            }
        }
        let projects = projects
            .into_iter()
            .filter(|(_, containers)| {
                filters.show_stopped_containers
                    || containers.iter().any(|container| container.running())
            })
            .map(|(project, mut containers)| {
                containers.sort_by_key(|container| {
                    container
                        .compose_service
                        .as_deref()
                        .unwrap_or(&container.name)
                });
                Node::Compose(project, containers)
            });
        let groups = Group::ALL
            .into_iter()
            .map(|group| Node::Group(group, self.group_children(group, filters).len()));
        projects.chain(groups).collect()
    }

    pub fn group_children(&self, group: Group, filters: Filters) -> Vec<Node<'_>> {
        match group {
            Group::Containers => self
                .containers
                .iter()
                .filter(|container| {
                    container.compose_project.is_none()
                        && (filters.show_stopped_containers || container.running())
                })
                .map(Node::Container)
                .collect(),
            Group::Images => {
                let mut seen = HashSet::default();
                self.images
                    .iter()
                    .filter(|image| filters.show_untagged_images || !is_untagged(image))
                    .filter(|image| seen.insert((&image.id, image.reference())))
                    .map(Node::Image)
                    .collect()
            }
            Group::Networks => self.networks.iter().map(Node::Network).collect(),
            Group::Volumes => self.volumes.iter().map(Node::Volume).collect(),
        }
    }

    pub fn children<'a>(&'a self, node: &Node<'a>, filters: Filters) -> Vec<Node<'a>> {
        match node {
            Node::Group(group, _) => self.group_children(*group, filters),
            Node::Compose(_, containers) => containers
                .iter()
                .filter(|container| filters.show_stopped_containers || container.running())
                .map(|container| Node::Container(container))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn container(&self, id: &str) -> Option<&DockerContainer> {
        self.containers.iter().find(|container| container.id == id)
    }

    /// The node with `key`, whether or not the filters hide it.
    pub fn find(&self, key: &NodeKey) -> Option<Node<'_>> {
        let everything = Filters {
            show_stopped_containers: true,
            show_untagged_images: true,
        };
        match key {
            NodeKey::Connection => None,
            NodeKey::Group(group) => Some(Node::Group(
                *group,
                self.group_children(*group, everything).len(),
            )),
            NodeKey::Compose(_) => self
                .roots(everything)
                .into_iter()
                .find(|node| node.key() == *key),
            NodeKey::Container(id) => self.container(id).map(Node::Container),
            NodeKey::Image { id, reference } => self
                .images
                .iter()
                .find(|image| image.id == *id && image.reference() == *reference)
                .map(Node::Image),
            NodeKey::Volume(name) => self
                .volumes
                .iter()
                .find(|volume| volume.name == *name)
                .map(Node::Volume),
            NodeKey::Network(id) => self
                .networks
                .iter()
                .find(|network| network.id == *id)
                .map(Node::Network),
        }
    }

    pub fn compose_project(&self, name: &str) -> ComposeProject {
        let first = self
            .containers
            .iter()
            .find(|container| container.compose_project.as_deref() == Some(name));
        ComposeProject {
            name: name.to_owned(),
            files: first
                .map(|container| container.compose_files.clone())
                .unwrap_or_default(),
            working_directory: first.and_then(|container| container.compose_working_dir.clone()),
        }
    }

    pub fn compose_volumes(&self, project: &str) -> Vec<&DockerVolume> {
        self.volumes
            .iter()
            .filter(|volume| volume.compose_project.as_deref() == Some(project))
            .collect()
    }

    pub fn containers_using_image(&self, image: &DockerImage) -> Vec<&DockerContainer> {
        self.containers
            .iter()
            .filter(|container| container_uses_image(container, image))
            .collect()
    }

    pub fn containers_using_volume(&self, volume: &DockerVolume) -> Vec<&DockerContainer> {
        self.containers
            .iter()
            .filter(|container| container.mounts.contains(&volume.name))
            .collect()
    }

    pub fn containers_in_network(&self, network: &DockerNetwork) -> Vec<&DockerContainer> {
        self.containers
            .iter()
            .filter(|container| container.networks.contains(&network.name))
            .collect()
    }
}

fn container_uses_image(container: &DockerContainer, image: &DockerImage) -> bool {
    let used = container.image.as_str();
    if used == image.reference() || used == image.id || used == short_id(&image.id) {
        return true;
    }
    if image.tag == "latest" && used == image.repository {
        return true;
    }
    let used = used.trim_start_matches("sha256:");
    used.len() >= 12 && image.id.trim_start_matches("sha256:").starts_with(used)
}

/// The addresses of the published TCP ports in docker's `Ports` column, such as
/// `0.0.0.0:8080->80/tcp, [::]:8080->80/tcp`.
pub fn published_ports(ports: &str) -> Vec<(u16, String)> {
    let mut published = Vec::new();
    for mapping in ports.split(',').map(str::trim) {
        let Some((host, container)) = mapping.split_once("->") else {
            continue;
        };
        let Some(port) = host
            .rsplit(':')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
        else {
            continue;
        };
        if container.ends_with("/tcp") && !published.iter().any(|(other, _)| *other == port) {
            published.push((port, container.to_owned()));
        }
    }
    published
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{container, image, network, volume};

    const ALL: Filters = Filters {
        show_stopped_containers: true,
        show_untagged_images: true,
    };

    fn labels(nodes: &[Node]) -> Vec<String> {
        nodes.iter().map(Node::label).collect()
    }

    fn snapshot() -> Snapshot {
        let mut database = container("shop-db-1", "running", Some(("shop", "db")));
        database.image = "postgres:16".into();
        database.mounts = vec!["shop_pgdata".into()];
        database.networks = vec!["shop_default".into()];
        let mut api = container("shop-api-1", "exited", Some(("shop", "api")));
        api.image = "sha256:0123456789abcdef".into();
        Snapshot {
            containers: vec![container("web", "exited", None), database, api],
            images: vec![
                image("sha256:0123456789abcdef", "postgres", "16"),
                image("sha256:0123456789abcdef", "postgres", "latest"),
                image("sha256:ffff", "<none>", "<none>"),
            ],
            volumes: vec![volume("shop_pgdata", Some("shop")), volume("other", None)],
            networks: vec![network("n1", "shop_default")],
        }
    }

    #[test]
    fn compose_projects_come_first() {
        let snapshot = snapshot();
        let roots = snapshot.roots(ALL);
        assert_eq!(
            labels(&roots),
            [
                "Compose: shop",
                "Containers",
                "Images",
                "Networks",
                "Volumes"
            ]
        );
        assert_eq!(roots[0].detail(), "1/2 running");
        assert_eq!(labels(&snapshot.children(&roots[0], ALL)), ["api", "db"]);
        assert_eq!(roots[1].detail(), "1");
        assert_eq!(labels(&snapshot.children(&roots[1], ALL)), ["web"]);
        assert_eq!(
            labels(&snapshot.children(&roots[2], ALL)),
            ["postgres:16", "postgres:latest", "ffff"]
        );
    }

    #[test]
    fn filters_hide_stopped_containers_and_untagged_images() {
        let snapshot = snapshot();
        let filters = Filters {
            show_stopped_containers: false,
            show_untagged_images: false,
        };
        let roots = snapshot.roots(filters);
        assert_eq!(labels(&snapshot.children(&roots[0], filters)), ["db"]);
        assert_eq!(roots[1].detail(), "0");
        let images = snapshot.children(&roots[2], filters);
        assert_eq!(labels(&images), ["postgres:16", "postgres:latest"]);
        assert_ne!(images[0].key(), images[1].key());
    }

    #[test]
    fn nodes_are_found_again() {
        let snapshot = snapshot();
        for root in snapshot.roots(ALL) {
            assert_eq!(snapshot.find(&root.key()), Some(root.clone()));
            for child in snapshot.children(&root, ALL) {
                assert_eq!(snapshot.find(&child.key()), Some(child));
            }
        }
        assert_eq!(snapshot.find(&NodeKey::Container("gone".into())), None);
    }

    #[test]
    fn containers_are_matched_with_what_they_use() {
        let snapshot = snapshot();
        let names = |containers: Vec<&DockerContainer>| {
            containers
                .iter()
                .map(|container| container.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(snapshot.containers_using_image(&snapshot.images[0])),
            ["shop-db-1", "shop-api-1"]
        );
        assert_eq!(
            names(snapshot.containers_using_volume(&snapshot.volumes[0])),
            ["shop-db-1"]
        );
        assert_eq!(
            names(snapshot.containers_in_network(&snapshot.networks[0])),
            ["shop-db-1"]
        );
        assert_eq!(snapshot.compose_volumes("shop").len(), 1);
        assert!(snapshot.compose_volumes("other").is_empty());
    }

    #[test]
    fn ports_that_can_be_opened() {
        assert_eq!(
            published_ports(
                "0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 53/udp, 127.0.0.1:54->53/udp"
            ),
            [(8080, "80/tcp".to_owned())]
        );
        assert!(published_ports("").is_empty());
    }
}
