//! What the user can do with the nodes of the Docker tree. Whatever destroys data asks first and
//! names what will be lost.

use crate::client::{
    ComposeOperation, ComposeProject, ContainerOperation, DockerObject, PruneTarget, RunOptions,
    TerminalCommand, build_args, compose_file_args, compose_project_args, exec_args, prune_args,
    pull_args, remove_args, tag_args,
};
use crate::container_files::container_name;
use crate::dialogs::{RunImageDialog, TextDialog};
use crate::store::DockerStore;
use crate::tree::{Node, NodeKey, Snapshot, is_untagged};
use anyhow::{Result, anyhow};
use gpui::{App, AsyncWindowContext, Entity, PromptLevel, Task, WeakEntity, Window};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use task::{RevealStrategy, Shell, SpawnInTerminal, TaskId};
use util::ResultExt as _;
use workspace::Workspace;

/// How many names a question lists before it only counts the rest.
const LISTED_NAMES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Question {
    pub title: String,
    pub detail: String,
    /// The answers other than Cancel, which is always the default.
    pub answers: Vec<&'static str>,
}

/// One Docker connection of a window.
#[derive(Clone)]
pub(crate) struct Operations {
    pub store: Entity<DockerStore>,
    pub workspace: WeakEntity<Workspace>,
    pub connection: String,
}

fn list_names(names: &[String]) -> String {
    let mut text = names
        .iter()
        .take(LISTED_NAMES)
        .map(|name| format!("• {name}"))
        .collect::<Vec<_>>()
        .join("\n");
    if names.len() > LISTED_NAMES {
        text.push_str(&format!("\nand {} more", names.len() - LISTED_NAMES));
    }
    text
}

fn container_names(containers: &[&crate::model::DockerContainer]) -> Vec<String> {
    containers
        .iter()
        .map(|container| container.name.clone())
        .collect()
}

pub(crate) fn remove_question(snapshot: &Snapshot, node: &Node) -> Option<Question> {
    Some(match node {
        Node::Container(container) => Question {
            title: format!("Remove container “{}”?", container.name),
            detail: format!(
                "{}Files that were written inside the container are lost. Its volumes are kept.",
                if container.running() {
                    "It is running and will be stopped. "
                } else {
                    ""
                }
            ),
            answers: vec!["Remove"],
        },
        Node::Image(image) => {
            let containers = container_names(&snapshot.containers_using_image(image));
            if containers.is_empty() {
                Question {
                    title: format!("Remove image “{}”?", image.reference()),
                    detail: "An image that was built here and not pushed must be built again."
                        .into(),
                    answers: vec!["Remove"],
                }
            } else {
                Question {
                    title: format!("Remove image “{}”?", image.reference()),
                    detail: format!(
                        "An image that was built here and not pushed must be built again.\n\nThese containers use it, so docker only removes it by force:\n{}",
                        list_names(&containers)
                    ),
                    answers: vec!["Force Remove"],
                }
            }
        }
        Node::Volume(volume) => {
            let containers = container_names(&snapshot.containers_using_volume(volume));
            let mut detail = format!(
                "All data in the volume “{}” is lost. This cannot be undone.",
                volume.name
            );
            if !containers.is_empty() {
                detail.push_str(&format!(
                    "\n\nThese containers use it, so docker will refuse until they are removed:\n{}",
                    list_names(&containers)
                ));
            }
            Question {
                title: format!("Remove volume “{}”?", volume.name),
                detail,
                answers: vec!["Remove"],
            }
        }
        Node::Network(network) => {
            let containers = container_names(&snapshot.containers_in_network(network));
            Question {
                title: format!("Remove network “{}”?", network.name),
                detail: if containers.is_empty() {
                    "No container is connected to it.".into()
                } else {
                    format!(
                        "These containers are connected to it:\n{}",
                        list_names(&containers)
                    )
                },
                answers: vec!["Remove"],
            }
        }
        Node::Group(..) | Node::Compose(..) => return None,
    })
}

