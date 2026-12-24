//! What can be run from Dockerfiles (`FROM` lines build an image) and Compose files (`services:`
//! starts everything, each service starts itself), found line by line.

use collections::HashSet;
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

/// How much of a YAML file is looked at to tell whether it is a Compose file.
pub const COMPOSE_SCAN_LIMIT: usize = 64 * 1024;
const COMPOSE_SCAN_LINES: usize = 600;

const COMPOSE_TOP_SECTIONS: &[&str] = &[
    "version", "name", "networks", "volumes", "configs", "secrets", "include",
];

const COMPOSE_SERVICE_KEYS: &[&str] = &[
    "image",
    "build",
    "container_name",
    "hostname",
    "domainname",
    "ports",
    "expose",
    "environment",
    "env_file",
    "volumes",
    "volumes_from",
    "networks",
    "network_mode",
    "depends_on",
    "command",
    "entrypoint",
    "restart",
    "pull_policy",
    "healthcheck",
    "deploy",
    "develop",
    "labels",
    "annotations",
    "platform",
    "profiles",
    "user",
    "working_dir",
    "privileged",
    "read_only",
    "stdin_open",
    "tty",
    "init",
    "cap_add",
    "cap_drop",
    "cgroup",
    "cgroup_parent",
    "configs",
    "secrets",
    "cpus",
    "cpu_count",
    "cpu_percent",
    "cpu_shares",
    "cpu_period",
    "cpu_quota",
    "cpuset",
    "devices",
    "dns",
    "dns_opt",
    "dns_search",
    "extends",
    "external_links",
    "extra_hosts",
    "group_add",
    "ipc",
    "isolation",
    "links",
    "logging",
    "mac_address",
    "mem_limit",
    "mem_reservation",
    "oom_kill_disable",
    "oom_score_adj",
    "pid",
    "pids_limit",
    "post_start",
    "pre_stop",
    "runtime",
    "scale",
    "security_opt",
    "shm_size",
    "stop_grace_period",
    "stop_signal",
    "storage_opt",
    "sysctls",
    "tmpfs",
    "ulimits",
    "userns_mode",
    "uts",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

static DOCKERFILE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?:(?:Dockerfile|Containerfile)(?:\.[0-9A-Za-z_.-]+)?|.*\.(?:dockerfile|containerfile))$",
    )
});
static COMPOSE_NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^.*compose.*\.ya?ml$"));
static FROM_LINE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^[ \t]*FROM[ \t]+(?:--[^ \t]+[ \t]+)*[^ \t]+(?:[ \t]+AS[ \t]+([0-9A-Za-z_.-]+))?[ \t]*$",
    )
});
static TOP_KEY: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"^(?:"([^"]+)"|'([^']+)'|([A-Za-z0-9._-]+))[ \t]*:(?:[ \t]|$)"#));
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"^[ \t]*(?:"([^"]+)"|'([^']+)'|([A-Za-z0-9._-]+))[ \t]*:[ \t]*(?:[&*{#].*)?$"#)
});
static PROPERTY: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"^[ \t]*(?:"([^"]+)"|'([^']+)'|([A-Za-z0-9._-]+))[ \t]*:"#));
static SERVICES_KEY: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^services[ \t]*:[ \t]*(?:[&#].*)?$"));

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FileTarget {
    Build {
        stage: Option<String>,
        /// The last stage is the image the file stands for.
        last: bool,
    },
    ComposeAll,
    ComposeService(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerFileKind {
    Dockerfile,
    Compose,
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn is_dockerfile(path: &Path) -> bool {
    DOCKERFILE_NAME.is_match(&file_name(path))
}

pub fn is_yaml_file(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("yml") || extension.eq_ignore_ascii_case("yaml")
    })
}

/// `prefix` is the start of the file, at least [`COMPOSE_SCAN_LIMIT`] bytes of it when it is
/// longer.
pub fn container_file_kind(path: &Path, prefix: &str) -> Option<ContainerFileKind> {
    if is_dockerfile(path) {
        Some(ContainerFileKind::Dockerfile)
    } else if is_yaml_file(path)
        && (COMPOSE_NAME.is_match(&file_name(path)) || is_compose_content(prefix))
    {
        Some(ContainerFileKind::Compose)
    } else {
        None
    }
}

fn is_blank_or_comment(line: &str) -> bool {
    let line = line.trim_start();
    line.is_empty() || line.starts_with('#')
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn key<'a>(pattern: &Regex, line: &'a str) -> Option<&'a str> {
    let captures = pattern.captures(line)?;
    (1..=3)
        .find_map(|group| captures.get(group))
        .map(|group| group.as_str())
}

fn is_service_name(name: &str) -> bool {
    !name.starts_with("x-")
        && !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_.-".contains(character))
}

/// Whether the start of a YAML file looks like a Compose file.
pub fn is_compose_content(text: &str) -> bool {
    let text = &text[..text.floor_char_boundary(COMPOSE_SCAN_LIMIT)];
    let lines: Vec<&str> = text.lines().take(COMPOSE_SCAN_LINES).collect();
    let mut top_keys = HashSet::default();
    let mut services_line = None;
    for (index, line) in lines.iter().enumerate() {
        if is_blank_or_comment(line) {
            continue;
        }
        if let Some(name) = key(&TOP_KEY, line) {
            top_keys.insert(name);
            if name == "services" && services_line.is_none() {
                services_line = Some(index);
            }
        } else if indent(line) == 0 && *line != "---" && *line != "..." {
            return false;
        }
    }
    let Some(services_line) = services_line else {
        return false;
    };
    if top_keys.iter().any(|name| {
        *name != "services" && !COMPOSE_TOP_SECTIONS.contains(name) && !name.starts_with("x-")
    }) {
        return false;
    }
    let mut service_indent = None;
    let mut property_indent = None;
    let mut in_service = false;
    for line in lines.iter().skip(services_line + 1) {
        if is_blank_or_comment(line) {
            continue;
        }
        let lead = indent(line);
        if lead == 0 {
            break;
        }
        let service_indent = *service_indent.get_or_insert(lead);
        if lead == service_indent {
            property_indent = None;
            in_service = key(&KEY, line).is_some_and(is_service_name);
        } else if in_service
            && lead > service_indent
            && lead == *property_indent.get_or_insert(lead)
            && key(&PROPERTY, line)
                .is_some_and(|name| COMPOSE_SERVICE_KEYS.contains(&name) || name.starts_with("x-"))
        {
            return true;
        }
    }
    false
}

/// Every `FROM` line, with its line number starting at 0.
pub fn dockerfile_targets(text: &str) -> Vec<(u32, FileTarget)> {
    let mut stages: Vec<(u32, Option<String>)> = (0u32..)
        .zip(text.lines())
        .filter_map(|(line, text)| {
            let captures = FROM_LINE.captures(text)?;
            Some((line, captures.get(1).map(|stage| stage.as_str().to_owned())))
        })
        .collect();
    let last = stages.pop();
    let target = |(line, stage), last| (line, FileTarget::Build { stage, last });
    stages
        .into_iter()
        .map(|stage| target(stage, false))
        .chain(last.map(|stage| target(stage, true)))
        .collect()
}

/// The top-level `services:` key and each service directly below it.
pub fn compose_targets(text: &str) -> Vec<(u32, FileTarget)> {
    let mut lines = (0u32..).zip(text.lines());
    let mut targets = Vec::new();
    let Some((start, _)) = lines.find(|(_, line)| SERVICES_KEY.is_match(line)) else {
        return targets;
    };
    targets.push((start, FileTarget::ComposeAll));
    let mut service_indent = None;
    for (index, line) in lines {
        if is_blank_or_comment(line) {
            continue;
        }
        let lead = indent(line);
        if lead == 0 {
            break;
        }
        if lead != *service_indent.get_or_insert(lead) {
            continue;
        }
        if let Some(service) = key(&KEY, line).filter(|name| is_service_name(name)) {
            targets.push((index, FileTarget::ComposeService(service.to_owned())));
        }
    }
    targets
}

pub fn file_targets(path: &Path, text: &str) -> Vec<(u32, FileTarget)> {
    match container_file_kind(path, text) {
        Some(ContainerFileKind::Dockerfile) => dockerfile_targets(text),
        Some(ContainerFileKind::Compose) => compose_targets(text),
        None => Vec::new(),
    }
}

/// Image names allow fewer characters than folder names: `My App` becomes `my-app`.
fn image_name(folder: &str) -> String {
    let mut name = String::new();
    for character in folder.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() || "._-".contains(character) {
            name.push(character);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    name.trim_matches(['-', '.', '_']).to_owned()
}

/// The image name for a Dockerfile, from its folder.
pub fn image_tag(dockerfile: &Path) -> String {
    let folder = dockerfile.parent().map(file_name).unwrap_or_default();
    let name = image_name(&folder);
    let name = if name.is_empty() { "image" } else { &name };
    format!("{name}:latest")
}

/// The container name for an image: `registry/team/my-app:latest` becomes `my-app`.
pub fn container_name(image: &str) -> String {
    let image = image.split('@').next().unwrap_or_default();
    let last = image.rsplit('/').next().unwrap_or_default();
    let name = image_name(last.split(':').next().unwrap_or_default());
    if name.is_empty() {
        "container".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(line: u32, name: &str) -> (u32, FileTarget) {
        (line, FileTarget::ComposeService(name.into()))
    }

    fn is_compose_file(path: &str, text: &str) -> bool {
        container_file_kind(Path::new(path), text) == Some(ContainerFileKind::Compose)
    }

    #[test]
    fn file_names() {
        for name in [
            "/p/Dockerfile",
            "/p/Dockerfile.dev",
            "/p/api.dockerfile",
            "/p/Containerfile",
        ] {
            assert!(is_dockerfile(Path::new(name)), "{name}");
        }
        assert!(!is_dockerfile(Path::new("/p/Dockerfiles.md")));
        for name in [
            "docker-compose.yml",
            "compose.override.yaml",
            "composeprod.yml",
            "mycompose.yaml",
            "team compose-dev.yml",
        ] {
            assert!(is_compose_file(name, ""), "{name}");
        }
        assert!(!is_compose_file("/p/values.yaml", ""));
    }

    #[test]
    fn compose_services_directly_under_services() {
        let text = "name: shop\nservices:\n  # the database\n  db:\n    image: postgres:16\n    environment:\n      POSTGRES_PASSWORD: x\n  \"api\":\n    build: .\n    depends_on:\n      - db\nvolumes:\n  pgdata:";
        assert_eq!(
            compose_targets(text),
            [
                (1, FileTarget::ComposeAll),
                service(3, "db"),
                service(7, "api")
            ]
        );
        assert!(compose_targets("version: '3'\n").is_empty());
    }

    #[test]
    fn every_stage_of_a_dockerfile() {
        let text = "FROM node:22 AS build\r\nRUN npm ci\r\nFROM --platform=linux/amd64 nginx:1.27\r\nCOPY --from=build /app /usr/share/nginx/html\r\n";
        assert_eq!(
            file_targets(Path::new("/p/Dockerfile"), text),
            [
                (
                    0,
                    FileTarget::Build {
                        stage: Some("build".into()),
                        last: false
                    }
                ),
                (
                    2,
                    FileTarget::Build {
                        stage: None,
                        last: true
                    }
                )
            ]
        );
        assert!(file_targets(Path::new("/p/README.md"), text).is_empty());
    }

    #[test]
    fn names_from_folders_and_images() {
        assert_eq!(
            image_tag(Path::new("/work/My App/Dockerfile")),
            "my-app:latest"
        );
        assert_eq!(image_tag(Path::new("/Dockerfile")), "image:latest");
        assert_eq!(container_name("my-app:latest"), "my-app");
        assert_eq!(container_name("ghcr.io:443/org/api@sha256:1"), "api");
    }

    #[test]
    fn compose_content() {
        let text = "version: '3'\n\nnetworks:\n  playground:\n    driver: bridge\n\nservices:\n  starrocks:\n    container_name: starrocks\n    po\n    image: starrocks:3.3.10\n  minio:\n    image: minio/minio:latest\n";
        assert!(is_compose_file("/p/stack.yml", text));
        assert!(is_compose_content(
            "services:\n  _worker:\n    image: busybox\n"
        ));
    }

    #[test]
    fn other_yaml_is_not_compose() {
        for content in [
            "apiVersion: v1\nkind: Service\nservices:\n  web:\n    image: nginx\n",
            "openapi: 3.0.0\nservices:\n  web:\n    image: nginx\n",
            "on: push\njobs:\n  build:\n    services:\n      db:\n        image: postgres\n",
            "- hosts: all\n  tasks:\n    - name: Start services\n      services:\n        web:\n          image: nginx\n",
            "name: shop\nreplicaCount: 1\nservices:\n  web:\n    image: nginx\n",
            "site_name: Docs\nservices:\n  search:\n    image: example\n",
            "name: catalog\nservices:\n  web:\n    url: https://example.test\n",
            "example: |\n  services:\n    web:\n      image: nginx\n",
        ] {
            assert!(!is_compose_content(content), "{content}");
            assert!(file_targets(Path::new("/p/stack.yaml"), content).is_empty());
        }
    }

    #[test]
    fn content_scanning_is_bounded() {
        let services = "services:\n  web:\n    image: nginx\n";
        assert!(!is_compose_content(&format!(
            "#{}\n{services}",
            " ".repeat(70_000)
        )));
        assert!(!is_compose_content(&format!(
            "{}{services}",
            "# comment\n".repeat(600)
        )));
    }

    #[test]
    fn extension_and_merge_keys_are_not_services() {
        assert_eq!(
            compose_targets(
                "services:\n  x-defaults:\n    image: nginx\n  <<: *services\n  web:\n    image: nginx\n"
            ),
            [(0, FileTarget::ComposeAll), service(4, "web")]
        );
    }

    #[test]
    fn services_using_aliases_and_inline_mappings() {
        assert_eq!(
            compose_targets("services:\n  api: *defaults\n  db: {image: postgres}\n"),
            [
                (0, FileTarget::ComposeAll),
                service(1, "api"),
                service(2, "db")
            ]
        );
    }
}
