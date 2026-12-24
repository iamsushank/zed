//! The commands One IDE gives to the `docker` command line tool, and running them.
//!
//! Arguments are always passed as a list, never through a shell. Commands are logged by their verb
//! only: their arguments can carry environment values.

use crate::connection::DockerEndpoint;
use crate::model::{
    DockerAvailability, DockerContainer, DockerImage, DockerNetwork, DockerVolume, PS_FORMAT,
    parse_containers, parse_images, parse_networks, parse_version, parse_volumes,
};
use crate::process::{ProcessRegistry, ProcessStream};
use anyhow::{Result, anyhow, bail};
use collections::HashMap;
use gpui::{BackgroundExecutor, Task};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Listing commands normally answer in well under a second; a wedged daemon must not keep the tree
/// waiting forever.
const QUICK: Duration = Duration::from_secs(20);
const AVAILABILITY: Duration = Duration::from_secs(15);
/// Stop and restart wait for the container's grace period (10 s by default).
const LIFECYCLE: Duration = Duration::from_secs(90);
/// Running an image may pull it first.
const RUN: Duration = Duration::from_secs(30 * 60);
const JSON: &str = "{{json .}}";

pub const NOT_INSTALLED: &str = "The docker command line tool was not found. Install Docker, or \
     set the path of the docker executable in the settings.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerOperation {
    Start,
    Stop,
    Restart,
    Pause,
    Unpause,
}

impl ContainerOperation {
    fn verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Pause => "pause",
            Self::Unpause => "unpause",
        }
    }

    pub fn progress(self) -> &'static str {
        match self {
            Self::Start => "Starting…",
            Self::Stop => "Stopping…",
            Self::Restart => "Restarting…",
            Self::Pause => "Pausing…",
            Self::Unpause => "Unpausing…",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DockerObject {
    Container,
    Image,
    Volume,
    Network,
}

impl DockerObject {
    pub const ALL: [Self; 4] = [Self::Container, Self::Image, Self::Volume, Self::Network];

    pub fn noun(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Image => "image",
            Self::Volume => "volume",
            Self::Network => "network",
        }
    }

    pub fn from_noun(noun: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|object| object.noun() == noun)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PruneTarget {
    Containers,
    /// Dangling images only.
    DanglingImages,
    /// Every image no container uses.
    UnusedImages,
    Volumes,
    Networks,
    /// Stopped containers, unused networks, dangling images and build cache.
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposeOperation {
    Up,
    Start,
    Stop,
    Restart,
    /// Stops and removes the project's containers and networks.
    Down,
    /// Also removes the project's volumes and the data in them.
    DownWithVolumes,
    Logs,
}

/// A Compose project as the labels of its containers describe it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposeProject {
    pub name: String,
    pub files: Vec<String>,
    pub working_directory: Option<String>,
}

/// A container to run in the background.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub image: String,
    pub name: Option<String>,
    pub ports: Vec<String>,
    pub volumes: Vec<String>,
    pub environment: Vec<String>,
    pub command: Vec<String>,
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// Rejects what docker would read as an option.
fn check_identifier<'a>(identifier: &'a str, message: &str) -> Result<&'a str> {
    let identifier = identifier.trim();
    if identifier.is_empty()
        || identifier.starts_with('-')
        || identifier.contains(char::is_whitespace)
    {
        bail!("{message}");
    }
    Ok(identifier)
}

fn check_identifiers(identifiers: &[String]) -> Result<Vec<String>> {
    if identifiers.is_empty() {
        bail!("Nothing is selected");
    }
    identifiers
        .iter()
        .map(|identifier| {
            check_identifier(identifier, "Invalid Docker identifier").map(str::to_owned)
        })
        .collect()
}

pub fn container_args(operation: ContainerOperation, ids: &[String]) -> Result<Vec<String>> {
    let mut args = strings(&["container", operation.verb()]);
    args.extend(check_identifiers(ids)?);
    Ok(args)
}

pub fn list_args(object: DockerObject) -> Vec<String> {
    match object {
        DockerObject::Container => strings(&["ps", "--all", "--no-trunc", "--format", PS_FORMAT]),
        DockerObject::Image => strings(&["image", "ls", "--no-trunc", "--format", JSON]),
        DockerObject::Volume => strings(&["volume", "ls", "--format", JSON]),
        DockerObject::Network => strings(&["network", "ls", "--no-trunc", "--format", JSON]),
    }
}