pub(crate) fn compose_down_question(
    snapshot: &Snapshot,
    project: &str,
    with_volumes: bool,
) -> Question {
    let containers: Vec<String> = snapshot
        .containers
        .iter()
        .filter(|container| container.compose_project.as_deref() == Some(project))
        .map(|container| container.name.clone())
        .collect();
    let volumes: Vec<String> = snapshot
        .compose_volumes(project)
        .iter()
        .map(|volume| volume.name.clone())
        .collect();
    let mut detail = format!(
        "These containers and the project's networks are stopped and removed, with the files that were written inside the containers:\n{}",
        list_names(&containers)
    );
    if with_volumes {
        detail.push_str(&format!(
            "\n\nAll data in these volumes is lost. This cannot be undone:\n{}",
            if volumes.is_empty() {
                "every volume that the Compose files declare".to_owned()
            } else {
                list_names(&volumes)
            }
        ));
    } else {
        detail.push_str("\n\nThe volumes are kept.");
    }
    Question {
        title: format!("Take the Compose project “{project}” down?"),
        detail,
        answers: vec![if with_volumes {
            "Remove with Volumes"
        } else {
            "Take Down"
        }],
    }
}

pub(crate) fn prune_question(snapshot: &Snapshot, target: PruneTarget) -> Question {
    let stopped_containers = || {
        snapshot
            .containers
            .iter()
            .filter(|container| !container.running())
            .map(|container| container.name.clone())
            .collect::<Vec<_>>()
    };
    let unused_images = |only_untagged: bool| {
        snapshot
            .images
            .iter()
            .filter(|image| !only_untagged || is_untagged(image))
            .filter(|image| snapshot.containers_using_image(image).is_empty())
            .map(|image| image.reference())
            .collect::<Vec<_>>()
    };
    let unused_volumes = || {
        snapshot
            .volumes
            .iter()
            .filter(|volume| snapshot.containers_using_volume(volume).is_empty())
            .map(|volume| volume.name.clone())
            .collect::<Vec<_>>()
    };
    let unused_networks = || {
        snapshot
            .networks
            .iter()
            .filter(|network| !matches!(network.name.as_str(), "bridge" | "host" | "none"))
            .filter(|network| {
                !snapshot
                    .containers_in_network(network)
                    .iter()
                    .any(|container| container.running())
            })
            .map(|network| network.name.clone())
            .collect::<Vec<_>>()
    };
    let with_names = |text: &str, names: Vec<String>| {
        if names.is_empty() {
            format!("{text}\n\nThere are none in the list right now.")
        } else {
            format!("{text}\n{}", list_names(&names))
        }
    };
    let (title, detail) = match target {
        PruneTarget::Containers => (
            "Remove all stopped containers?",
            with_names(
                "Files that were written inside these containers are lost:",
                stopped_containers(),
            ),
        ),
        PruneTarget::DanglingImages => (
            "Remove all untagged images?",
            with_names(
                "These images have no name and are not used:",
                unused_images(true),
            ),
        ),
        PruneTarget::UnusedImages => (
            "Remove all unused images?",
            with_names(
                "No container uses these images. Those that were built here must be built again:",
                unused_images(false),
            ),
        ),
        PruneTarget::Volumes => (
            "Remove all unused volumes?",
            with_names(
                "All data in volumes that no container uses is lost. This cannot be undone. Newer Docker versions keep volumes that have a name.",
                unused_volumes(),
            ),
        ),
        PruneTarget::Networks => (
            "Remove all unused networks?",
            with_names(
                "No running container uses these networks:",
                unused_networks(),
            ),
        ),
        PruneTarget::System => (
            "Remove everything unused?",
            format!(
                "The build cache is lost, and:\n\n{}\n\n{}\n\n{}",
                with_names(
                    "Stopped containers with the files inside them:",
                    stopped_containers()
                ),
                with_names("Untagged images:", unused_images(true)),
                with_names("Unused networks:", unused_networks()),
            ),
        ),
    };
    Question {
        title: title.to_owned(),
        detail,
        answers: vec!["Remove"],
    }
}

