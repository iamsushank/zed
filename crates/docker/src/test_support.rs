//! A `docker` executable for tests, so that they never reach the real one.

use crate::model::{DockerContainer, DockerImage, DockerNetwork, DockerVolume};
use gpui::{Task, TestAppContext};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Answers the commands One IDE runs from files in its folder, and records their arguments.
pub struct FakeDocker {
    directory: tempfile::TempDir,
}

const CONTAINERS: &str = include_str!("../tests/fixtures/ps.jsonl");
const IMAGES: &str = include_str!("../tests/fixtures/images.jsonl");
const VOLUMES: &str = include_str!("../tests/fixtures/volumes.jsonl");
const NETWORKS: &str = include_str!("../tests/fixtures/networks.jsonl");
const VERSION: &str =
    r#"{"Client":{"Version":"27.1.1","Context":"default"},"Server":{"Version":"27.1.1"}}"#;

/// `events`, `logs` and `stats` stay open like the real ones. Each call is one line of `calls`
/// with its arguments between `|`, written at once so that simultaneous calls don't mix.
const SCRIPT: &str = r#"#!/bin/sh
here="DIRECTORY"
call=""
for argument in "$@"; do call="$call$argument|"; done
printf '%s\n' "$call" >> "$here/calls"
while [ "$1" = "--host" ] || [ "$1" = "--context" ]; do shift 2; done
if [ -f "$here/down" ]; then
  echo '{"Client":{"Version":"27.1.1"},"Server":null}'
  echo 'Cannot connect to the Docker daemon at unix:///fake.sock. Is the docker daemon running?' >&2
  exit 1
fi
follow() {
  echo $$ >> "$here/$1.pids"
  touch "$here/$1"
  exec tail -n +1 -f "$here/$1"
}
if [ "$1" != "events" ] && [ -f "$here/fail" ] && [ "$1 $2" = "$(cat "$here/fail")" ]; then
  echo 'Error response from daemon: it did not work' >&2
  exit 1
fi
case "$1 $2" in
  "version "*) cat "$here/version" ;;
  "ps "*) cat "$here/ps" ;;
  "image ls") cat "$here/images" ;;
  "volume ls") cat "$here/volumes" ;;
  "network ls") cat "$here/networks" ;;
  "events "*) follow events ;;
  "logs "*) follow logs ;;
  "stats "*) follow stats ;;
  "inspect "*) cat "$here/inspect" ;;
  "image history") cat "$here/history" ;;
  "top "*) cat "$here/top" ;;
esac
"#;

impl FakeDocker {
    pub fn new() -> Self {
        let docker = Self {
            directory: tempfile::tempdir().expect("a temporary folder"),
        };
        docker.write("version", VERSION);
        docker.write("ps", CONTAINERS);
        docker.write("images", IMAGES);
        docker.write("volumes", VOLUMES);
        docker.write("networks", NETWORKS);
        docker.write("inspect", "[{}]");
        docker.write("history", "");
        docker.write("top", "PID CMD\n1 postgres\n");
        docker.write("calls", "");
        let script = SCRIPT.replace("DIRECTORY", &docker.path().to_string_lossy());
        docker.write("docker", &script);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(docker.executable(), std::fs::Permissions::from_mode(0o755))
                .expect("the script can be made executable");
        }
        docker
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    pub fn executable(&self) -> PathBuf {
        self.path().join("docker")
    }

    pub fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path().join(name), text).expect("the file can be written");
    }

    /// Adds a line to a stream that is being followed.
    pub fn append(&self, name: &str, line: &str) {
        use std::io::Write as _;
        // `tail` follows the file, so it must stay the same one.
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path().join(name))
            .expect("the file can be opened");
        writeln!(file, "{line}").expect("the file can be written");
    }

    pub fn set_running(&self, is_running: bool) {
        let marker = self.path().join("down");
        if is_running {
            std::fs::remove_file(marker).expect("the daemon was stopped");
        } else {
            std::fs::write(marker, "").expect("the file can be written");
        }
    }

    /// The arguments of every call so far, separated by spaces.
    pub fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|call| call.trim_end_matches('|').replace('|', " "))
            .collect()
    }

    pub fn count_calls(&self, prefix: &str) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.starts_with(prefix))
            .count()
    }

    /// Calls that would change something on a real daemon.
    pub fn changes(&self) -> Vec<String> {
        let reads = [
            "version",
            "ps",
            "image ls",
            "volume ls",
            "network ls",
            "events",
            "logs",
            "stats",
            "inspect",
            "image history",
            "top",
        ];
        self.calls()
            .into_iter()
            .filter(|call| !reads.iter().any(|read| call.starts_with(read)))
            .collect()
    }

    /// The process ids of the followers of a stream that still run.
    pub fn followers(&self, name: &str) -> Vec<i32> {
        std::fs::read_to_string(self.path().join(format!("{name}.pids")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .filter(|pid| process_alive(*pid))
            .collect()
    }
}

impl Default for FakeDocker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(unix)]
pub fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(not(unix))]
pub fn process_alive(_: i32) -> bool {
    false
}

/// Runs the executor and the real child processes until `condition` holds.
#[track_caller]
pub fn wait_until(
    cx: &mut TestAppContext,
    what: &str,
    mut condition: impl FnMut(&mut TestAppContext) -> bool,
) {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        cx.executor().advance_clock(Duration::from_millis(10));
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn resolve<T: Send + 'static>(cx: &mut TestAppContext, task: Task<T>) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    let _task = cx.executor().spawn(async move {
        sender.send(task.await).ok();
    });
    let mut result = None;
    wait_until(cx, "a task", |_| {
        result = receiver.try_recv().ok();
        result.is_some()
    });
    result.expect("the task ended")
}

pub fn container(name: &str, state: &str, compose: Option<(&str, &str)>) -> DockerContainer {
    DockerContainer {
        id: format!("{name}-id"),
        name: name.to_owned(),
        image: "img".to_owned(),
        command: String::new(),
        state: state.to_owned(),
        status: if state == "running" {
            "Up 1 hour".to_owned()
        } else {
            "Exited (0)".to_owned()
        },
        ports: String::new(),
        created_at: String::new(),
        compose_project: compose.map(|(project, _)| project.to_owned()),
        compose_service: compose.map(|(_, service)| service.to_owned()),
        compose_working_dir: None,
        compose_files: Vec::new(),
        mounts: Vec::new(),
        networks: Vec::new(),
        labels: Default::default(),
    }
}

pub fn image(id: &str, repository: &str, tag: &str) -> DockerImage {
    DockerImage {
        id: id.to_owned(),
        repository: repository.to_owned(),
        tag: tag.to_owned(),
        size: "1MB".to_owned(),
        created_since: "now".to_owned(),
    }
}

pub fn volume(name: &str, compose_project: Option<&str>) -> DockerVolume {
    DockerVolume {
        name: name.to_owned(),
        driver: "local".to_owned(),
        mountpoint: String::new(),
        compose_project: compose_project.map(str::to_owned),
        scope: "local".to_owned(),
        labels: Default::default(),
    }
}

pub fn network(id: &str, name: &str) -> DockerNetwork {
    DockerNetwork {
        id: id.to_owned(),
        name: name.to_owned(),
        driver: "bridge".to_owned(),
        scope: "local".to_owned(),
        compose_project: None,
        created_at: String::new(),
        ipv6: false,
        internal: false,
        labels: Default::default(),
    }
}