/// `force` stops running containers and untags used images first.
pub fn remove_args(object: DockerObject, ids: &[String], force: bool) -> Result<Vec<String>> {
    let mut args = strings(&[object.noun(), "rm"]);
    if force && object != DockerObject::Network {
        args.push("--force".into());
    }
    args.extend(check_identifiers(ids)?);
    Ok(args)
}

pub fn inspect_args(object: DockerObject, id: &str) -> Result<Vec<String>> {
    let id = check_identifier(id, "Invalid Docker identifier")?;
    Ok(strings(&["inspect", "--type", object.noun(), id]))
}

pub fn history_args(id: &str) -> Result<Vec<String>> {
    let id = check_identifier(id, "Invalid Docker identifier")?;
    Ok(strings(&[
        "image",
        "history",
        "--no-trunc",
        "--format",
        JSON,
        id,
    ]))
}

pub fn top_args(id: &str) -> Result<Vec<String>> {
    let id = check_identifier(id, "Invalid Docker identifier")?;
    Ok(strings(&["top", id]))
}

pub fn stats_args(id: &str) -> Result<Vec<String>> {
    let id = check_identifier(id, "Invalid Docker identifier")?;
    Ok(strings(&["stats", "--no-trunc", "--format", JSON, id]))
}

pub fn logs_args(id: &str, tail: usize, follow: bool, timestamps: bool) -> Result<Vec<String>> {
    let id = check_identifier(id, "Invalid Docker identifier")?;
    let mut args = strings(&["logs", "--tail", &tail.to_string()]);
    if follow {
        args.push("--follow".into());
    }
    if timestamps {
        args.push("--timestamps".into());
    }
    args.push(id.to_owned());
    Ok(args)
}

pub fn events_args() -> Vec<String> {
    let mut args = strings(&["events"]);
    for object in DockerObject::ALL {
        args.push("--filter".into());
        args.push(format!("type={}", object.noun()));
    }
    args.extend(strings(&["--format", JSON]));
    args
}

pub fn pull_args(reference: &str) -> Result<Vec<String>> {
    let reference = check_identifier(reference, "Enter an image name, e.g. postgres:16")?;
    Ok(strings(&["pull", reference]))
}

pub fn tag_args(source: &str, target: &str) -> Result<Vec<String>> {
    let source = check_identifier(source, "Invalid Docker identifier")?;
    let target = check_identifier(target, "Enter an image name, e.g. team/app:1.0")?;
    Ok(strings(&["image", "tag", source, target]))
}

pub fn run_args(options: &RunOptions) -> Result<Vec<String>> {
    let image = check_identifier(&options.image, "Enter an image name, e.g. postgres:16")?;
    let mut args = strings(&["run", "--detach"]);
    if let Some(name) = &options.name {
        args.push("--name".into());
        args.push(check_identifier(name, "Enter a container name without spaces")?.to_owned());
    }
    for (option, values) in [
        ("--publish", &options.ports),
        ("--volume", &options.volumes),
        ("--env", &options.environment),
    ] {
        for value in values {
            args.push(option.into());
            args.push(value.clone());
        }
    }
    args.push(image.to_owned());
    args.extend(options.command.iter().cloned());
    Ok(args)
}

pub fn build_args(file: &Path, tag: Option<&str>, stage: Option<&str>) -> Result<Vec<String>> {
    let Some(context) = file.parent() else {
        bail!("The Dockerfile has no folder to build from");
    };
    let mut args = strings(&["build", "--file", &file.to_string_lossy()]);
    if let Some(tag) = tag {
        args.push("--tag".into());
        args.push(check_identifier(tag, "Invalid image name")?.to_owned());
    }
    if let Some(stage) = stage {
        args.push("--target".into());
        args.push(check_identifier(stage, "Invalid build stage")?.to_owned());
    }
    args.push(context.to_string_lossy().into_owned());
    Ok(args)
}

pub fn prune_args(target: PruneTarget) -> Vec<String> {
    strings(match target {
        PruneTarget::Containers => &["container", "prune", "--force"],
        PruneTarget::DanglingImages => &["image", "prune", "--force"],
        PruneTarget::UnusedImages => &["image", "prune", "--all", "--force"],
        PruneTarget::Volumes => &["volume", "prune", "--force"],
        PruneTarget::Networks => &["network", "prune", "--force"],
        PruneTarget::System => &["system", "prune", "--force"],
    })
}