/// The index of the chosen answer, or `None` for Cancel.
pub(crate) async fn ask(question: &Question, cx: &mut AsyncWindowContext) -> Option<usize> {
    let mut answers = vec!["Cancel"];
    answers.extend(&question.answers);
    let answer = cx
        .prompt(
            PromptLevel::Warning,
            &question.title,
            Some(&question.detail),
            &answers,
        )
        .await
        .ok()?;
    answer.checked_sub(1)
}

fn show_error(workspace: &WeakEntity<Workspace>, error: anyhow::Error, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| workspace.show_error(error, cx))
        .log_err();
}

/// Runs docker in a terminal of the window, without a shell in between.
pub(crate) fn spawn_in_terminal(
    workspace: &mut Workspace,
    command: TerminalCommand,
    title: String,
    cwd: Option<PathBuf>,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) -> Task<Option<Result<ExitStatus>>> {
    let task = SpawnInTerminal {
        id: TaskId(format!("docker: {title}")),
        full_label: title.clone(),
        label: title.clone(),
        command_label: title,
        command: None,
        shell: Shell::WithArguments {
            program: command.program,
            args: command.args,
            title_override: None,
        },
        cwd,
        env: command.environment.into_iter().collect(),
        use_new_terminal: true,
        allow_concurrent_runs: true,
        reveal: RevealStrategy::Always,
        ..Default::default()
    };
    workspace.spawn_in_terminal(task, window, cx)
}

impl Operations {
    fn spawn(
        &self,
        window: &mut Window,
        cx: &mut App,
        operation: impl AsyncFnOnce(&Self, &mut AsyncWindowContext) -> Result<()> + 'static,
    ) {
        let this = self.clone();
        window
            .spawn(cx, async move |cx| {
                if let Err(error) = operation(&this, cx).await {
                    cx.update(|_, cx| show_error(&this.workspace, error, cx))
                        .log_err();
                }
            })
            .detach();
    }

    async fn change(
        &self,
        ids: Vec<String>,
        progress: &'static str,
        args: Result<Vec<String>>,
        cx: &mut AsyncWindowContext,
    ) -> Result<String> {
        self.store
            .update(cx, |store, cx| {
                store.change(&self.connection, ids, progress, args, cx)
            })
            .await
    }