/// The project's files are passed when all of them are on this machine, so commands that need the
/// model keep working. Reads the file system.
pub fn compose_project_args(
    project: &ComposeProject,
    operation: ComposeOperation,
) -> Result<Vec<String>> {
    let mut args = strings(&["compose", "--project-name", &project.name]);
    let has_files =
        !project.files.is_empty() && project.files.iter().all(|file| Path::new(file).is_file());
    if has_files {
        for file in &project.files {
            args.push("--file".into());
            args.push(file.clone());
        }
        if let Some(directory) = project
            .working_directory
            .as_ref()
            .filter(|directory| Path::new(directory).is_dir())
        {
            args.push("--project-directory".into());
            args.push(directory.clone());
        }
    } else if operation == ComposeOperation::Up {
        bail!(
            "The Compose files of “{}” are not on this machine",
            project.name
        );
    }
    args.extend(compose_operation_args(operation));
    Ok(args)
}

/// Compose for one file of the project, optionally for one of its services.
pub fn compose_file_args(
    file: &Path,
    service: Option<&str>,
    operation: ComposeOperation,
) -> Result<Vec<String>> {
    let mut args = strings(&["compose", "--file", &file.to_string_lossy()]);
    args.extend(compose_operation_args(operation));
    if let Some(service) = service {
        args.push(check_identifier(service, "Invalid service name")?.to_owned());
    }
    Ok(args)
}

fn compose_operation_args(operation: ComposeOperation) -> Vec<String> {
    strings(match operation {
        ComposeOperation::Up => &["up", "--detach"],
        ComposeOperation::Start => &["start"],
        ComposeOperation::Stop => &["stop"],
        ComposeOperation::Restart => &["restart"],
        ComposeOperation::Down => &["down"],
        ComposeOperation::DownWithVolumes => &["down", "--volumes"],
        ComposeOperation::Logs => &["logs", "--follow", "--tail", "1000"],
    })
}

/// A shell in the container: bash when it is there, otherwise sh.
pub fn exec_args(id: &str, as_root: bool) -> Result<Vec<String>> {
    let id = check_identifier(id, "Invalid Docker identifier")?;
    let mut args = strings(&["exec", "--interactive", "--tty"]);
    if as_root {
        // By id: an image without /etc/passwd has no user named root.
        args.extend(strings(&["--user", "0"]));
    }
    args.extend(strings(&[
        id,
        "sh",
        "-c",
        "command -v bash >/dev/null 2>&1 && exec bash || exec sh",
    ]));
    Ok(args)
}

/// Applications on macOS start with a minimal `PATH`, so the usual install locations are looked at
/// after it.
fn find_executable(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(configured) = configured.map(str::trim).filter(|path| !path.is_empty()) {
        let path = PathBuf::from(shellexpand::tilde(configured).as_ref());
        return path.is_file().then_some(path);
    }
    // A test that forgets to name its fake must not reach the real Docker.
    if cfg!(any(test, feature = "test-support")) {
        return None;
    }
    which::which("docker").ok().or_else(|| {
        let mut candidates: Vec<PathBuf> = if cfg!(windows) {
            vec![PathBuf::from(
                r"C:\Program Files\Docker\Docker\resources\bin\docker.exe",
            )]
        } else {
            [
                "/usr/local/bin/docker",
                "/opt/homebrew/bin/docker",
                "/Applications/Docker.app/Contents/Resources/bin/docker",
                "/usr/bin/docker",
                "/snap/bin/docker",
            ]
            .iter()
            .map(PathBuf::from)
            .collect()
        };
        if !cfg!(windows) {
            let home = util::paths::home_dir();
            candidates.push(home.join(".orbstack/bin/docker"));
            candidates.push(home.join(".rd/bin/docker"));
            candidates.push(home.join(".docker/bin/docker"));
        }
        candidates.into_iter().find(|path| path.is_file())
    })
}

/// `PATH` starting with docker's folder, where its credential helpers are.
fn path_with(executable: &Path) -> Option<String> {
    let directory = executable.parent()?;
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut directories = vec![directory.to_path_buf()];
    directories.extend(std::env::split_paths(&current).filter(|path| path != directory));
    let path = std::env::join_paths(directories).ok()?;
    Some(path.to_string_lossy().into_owned())
}