    /// `args` may read the file system.
    async fn run_in_terminal(
        &self,
        title: String,
        cwd: Option<PathBuf>,
        args: impl FnOnce() -> Result<Vec<String>> + Send + 'static,
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<ExitStatus>> {
        let client = self.store.update(cx, |store, cx| {
            if let Some(reason) = store.unsupported_reason(cx) {
                return Err(anyhow!(reason));
            }
            store.client(&self.connection, cx)
        })?;
        let command = client.terminal_command(args).await?;
        let exit = self.workspace.update_in(cx, |workspace, window, cx| {
            spawn_in_terminal(workspace, command, title, cwd, window, cx)
        })?;
        exit.await.transpose()
    }

    pub fn change_containers(
        &self,
        ids: Vec<String>,
        operation: ContainerOperation,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.spawn(window, cx, async move |this, cx| {
            this.store
                .update(cx, |store, cx| {
                    store.change_containers(&this.connection, ids, operation, cx)
                })
                .await?;
            Ok(())
        });
    }

    pub fn remove(&self, key: NodeKey, window: &mut Window, cx: &mut App) {
        let store = self.store.read(cx);
        let Some(snapshot) = store
            .connection(&self.connection)
            .map(|connection| &connection.snapshot)
        else {
            return;
        };
        let Some(node) = snapshot.find(&key) else {
            return;
        };
        let Some(question) = remove_question(snapshot, &node) else {
            return;
        };
        let (object, id, force) = match node {
            Node::Container(container) => (
                DockerObject::Container,
                container.id.clone(),
                container.running(),
            ),
            Node::Image(image) => (
                DockerObject::Image,
                // By name, docker keeps the other names of the image.
                if is_untagged(image) {
                    image.id.clone()
                } else {
                    image.reference()
                },
                !snapshot.containers_using_image(image).is_empty(),
            ),
            Node::Volume(volume) => (DockerObject::Volume, volume.name.clone(), false),
            Node::Network(network) => (DockerObject::Network, network.id.clone(), false),
            Node::Group(..) | Node::Compose(..) => return,
        };
        let busy_id = match key {
            NodeKey::Image { id, .. } => id,
            _ => id.clone(),
        };
        self.spawn(window, cx, async move |this, cx| {
            if ask(&question, cx).await.is_some() {
                this.change(
                    vec![busy_id],
                    "Removing…",
                    remove_args(object, &[id], force),
                    cx,
                )
                .await?;
            }
            Ok(())
        });
    }

    pub fn prune(&self, target: PruneTarget, window: &mut Window, cx: &mut App) {
        let Some(question) = self
            .store
            .read(cx)
            .connection(&self.connection)
            .map(|connection| prune_question(&connection.snapshot, target))
        else {
            return;
        };
        self.spawn(window, cx, async move |this, cx| {
            if ask(&question, cx).await.is_some() {
                this.change(Vec::new(), "Removing…", Ok(prune_args(target)), cx)
                    .await?;
            }
            Ok(())
        });
    }

    pub fn compose(
        &self,
        project: String,
        operation: ComposeOperation,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(snapshot) = self
            .store
            .read(cx)
            .connection(&self.connection)
            .map(|connection| &connection.snapshot)
        else {
            return;
        };
        let question = match operation {
            ComposeOperation::Down => Some(compose_down_question(snapshot, &project, false)),
            ComposeOperation::DownWithVolumes => {
                Some(compose_down_question(snapshot, &project, true))
            }
            _ => None,
        };
        let project: ComposeProject = snapshot.compose_project(&project);
        self.spawn(window, cx, async move |this, cx| {
            if let Some(question) = question
                && ask(&question, cx).await.is_none()
            {
                return Ok(());
            }
            let title = compose_title(operation, &project.name);
            this.run_in_terminal(
                title,
                None,
                move || compose_project_args(&project, operation),
                cx,
            )
            .await?;
            Ok(())
        });
    }

    /// Compose for a file in the editor, optionally for one of its services.
    pub fn compose_file(
        &self,
        file: PathBuf,
        service: Option<String>,
        operation: ComposeOperation,
        window: &mut Window,
        cx: &mut App,
    ) {
        let name = service.clone().unwrap_or_else(|| {
            file.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        let question = (operation == ComposeOperation::Down).then(|| Question {
            title: format!("Take “{name}” down?"),
            detail: format!(
                "The containers and networks of {} are stopped and removed, with the files that were written inside the containers. The volumes are kept.",
                file.display()
            ),
            answers: vec!["Take Down"],
        });
        self.spawn(window, cx, async move |this, cx| {
            if let Some(question) = question
                && ask(&question, cx).await.is_none()
            {
                return Ok(());
            }
            let cwd = file.parent().map(Path::to_path_buf);
            this.run_in_terminal(
                compose_title(operation, &name),
                cwd,
                move || compose_file_args(&file, service.as_deref(), operation),
                cx,
            )
            .await?;
            Ok(())
        });
    }

    pub fn open_terminal(
        &self,
        container: String,
        name: String,
        as_root: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.spawn(window, cx, async move |this, cx| {
            let title = if as_root {
                format!("{name} (root)")
            } else {
                name
            };
            this.run_in_terminal(title, None, move || exec_args(&container, as_root), cx)
                .await?;
            Ok(())
        });
    }

    pub fn build(
        &self,
        file: PathBuf,
        tag: String,
        stage: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.spawn(window, cx, async move |this, cx| {
            this.build_image(file, tag, stage, cx).await?;
            Ok(())
        });
    }

    async fn build_image(
        &self,
        file: PathBuf,
        tag: String,
        stage: Option<String>,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool> {
        let cwd = file.parent().map(Path::to_path_buf);
        let title = match &stage {
            Some(stage) => format!("Build stage {stage}"),
            None => format!("Build {tag}"),
        };
        let exit = self
            .run_in_terminal(
                title,
                cwd,
                move || build_args(&file, Some(&tag), stage.as_deref()),
                cx,
            )
            .await?;
        Ok(exit.is_some_and(|status| status.success()))
    }

    /// Builds the image of a Dockerfile, then asks how to run it.
    pub fn build_and_run(&self, file: PathBuf, tag: String, window: &mut Window, cx: &mut App) {
        self.spawn(window, cx, async move |this, cx| {
            // A failed build says why in its terminal.
            if this.build_image(file, tag.clone(), None, cx).await? {
                cx.update(|window, cx| this.run_image_dialog(tag, window, cx))?;
            }
            Ok(())
        });
    }

    pub fn run_image_dialog(&self, image: String, window: &mut Window, cx: &mut App) {
        let operations = self.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    RunImageDialog::new(operations, image, window, cx)
                });
            })
            .log_err();
    }