pub(crate) fn failure(args: &[String], stderr: &str, stdout: &str) -> anyhow::Error {
    let message = [stderr, stdout]
        .iter()
        .map(|text| text.trim())
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    let message = message
        .strip_prefix("Error response from daemon: ")
        .unwrap_or(message);
    if message.is_empty() {
        let verb = args.first().map(String::as_str).unwrap_or_default();
        anyhow!("docker {verb} failed")
    } else {
        anyhow!("{message}")
    }
}

/// A docker command for the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalCommand {
    pub program: String,
    pub args: Vec<String>,
    pub environment: HashMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub containers: Option<Result<Vec<DockerContainer>, String>>,
    pub images: Option<Result<Vec<DockerImage>, String>>,
    pub volumes: Option<Result<Vec<DockerVolume>, String>>,
    pub networks: Option<Result<Vec<DockerNetwork>, String>>,
}

/// Runs docker for one connection, off the foreground thread.
#[derive(Clone)]
pub struct DockerClient {
    endpoint: DockerEndpoint,
    executable: Option<String>,
    processes: ProcessRegistry,
    executor: BackgroundExecutor,
}

impl DockerClient {
    pub fn new(
        endpoint: DockerEndpoint,
        executable: Option<String>,
        processes: ProcessRegistry,
        executor: BackgroundExecutor,
    ) -> Self {
        Self {
            endpoint,
            executable,
            processes,
            executor,
        }
    }

    fn command(&self, args: &[String]) -> Result<Command> {
        self.endpoint.validate()?;
        let executable =
            find_executable(self.executable.as_deref()).ok_or_else(|| anyhow!(NOT_INSTALLED))?;
        let mut command = util::command::new_std_command(&executable);
        self.endpoint.apply(&mut command);
        command
            .args(args)
            .env("DOCKER_CLI_HINTS", "false")
            .env("NO_COLOR", "1");
        if let Some(path) = path_with(&executable) {
            command.env("PATH", path);
        }
        log::debug!(
            "docker {}",
            args.first().map(String::as_str).unwrap_or_default()
        );
        Ok(command)
    }

    async fn run_with_timeout(&self, args: &[String], timeout: Duration) -> Result<String> {
        let output = self
            .processes
            .run(self.command(args)?, timeout, &self.executor)
            .await?;
        if output.success {
            Ok(output.stdout)
        } else {
            Err(failure(args, &output.stderr, &output.stdout))
        }
    }

    /// A command that only reads.
    pub fn query(&self, args: Result<Vec<String>>) -> Task<Result<String>> {
        self.spawn(args, QUICK)
    }

    /// A command that changes something.
    pub fn change(&self, args: Result<Vec<String>>) -> Task<Result<String>> {
        self.spawn(args, LIFECYCLE)
    }

    pub fn run_container(&self, options: &RunOptions) -> Task<Result<String>> {
        self.spawn(run_args(options), RUN)
    }

    fn spawn(&self, args: Result<Vec<String>>, timeout: Duration) -> Task<Result<String>> {
        let client = self.clone();
        self.executor
            .spawn(async move { client.run_with_timeout(&args?, timeout).await })
    }

    pub fn stream(&self, args: Result<Vec<String>>) -> Task<Result<ProcessStream>> {
        let client = self.clone();
        self.executor.spawn(async move {
            client
                .processes
                .stream(client.command(&args?)?, &client.executor)
        })
    }

    pub fn availability(&self) -> Task<DockerAvailability> {
        let client = self.clone();
        self.executor.spawn(async move {
            let args = strings(&["version", "--format", JSON]);
            if find_executable(client.executable.as_deref()).is_none() {
                return DockerAvailability::NotInstalled;
            }
            let output = match client.command(&args) {
                Ok(command) => {
                    client
                        .processes
                        .run(command, AVAILABILITY, &client.executor)
                        .await
                }
                Err(error) => Err(error),
            };
            match output {
                Ok(output) => parse_version(&output.stdout, &output.stderr, output.success),
                Err(error) => DockerAvailability::DaemonDown {
                    message: error.to_string(),
                    context: None,
                },
            }
        })
    }