    /// Runs a container in the background, replacing one of the same name only when the user
    /// agrees.
    pub fn run_image(&self, options: RunOptions, window: &mut Window, cx: &mut App) {
        self.spawn(window, cx, async move |this, cx| {
            let client = this.store.update(cx, |store, cx| {
                if let Some(reason) = store.unsupported_reason(cx) {
                    return Err(anyhow!(reason));
                }
                store.client(&this.connection, cx)
            })?;
            let mut options = options;
            let name = options
                .name
                .get_or_insert_with(|| container_name(&options.image))
                .clone();
            let listing = client.list(vec![DockerObject::Container]).await;
            let containers = listing
                .containers
                .unwrap_or_else(|| Ok(Vec::new()))
                .map_err(|error| anyhow!(error))?;
            if let Some(existing) = containers.iter().find(|container| container.name == name) {
                let question = Question {
                    title: format!("Replace container “{name}”?"),
                    detail: format!(
                        "A container with this name exists ({}). It is removed, with the files that were written inside it. Its volumes are kept.",
                        existing.status
                    ),
                    answers: vec!["Replace"],
                };
                if ask(&question, cx).await.is_none() {
                    return Ok(());
                }
                client
                    .change(remove_args(
                        DockerObject::Container,
                        std::slice::from_ref(&existing.id),
                        true,
                    ))
                    .await?;
            }
            client.run_container(&options).await?;
            Ok(())
        });
    }

    pub fn pull(&self, reference: String, window: &mut Window, cx: &mut App) {
        self.spawn(window, cx, async move |this, cx| {
            this.run_in_terminal(
                format!("Pull {reference}"),
                None,
                move || pull_args(&reference),
                cx,
            )
            .await?;
            Ok(())
        });
    }

    pub fn pull_dialog(&self, window: &mut Window, cx: &mut App) {
        let operations = self.clone();
        self.open_text_dialog(
            "Pull Image",
            "Image",
            "postgres:16 or ghcr.io/team/app:latest",
            String::new(),
            "Pull",
            |text| pull_args(text).map(|_| ()),
            move |reference, window, cx| operations.pull(reference, window, cx),
            window,
            cx,
        );
    }

    pub fn tag_dialog(&self, image: String, window: &mut Window, cx: &mut App) {
        let operations = self.clone();
        self.open_text_dialog(
            "Add Tag",
            "New name of the image",
            "registry.example.com/team/app:1.0",
            String::new(),
            "Add Tag",
            |text| tag_args("image", text).map(|_| ()),
            move |target, window, cx| {
                let image = image.clone();
                operations.spawn(window, cx, async move |this, cx| {
                    let args = tag_args(&image, &target);
                    this.change(vec![image], "Tagging…", args, cx).await?;
                    Ok(())
                });
            },
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_text_dialog(
        &self,
        title: &'static str,
        label: &'static str,
        placeholder: &'static str,
        text: String,
        button: &'static str,
        validate: fn(&str) -> Result<()>,
        on_confirm: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    TextDialog::new(
                        title,
                        label,
                        placeholder,
                        &text,
                        button,
                        validate,
                        Box::new(on_confirm),
                        window,
                        cx,
                    )
                });
            })
            .log_err();
    }
}