    /// Lists the kinds of `objects`, all at the same time.
    pub fn list(&self, objects: Vec<DockerObject>) -> Task<Listing> {
        let client = self.clone();
        self.executor.spawn(async move {
            let outputs = futures::future::join_all(objects.into_iter().map(|object| {
                let client = client.clone();
                async move {
                    let output = client.run_with_timeout(&list_args(object), QUICK).await;
                    (object, output.map_err(|error| error.to_string()))
                }
            }))
            .await;
            let mut listing = Listing::default();
            for (object, output) in outputs {
                match object {
                    DockerObject::Container => {
                        listing.containers = Some(output.map(|text| parse_containers(&text)))
                    }
                    DockerObject::Image => {
                        listing.images = Some(output.map(|text| parse_images(&text)))
                    }
                    DockerObject::Volume => {
                        listing.volumes = Some(output.map(|text| parse_volumes(&text)))
                    }
                    DockerObject::Network => {
                        listing.networks = Some(output.map(|text| parse_networks(&text)))
                    }
                }
            }
            listing
        })
    }

    /// `args` is called in the background because it may read the file system.
    pub fn terminal_command(
        &self,
        args: impl FnOnce() -> Result<Vec<String>> + Send + 'static,
    ) -> Task<Result<TerminalCommand>> {
        let client = self.clone();
        self.executor.spawn(async move {
            client.endpoint.validate()?;
            let executable = find_executable(client.executable.as_deref())
                .ok_or_else(|| anyhow!(NOT_INSTALLED))?;
            let mut all_args = client.endpoint.global_args();
            all_args.extend(args()?);
            let mut environment = HashMap::default();
            if let Some(path) = path_with(&executable) {
                environment.insert("PATH".to_owned(), path);
            }
            if client.endpoint != DockerEndpoint::Default {
                // A terminal can't unset an inherited variable; docker reads an empty one as unset.
                for name in ["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_TLS_VERIFY"] {
                    environment.insert(name.to_owned(), String::new());
                }
            }
            Ok(TerminalCommand {
                program: executable.to_string_lossy().into_owned(),
                args: all_args,
                environment,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(ids: &[&str]) -> Vec<String> {
        strings(ids)
    }

    #[test]
    fn container_operations() {
        for (operation, verb) in [
            (ContainerOperation::Start, "start"),
            (ContainerOperation::Stop, "stop"),
            (ContainerOperation::Restart, "restart"),
            (ContainerOperation::Pause, "pause"),
            (ContainerOperation::Unpause, "unpause"),
        ] {
            assert_eq!(
                container_args(operation, &ids(&["a", "b"])).unwrap(),
                ["container", verb, "a", "b"]
            );
        }
        assert!(container_args(ContainerOperation::Stop, &[]).is_err());
        assert!(container_args(ContainerOperation::Stop, &ids(&["--all"])).is_err());
    }

    #[test]
    fn removals() {
        let id = ids(&["x"]);
        assert_eq!(
            remove_args(DockerObject::Container, &id, true).unwrap(),
            ["container", "rm", "--force", "x"]
        );
        assert_eq!(
            remove_args(DockerObject::Image, &id, false).unwrap(),
            ["image", "rm", "x"]
        );
        assert_eq!(
            remove_args(DockerObject::Volume, &id, false).unwrap(),
            ["volume", "rm", "x"]
        );
        assert_eq!(
            remove_args(DockerObject::Network, &id, true).unwrap(),
            ["network", "rm", "x"],
            "networks can't be forced"
        );
        assert!(remove_args(DockerObject::Volume, &[], true).is_err());
    }

    #[test]
    fn prunes() {
        for (target, args) in [
            (PruneTarget::Containers, "container prune --force"),
            (PruneTarget::DanglingImages, "image prune --force"),
            (PruneTarget::UnusedImages, "image prune --all --force"),
            (PruneTarget::Volumes, "volume prune --force"),
            (PruneTarget::Networks, "network prune --force"),
            (PruneTarget::System, "system prune --force"),
        ] {
            assert_eq!(prune_args(target).join(" "), args);
        }
    }

    #[test]
    fn reading_commands() {
        assert_eq!(
            inspect_args(DockerObject::Volume, "data").unwrap(),
            ["inspect", "--type", "volume", "data"]
        );
        assert_eq!(top_args("c1").unwrap(), ["top", "c1"]);
        assert_eq!(
            stats_args("c1").unwrap(),
            ["stats", "--no-trunc", "--format", "{{json .}}", "c1"]
        );
        assert_eq!(
            history_args("sha256:1").unwrap().join(" "),
            "image history --no-trunc --format {{json .}} sha256:1"
        );
        assert_eq!(
            logs_args("c1", 1000, true, true).unwrap().join(" "),
            "logs --tail 1000 --follow --timestamps c1"
        );
        assert_eq!(
            logs_args("c1", 5, false, false).unwrap().join(" "),
            "logs --tail 5 c1"
        );
        assert_eq!(
            events_args().join(" "),
            "events --filter type=container --filter type=image --filter type=volume \
             --filter type=network --format {{json .}}"
        );
        assert!(top_args("--help").is_err());
    }

    #[test]
    fn images() {
        assert_eq!(pull_args(" postgres:16 ").unwrap(), ["pull", "postgres:16"]);
        assert!(pull_args("").is_err());
        assert!(pull_args("--all-tags").is_err());
        assert_eq!(
            tag_args("sha256:1", "team/app:1").unwrap(),
            ["image", "tag", "sha256:1", "team/app:1"]
        );
        assert!(tag_args("sha256:1", "a b").is_err());
        let options = RunOptions {
            image: "postgres:16".into(),
            name: Some("db".into()),
            ports: ids(&["5432:5432"]),
            volumes: ids(&["./my data:/data"]),
            environment: ids(&["PASSWORD=a b; rm -rf /"]),
            command: ids(&["postgres", "-c", "x=1"]),
        };
        assert_eq!(
            run_args(&options).unwrap(),
            [
                "run",
                "--detach",
                "--name",
                "db",
                "--publish",
                "5432:5432",
                "--volume",
                "./my data:/data",
                "--env",
                "PASSWORD=a b; rm -rf /",
                "postgres:16",
                "postgres",
                "-c",
                "x=1"
            ]
        );
        assert!(run_args(&RunOptions::default()).is_err());
    }

    #[test]
    fn dockerfile_builds() {
        assert_eq!(
            build_args(
                Path::new("/work/my app/Dockerfile"),
                Some("my-app:latest"),
                Some("test")
            )
            .unwrap(),
            [
                "build",
                "--file",
                "/work/my app/Dockerfile",
                "--tag",
                "my-app:latest",
                "--target",
                "test",
                "/work/my app"
            ]
        );
    }

    #[test]
    fn compose() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("compose.yaml");
        std::fs::write(&file, "services:\n").unwrap();
        let file = file.to_string_lossy().into_owned();
        let working_directory = directory.path().to_string_lossy().into_owned();
        let mut project = ComposeProject {
            name: "shop".into(),
            files: vec![file.clone()],
            working_directory: Some(working_directory.clone()),
        };
        let prefix = [
            "compose",
            "--project-name",
            "shop",
            "--file",
            &file,
            "--project-directory",
            &working_directory,
        ];
        for (operation, expected) in [
            (ComposeOperation::Up, "up --detach"),
            (ComposeOperation::Start, "start"),
            (ComposeOperation::Stop, "stop"),
            (ComposeOperation::Restart, "restart"),
            (ComposeOperation::Down, "down"),
            (ComposeOperation::DownWithVolumes, "down --volumes"),
            (ComposeOperation::Logs, "logs --follow --tail 1000"),
        ] {
            let args = compose_project_args(&project, operation).unwrap();
            assert_eq!(args[..prefix.len()], prefix);
            assert_eq!(args[prefix.len()..].join(" "), expected);
        }

        project.files.push("/nonexistent/override.yaml".into());
        assert_eq!(
            compose_project_args(&project, ComposeOperation::Down).unwrap(),
            ["compose", "--project-name", "shop", "down"]
        );
        assert!(compose_project_args(&project, ComposeOperation::Up).is_err());

        assert_eq!(
            compose_file_args(
                Path::new("/w/compose.yaml"),
                Some("db"),
                ComposeOperation::Up
            )
            .unwrap()
            .join(" "),
            "compose --file /w/compose.yaml up --detach db"
        );
    }

    #[test]
    fn terminals_in_a_container() {
        let args = exec_args("c1", true).unwrap();
        assert_eq!(
            args[..8],
            [
                "exec",
                "--interactive",
                "--tty",
                "--user",
                "0",
                "c1",
                "sh",
                "-c"
            ]
        );
        assert!(
            !exec_args("c1", false)
                .unwrap()
                .contains(&"--user".to_owned())
        );
    }

    #[test]
    fn failures_show_the_message_of_docker() {
        let args = strings(&["container", "start", "x"]);
        let error = failure(
            &args,
            "Error response from daemon: No such container: x\n",
            "",
        );
        assert_eq!(error.to_string(), "No such container: x");
        assert_eq!(
            failure(&args, "", " ").to_string(),
            "docker container failed"
        );
    }
}