fn compose_title(operation: ComposeOperation, name: &str) -> String {
    let verb = match operation {
        ComposeOperation::Up => "up",
        ComposeOperation::Start => "start",
        ComposeOperation::Stop => "stop",
        ComposeOperation::Restart => "restart",
        ComposeOperation::Down | ComposeOperation::DownWithVolumes => "down",
        ComposeOperation::Logs => "logs",
    };
    format!("Compose {verb}: {name}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{container, image, network, volume};

    fn snapshot() -> Snapshot {
        let mut database = container("shop-db-1", "running", Some(("shop", "db")));
        database.image = "postgres:16".into();
        database.mounts = vec!["shop_pgdata".into()];
        database.networks = vec!["shop_default".into()];
        Snapshot {
            containers: vec![database, container("old", "exited", None)],
            images: vec![
                image("sha256:1", "postgres", "16"),
                image("sha256:2", "nginx", "1"),
                image("sha256:3", "<none>", "<none>"),
            ],
            volumes: vec![volume("shop_pgdata", Some("shop")), volume("unused", None)],
            networks: vec![network("n1", "shop_default"), network("n2", "bridge")],
        }
    }

    #[test]
    fn removals_name_what_is_lost() {
        let snapshot = snapshot();
        let question = |node: Node| remove_question(&snapshot, &node).unwrap();

        let running = question(Node::Container(&snapshot.containers[0]));
        assert!(running.title.contains("shop-db-1"));
        assert!(running.detail.contains("running and will be stopped"));
        assert!(running.detail.contains("Files"));
        let stopped = question(Node::Container(&snapshot.containers[1]));
        assert!(!stopped.detail.contains("running"));

        let used = question(Node::Image(&snapshot.images[0]));
        assert_eq!(used.answers, ["Force Remove"]);
        assert!(used.detail.contains("shop-db-1"));
        assert_eq!(
            question(Node::Image(&snapshot.images[1])).answers,
            ["Remove"]
        );

        let data = question(Node::Volume(&snapshot.volumes[0]));
        assert!(data.detail.contains("All data in the volume “shop_pgdata”"));
        assert!(data.detail.contains("shop-db-1"));
        assert!(
            question(Node::Network(&snapshot.networks[0]))
                .detail
                .contains("shop-db-1")
        );
    }

    #[test]
    fn taking_a_project_down_names_containers_and_volumes() {
        let snapshot = snapshot();
        let kept = compose_down_question(&snapshot, "shop", false);
        assert!(kept.detail.contains("shop-db-1"));
        assert!(kept.detail.contains("volumes are kept"));
        assert!(!kept.detail.contains("shop_pgdata"));
        let lost = compose_down_question(&snapshot, "shop", true);
        assert!(lost.detail.contains("All data in these volumes is lost"));
        assert!(lost.detail.contains("shop_pgdata"));
        assert_ne!(kept.answers, lost.answers);
    }

    #[test]
    fn pruning_names_what_is_unused() {
        let snapshot = snapshot();
        let detail = |target| prune_question(&snapshot, target).detail;
        let containers = detail(PruneTarget::Containers);
        assert!(containers.contains("• old") && !containers.contains("shop-db-1"));
        assert_eq!(detail(PruneTarget::DanglingImages).matches('•').count(), 1);
        let images = detail(PruneTarget::UnusedImages);
        assert!(images.contains("nginx:1") && !images.contains("postgres:16"));
        let volumes = detail(PruneTarget::Volumes);
        assert!(volumes.contains("• unused") && !volumes.contains("shop_pgdata"));
        assert!(detail(PruneTarget::Networks).contains("none in the list"));
        assert!(detail(PruneTarget::System).contains("build cache"));
    }

    #[test]
    fn long_lists_are_counted() {
        let names: Vec<String> = (0..12).map(|index| format!("c{index}")).collect();
        let text = list_names(&names);
        assert!(text.contains("• c9") && !text.contains("c10"));
        assert!(text.ends_with("and 2 more"));
    }
}
