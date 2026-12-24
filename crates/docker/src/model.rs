//! Types and parsers for the docker CLI's `--format '{{json .}}'` output
//! (one JSON object per line).

use serde::Deserialize;
use std::collections::BTreeMap;

/// Whether docker can be used, and why not.
#[derive(Clone, Debug, PartialEq)]
pub enum DockerAvailability {
    Ready {
        client_version: String,
        server_version: String,
        /// Active docker context (`default`, `orbstack`, `desktop-linux`…).
        context: Option<String>,
    },
    /// No `docker` executable was found.
    NotInstalled,
    /// The CLI is there but cannot reach a daemon (not started, wrong context…).
    DaemonDown {
        message: String,
        context: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerContainer {
    pub id: String,
    pub name: String,
    pub image: String,
    pub command: String,
    /// `running`, `exited`, `paused`, `created`, `restarting`, `removing`, `dead`.
    pub state: String,
    /// Human status, e.g. `Up 2 hours (healthy)`.
    pub status: String,
    pub ports: String,
    pub created_at: String,
    /// `com.docker.compose.project` label.
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
    /// `com.docker.compose.project.working_dir` label.
    pub compose_working_dir: Option<String>,
    /// `com.docker.compose.project.config_files` label (comma-separated in docker).
    pub compose_files: Vec<String>,
    /// Mounted volume names or host paths reported by `docker ps` (`Mounts`).
    pub mounts: Vec<String>,
    /// Connected network names reported by `docker ps` (`Networks`).
    pub networks: Vec<String>,
    /// User and tool labels assigned to the container.
    pub labels: BTreeMap<String, String>,
}

impl DockerContainer {
    pub fn running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "restarting" | "paused")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerImage {
    pub id: String,
    /// `<none>` for dangling images.
    pub repository: String,
    pub tag: String,
    pub size: String,
    pub created_since: String,
}

impl DockerImage {
    /// `repo:tag`, or the id for untagged images.
    pub fn reference(&self) -> String {
        if self.repository == "<none>" || self.repository.is_empty() {
            short_id(&self.id).to_owned()
        } else if self.tag == "<none>" || self.tag.is_empty() {
            self.repository.clone()
        } else {
            format!("{}:{}", self.repository, self.tag)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerVolume {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub compose_project: Option<String>,
    pub scope: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockerNetwork {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
    pub compose_project: Option<String>,
    pub created_at: String,
    pub ipv6: bool,
    pub internal: bool,
    pub labels: BTreeMap<String, String>,
}

/// One layer in `docker image history --no-trunc --format '{{json .}}'`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DockerImageLayer {
    pub id: String,
    pub created_by: String,
    pub size: String,
    pub created_since: String,
    pub created_at: String,
    pub comment: String,
}

/// Process table returned by `docker top <container>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DockerProcessList {
    pub titles: Vec<String>,
    pub processes: Vec<Vec<String>>,
}

/// One time-series resource sample for a running container (`docker stats`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockerContainerStatsSample {
    /// Sample timestamp as Unix epoch milliseconds.
    pub timestamp_ms: u64,
    /// CPU utilization percentage (may exceed 100.0 on multi-core containers).
    pub cpu_percent: f64,
    /// Working memory usage in bytes (excluding reclaimable page cache, matching `docker stats`).
    pub mem_used_bytes: u64,
    /// Effective memory limit in bytes (container cgroup limit or Docker VM memory).
    pub mem_limit_bytes: u64,
    /// Memory usage percentage (`0.0..=100.0`).
    pub mem_percent: f64,
    /// Cumulative network bytes received across all interfaces.
    pub net_rx_bytes: u64,
    /// Cumulative network bytes transmitted across all interfaces.
    pub net_tx_bytes: u64,
    /// Cumulative block device bytes read.
    pub disk_read_bytes: u64,
    /// Cumulative block device bytes written.
    pub disk_write_bytes: u64,
    /// Current PID count inside the container.
    pub pids: u64,
}

/// Effective cgroup resource limits on a Docker container (`HostConfig`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockerContainerLimits {
    /// CPU core limit (`NanoCpus / 1e9`, else `CpuQuota / CpuPeriod`), `None` if unlimited.
    pub cpus: Option<f64>,
    /// Memory limit in bytes (`HostConfig.Memory`), `None` if unlimited (`0`).
    pub memory_bytes: Option<u64>,
    /// Memory + swap limit in bytes (`HostConfig.MemorySwap`): positive for a total cap,
    /// `-1` for unlimited swap, or `None` when unset (`0`).
    pub memory_swap_bytes: Option<i64>,
}

/// Exit / OOM state of a Docker container (`State`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DockerContainerOomState {
    /// A stopped container whose `State.OOMKilled` flag is set.
    pub oom_killed: bool,
    /// Raw `State.OOMKilled` flag reported by Docker.
    pub oom_killed_flag: bool,
    pub exit_code: Option<i64>,
    pub running: bool,
    pub status: String,
    pub finished_at: Option<String>,
}

/// Limits, OOM state and labels extracted from `docker inspect <container>`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockerContainerResourceInspect {
    pub limits: DockerContainerLimits,
    pub oom: DockerContainerOomState,
    pub labels: BTreeMap<String, String>,
}

/// One relevant `docker events` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct DockerEvent {
    /// `container`, `image`, `volume`, `network`.
    pub object: String,
    pub action: String,
    pub id: String,
    pub name: Option<String>,
}

/// The first 12 hex digits of an id (`sha256:` prefix dropped), as docker prints them.
pub fn short_id(id: &str) -> &str {
    let id = id.strip_prefix("sha256:").unwrap_or(id);
    id.get(..12).unwrap_or(id)
}

/// Parses docker's `Labels` column (`a=b,c=d`). Values may themselves contain
/// commas (compose's `config_files`), so a segment without `=` continues the
/// previous value.
pub fn parse_labels(raw: &str) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut last: Option<String> = None;
    for seg in raw.split(',') {
        match seg.split_once('=') {
            Some((k, v)) if !k.is_empty() && !k.contains(['/', ' ']) => {
                out.insert(k.to_owned(), v.to_owned());
                last = Some(k.to_owned());
            }
            _ => {
                if let Some(v) = last.as_ref().and_then(|k| out.get_mut(k)) {
                    v.push(',');
                    v.push_str(seg);
                }
            }
        }
    }
    out
}

const COMPOSE_PROJECT: &str = "com.docker.compose.project";
const COMPOSE_SERVICE: &str = "com.docker.compose.service";
const COMPOSE_DIR: &str = "com.docker.compose.project.working_dir";
const COMPOSE_FILES: &str = "com.docker.compose.project.config_files";

fn lines<T: for<'de> Deserialize<'de>>(text: &str) -> impl Iterator<Item = T> + '_ {
    text.lines()
        .filter(|l| l.trim_start().starts_with('{'))
        .filter_map(|l| match serde_json::from_str::<T>(l) {
            Ok(v) => Some(v),
            Err(e) => {
                log::debug!("skipping unparsable docker line: {e}");
                None
            }
        })
}

/// The `docker ps --format` template: only the fields [`RawContainer`] reads. `{{json .}}`
/// would also include `Size`, which makes the daemon compute every container's writable
/// layer and can take tens of seconds.
pub const PS_FORMAT: &str = concat!(
    r#"{"ID":{{json .ID}},"Names":{{json .Names}},"Image":{{json .Image}},"#,
    r#""Command":{{json .Command}},"State":{{json .State}},"Status":{{json .Status}},"#,
    r#""Ports":{{json .Ports}},"CreatedAt":{{json .CreatedAt}},"Labels":{{json .Labels}},"#,
    r#""Mounts":{{json .Mounts}},"Networks":{{json .Networks}}}"#,
);

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawContainer {
    #[serde(rename = "ID")]
    id: String,
    names: String,
    image: String,
    command: String,
    state: String,
    status: String,
    ports: String,
    created_at: String,
    labels: String,
    mounts: String,
    networks: String,
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `docker ps -a --no-trunc --format` [`PS_FORMAT`] (or `'{{json .}}'`).
pub fn parse_containers(text: &str) -> Vec<DockerContainer> {
    let mut out: Vec<DockerContainer> = lines::<RawContainer>(text)
        .map(|r| {
            let all_labels = parse_labels(&r.labels);
            let files = all_labels
                .get(COMPOSE_FILES)
                .map(|f| split_csv(f))
                .unwrap_or_default();
            // Older docker versions derive `State` from nothing: fall back on the status text.
            let state = if r.state.is_empty() {
                if r.status.starts_with("Up") {
                    "running".into()
                } else {
                    "exited".into()
                }
            } else {
                r.state.to_ascii_lowercase()
            };
            DockerContainer {
                name: r
                    .names
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim_start_matches('/')
                    .to_owned(),
                id: r.id,
                image: r.image,
                command: r.command.trim_matches('"').to_owned(),
                state,
                status: r.status,
                ports: r.ports,
                created_at: r.created_at,
                compose_project: all_labels
                    .get(COMPOSE_PROJECT)
                    .filter(|s| !s.is_empty())
                    .cloned(),
                compose_service: all_labels
                    .get(COMPOSE_SERVICE)
                    .filter(|s| !s.is_empty())
                    .cloned(),
                compose_working_dir: all_labels
                    .get(COMPOSE_DIR)
                    .filter(|s| !s.is_empty())
                    .cloned(),
                compose_files: files,
                mounts: split_csv(&r.mounts),
                networks: split_csv(&r.networks),
                labels: all_labels,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawImage {
    #[serde(rename = "ID")]
    id: String,
    repository: String,
    tag: String,
    size: String,
    created_since: String,
}

/// `docker image ls --no-trunc --format '{{json .}}'`.
pub fn parse_images(text: &str) -> Vec<DockerImage> {
    let mut out: Vec<DockerImage> = lines::<RawImage>(text)
        .map(|r| DockerImage {
            id: r.id,
            repository: r.repository,
            tag: r.tag,
            size: r.size,
            created_since: r.created_since,
        })
        .collect();
    // Tagged images by name, dangling ones last.
    out.sort_by(|a, b| {
        (a.repository == "<none>", &a.repository, &a.tag).cmp(&(
            b.repository == "<none>",
            &b.repository,
            &b.tag,
        ))
    });
    out
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawVolume {
    name: String,
    driver: String,
    mountpoint: String,
    scope: String,
    labels: String,
}

/// `docker volume ls --format '{{json .}}'`.
pub fn parse_volumes(text: &str) -> Vec<DockerVolume> {
    let mut out: Vec<DockerVolume> = lines::<RawVolume>(text)
        .map(|r| {
            let labels = parse_labels(&r.labels);
            DockerVolume {
                compose_project: labels
                    .get(COMPOSE_PROJECT)
                    .filter(|s| !s.is_empty())
                    .cloned(),
                name: r.name,
                driver: r.driver,
                mountpoint: r.mountpoint,
                scope: r.scope,
                labels,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawNetwork {
    #[serde(rename = "ID")]
    id: String,
    name: String,
    driver: String,
    scope: String,
    created_at: String,
    #[serde(rename = "IPv6")]
    ipv6: String,
    internal: String,
    labels: String,
}

/// `docker network ls --no-trunc --format '{{json .}}'`.
pub fn parse_networks(text: &str) -> Vec<DockerNetwork> {
    let mut out: Vec<DockerNetwork> = lines::<RawNetwork>(text)
        .map(|r| {
            let labels = parse_labels(&r.labels);
            DockerNetwork {
                compose_project: labels
                    .get(COMPOSE_PROJECT)
                    .filter(|s| !s.is_empty())
                    .cloned(),
                id: r.id,
                name: r.name,
                driver: r.driver,
                scope: r.scope,
                created_at: r.created_at,
                ipv6: r.ipv6.eq_ignore_ascii_case("true"),
                internal: r.internal.eq_ignore_ascii_case("true"),
                labels,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawImageLayer {
    #[serde(rename = "ID")]
    id: String,
    created_by: String,
    size: String,
    created_since: String,
    created_at: String,
    comment: String,
}

/// `docker image history --no-trunc --format '{{json .}}'`.
pub fn parse_image_history(text: &str) -> Vec<DockerImageLayer> {
    lines::<RawImageLayer>(text)
        .map(|r| DockerImageLayer {
            id: r.id,
            created_by: r.created_by,
            size: r.size,
            created_since: r.created_since,
            created_at: r.created_at,
            comment: r.comment,
        })
        .collect()
}

/// `docker top <container>` tabular output.
pub fn parse_container_top(text: &str) -> DockerProcessList {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return DockerProcessList::default();
    };
    let titles: Vec<String> = header.split_whitespace().map(str::to_owned).collect();
    if titles.is_empty() {
        return DockerProcessList::default();
    }
    let cols = titles.len();
    let processes = lines
        .map(|line| {
            let mut row = Vec::with_capacity(cols);
            let mut rest = line.trim_start();
            for _ in 0..cols.saturating_sub(1) {
                match rest.split_once(char::is_whitespace) {
                    Some((field, tail)) => {
                        row.push(field.to_owned());
                        rest = tail.trim_start();
                    }
                    None => break,
                }
            }
            if !rest.is_empty() || row.len() < cols {
                row.push(rest.to_owned());
            }
            row
        })
        .collect();
    DockerProcessList { titles, processes }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawStats {
    #[serde(rename = "CPUPerc")]
    cpu_perc: String,
    mem_usage: String,
    mem_perc: String,
    #[serde(rename = "NetIO")]
    net_io: String,
    #[serde(rename = "BlockIO")]
    block_io: String,
    #[serde(rename = "PIDs")]
    pids: String,
}

fn parse_unit_bytes(raw: &str) -> u64 {
    let s = raw.trim();
    if s.is_empty() {
        return 0;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num = match s[..split].trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => v,
        _ => return 0,
    };
    let unit = s[split..].trim();
    let mult: f64 = match unit {
        "" | "B" => 1.0,
        "KiB" | "Ki" => 1024.0,
        "MiB" | "Mi" => 1024.0 * 1024.0,
        "GiB" | "Gi" => 1024.0 * 1024.0 * 1024.0,
        "TiB" | "Ti" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "PiB" | "Pi" => 1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "kB" | "KB" | "K" | "k" => 1000.0,
        "MB" | "M" => 1000.0 * 1000.0,
        "GB" | "G" => 1000.0 * 1000.0 * 1000.0,
        "TB" | "T" => 1000.0 * 1000.0 * 1000.0 * 1000.0,
        "PB" | "P" => 1000.0 * 1000.0 * 1000.0 * 1000.0 * 1000.0,
        _ => 1.0,
    };
    (num * mult).round().max(0.0) as u64
}

fn parse_pair_bytes(raw: &str) -> (u64, u64) {
    let mut parts = raw.split('/');
    let a = parts.next().map(parse_unit_bytes).unwrap_or(0);
    let b = parts.next().map(parse_unit_bytes).unwrap_or(0);
    (a, b)
}

/// Parses one line of `docker stats --no-trunc --format '{{json .}}'` (stripping any
/// leading ANSI screen-clear control codes Docker CLI emits before each JSON object).
pub fn parse_cli_stats_sample(line: &str, timestamp_ms: u64) -> Option<DockerContainerStatsSample> {
    let start = line.find('{')?;
    let end = line.rfind('}')?;
    if end < start {
        return None;
    }
    let raw: RawStats = serde_json::from_str(&line[start..=end]).ok()?;
    let cpu_percent = raw
        .cpu_perc
        .trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let (mem_used_bytes, mem_limit_bytes) = parse_pair_bytes(&raw.mem_usage);
    let mem_percent = raw
        .mem_perc
        .trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or_else(|| {
            if mem_limit_bytes > 0 {
                (mem_used_bytes as f64 / mem_limit_bytes as f64) * 100.0
            } else {
                0.0
            }
        });
    let (net_rx_bytes, net_tx_bytes) = parse_pair_bytes(&raw.net_io);
    let (disk_read_bytes, disk_write_bytes) = parse_pair_bytes(&raw.block_io);
    let pids = raw.pids.trim().parse::<u64>().unwrap_or(0);
    Some(DockerContainerStatsSample {
        timestamp_ms,
        cpu_percent,
        mem_used_bytes,
        mem_limit_bytes,
        mem_percent,
        net_rx_bytes,
        net_tx_bytes,
        disk_read_bytes,
        disk_write_bytes,
        pids,
    })
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawInspect {
    host_config: RawInspectHostConfig,
    state: RawInspectState,
    config: RawInspectConfig,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawInspectHostConfig {
    nano_cpus: i64,
    cpu_quota: i64,
    cpu_period: i64,
    memory: i64,
    memory_swap: i64,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawInspectState {
    status: String,
    running: bool,
    #[serde(rename = "OOMKilled")]
    oom_killed: bool,
    exit_code: Option<i64>,
    finished_at: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawInspectConfig {
    labels: Option<BTreeMap<String, String>>,
}

/// Parses resource limits (`HostConfig`), OOM/exit status (`State`) and labels from `docker inspect` JSON
/// (either a single container object or a 1-element array).
pub fn parse_container_resource_inspect(text: &str) -> Option<DockerContainerResourceInspect> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = match value {
        serde_json::Value::Array(mut items) => items.drain(..).next()?,
        other => other,
    };
    let raw: RawInspect = serde_json::from_value(obj).ok()?;
    let cpus = if raw.host_config.nano_cpus > 0 {
        Some(raw.host_config.nano_cpus as f64 / 1_000_000_000.0)
    } else if raw.host_config.cpu_quota > 0 {
        let period = if raw.host_config.cpu_period > 0 {
            raw.host_config.cpu_period
        } else {
            100_000
        };
        Some(raw.host_config.cpu_quota as f64 / period as f64)
    } else {
        None
    };
    let memory_bytes = (raw.host_config.memory > 0).then_some(raw.host_config.memory as u64);
    let memory_swap_bytes = if raw.host_config.memory_swap > 0 {
        Some(raw.host_config.memory_swap)
    } else if raw.host_config.memory_swap == -1 {
        Some(-1)
    } else {
        None
    };
    let oom_killed_flag = raw.state.oom_killed;
    let oom_killed = !raw.state.running && oom_killed_flag;
    let finished_at = (!raw.state.finished_at.is_empty()
        && !raw.state.finished_at.starts_with("0001-01-01"))
    .then_some(raw.state.finished_at);
    Some(DockerContainerResourceInspect {
        limits: DockerContainerLimits {
            cpus,
            memory_bytes,
            memory_swap_bytes,
        },
        oom: DockerContainerOomState {
            oom_killed,
            oom_killed_flag,
            exit_code: raw.state.exit_code,
            running: raw.state.running,
            status: raw.state.status,
            finished_at,
        },
        labels: raw.config.labels.unwrap_or_default(),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawVersion {
    #[serde(rename = "Client")]
    client: Option<RawVersionPart>,
    #[serde(rename = "Server")]
    server: Option<RawVersionPart>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawVersionPart {
    version: String,
    context: Option<String>,
}

/// Availability from `docker version --format '{{json .}}'` (stdout, stderr, exit status).
/// Without a daemon docker still prints the client half (with `"Server": null`)
/// and explains the problem on stderr.
pub fn parse_version(stdout: &str, stderr: &str, success: bool) -> DockerAvailability {
    let parsed: RawVersion = stdout
        .lines()
        .find(|l| l.trim_start().starts_with('{'))
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or_default();
    let context = parsed
        .client
        .as_ref()
        .and_then(|c| c.context.clone())
        .filter(|c| !c.is_empty());
    match (&parsed.server, success) {
        (Some(server), true) if !server.version.is_empty() => DockerAvailability::Ready {
            client_version: parsed.client.map(|c| c.version).unwrap_or_default(),
            server_version: server.version.clone(),
            context,
        },
        _ => {
            let message = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("Cannot connect to the Docker daemon")
                .to_owned();
            DockerAvailability::DaemonDown { message, context }
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawEvent {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Action")]
    action: String,
    #[serde(rename = "Actor")]
    actor: RawActor,
    /// Old-style field (`docker events` before API 1.22 had only these).
    id: String,
    status: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct RawActor {
    #[serde(rename = "ID")]
    id: String,
    attributes: BTreeMap<String, String>,
}

/// One `docker events --format '{{json .}}'` line, or `None` for events that do
/// not change what the Services view shows (exec sessions, attach, resize…).
pub fn parse_event(line: &str) -> Option<DockerEvent> {
    let raw: RawEvent = serde_json::from_str(line.trim()).ok()?;
    let action = if raw.action.is_empty() {
        raw.status
    } else {
        raw.action
    };
    let object = if raw.kind.is_empty() {
        "container".to_owned()
    } else {
        raw.kind
    };
    if !matches!(
        object.as_str(),
        "container" | "image" | "volume" | "network"
    ) {
        return None;
    }
    let verb = action.split(':').next().unwrap_or_default().trim();
    let noisy = verb.starts_with("exec_")
        || matches!(
            verb,
            "attach"
                | "detach"
                | "resize"
                | "top"
                | "commit"
                | "copy"
                | "archive-path"
                | "extract-to-dir"
                | "export"
        );
    if noisy || verb.is_empty() {
        return None;
    }
    let id = if raw.actor.id.is_empty() {
        raw.id
    } else {
        raw.actor.id
    };
    Some(DockerEvent {
        name: raw.actor.attributes.get("name").cloned(),
        object,
        action: verb.to_owned(),
        id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_keep_commas_inside_values() {
        let l = parse_labels(
            "com.docker.compose.project=demo,com.docker.compose.project.config_files=/a/x.yml,/a/y.yml,k=v",
        );
        assert_eq!(l["com.docker.compose.project"], "demo");
        assert_eq!(
            l["com.docker.compose.project.config_files"],
            "/a/x.yml,/a/y.yml"
        );
        assert_eq!(l["k"], "v");
        assert!(parse_labels("").is_empty());
    }

    #[test]
    fn short_ids() {
        assert_eq!(short_id("sha256:0123456789abcdef"), "0123456789ab");
        assert_eq!(short_id("abc"), "abc");
    }

    #[test]
    fn image_reference() {
        let img = |repo: &str, tag: &str| DockerImage {
            id: "sha256:feedfacecafe0000".into(),
            repository: repo.into(),
            tag: tag.into(),
            size: String::new(),
            created_since: String::new(),
        };
        assert_eq!(img("postgres", "16").reference(), "postgres:16");
        assert_eq!(img("<none>", "<none>").reference(), "feedfacecafe");
        assert_eq!(img("local/app", "<none>").reference(), "local/app");
    }

    #[test]
    fn version_without_daemon() {
        let out = r#"{"Client":{"Version":"24.0.2","Context":"orbstack"},"Server":null}"#;
        let err = "Cannot connect to the Docker daemon at unix:///x.sock. Is the docker daemon running?\n";
        assert_eq!(
            parse_version(out, err, false),
            DockerAvailability::DaemonDown {
                message: "Cannot connect to the Docker daemon at unix:///x.sock. Is the docker daemon running?".into(),
                context: Some("orbstack".into())
            }
        );
        let ok =
            r#"{"Client":{"Version":"27.1.1","Context":"default"},"Server":{"Version":"27.1.1"}}"#;
        assert!(
            matches!(parse_version(ok, "", true), DockerAvailability::Ready { ref server_version, .. } if server_version == "27.1.1")
        );
    }

    #[test]
    fn events_skip_exec_noise() {
        let start = r#"{"status":"start","id":"c1","from":"nginx","Type":"container","Action":"start","Actor":{"ID":"c1","Attributes":{"name":"web"}},"scope":"local","time":1}"#;
        assert_eq!(
            parse_event(start),
            Some(DockerEvent {
                object: "container".into(),
                action: "start".into(),
                id: "c1".into(),
                name: Some("web".into())
            })
        );
        let exec =
            r#"{"Type":"container","Action":"exec_start: sh","Actor":{"ID":"c1","Attributes":{}}}"#;
        assert_eq!(parse_event(exec), None);
        let health = r#"{"Type":"container","Action":"health_status: healthy","Actor":{"ID":"c1","Attributes":{}}}"#;
        assert_eq!(
            parse_event(health).map(|e| e.action),
            Some("health_status".into())
        );
        let daemon = r#"{"Type":"daemon","Action":"reload","Actor":{"ID":"d","Attributes":{}}}"#;
        assert_eq!(parse_event(daemon), None);
        assert_eq!(parse_event("not json"), None);
    }

    #[test]
    fn parses_container_resource_inspect() {
        let inspect_nano = r#"[{
            "HostConfig": { "NanoCpus": 2500000000, "Memory": 4294967296, "MemorySwap": 8589934592 },
            "State": { "Status": "exited", "Running": false, "OOMKilled": true, "ExitCode": 137, "FinishedAt": "2026-12-02T10:00:00Z" },
            "Config": { "Labels": { "devcontainer.local_folder": "/work/app" } }
        }]"#;
        let parsed = parse_container_resource_inspect(inspect_nano).unwrap();
        assert_eq!(parsed.limits.cpus, Some(2.5));
        assert_eq!(parsed.limits.memory_bytes, Some(4 * 1024 * 1024 * 1024));
        assert_eq!(
            parsed.limits.memory_swap_bytes,
            Some(8 * 1024 * 1024 * 1024)
        );
        assert!(parsed.oom.oom_killed);
        assert!(parsed.oom.oom_killed_flag);
        assert_eq!(parsed.oom.exit_code, Some(137));

        // CpuQuota/CpuPeriod fallback. A SIGKILL alone does not identify an OOM exit.
        let inspect_quota = r#"{
            "HostConfig": { "NanoCpus": 0, "CpuQuota": 150000, "CpuPeriod": 100000, "Memory": 0, "MemorySwap": -1 },
            "State": { "Status": "exited", "Running": false, "OOMKilled": false, "ExitCode": 137, "FinishedAt": "0001-01-01T00:00:00Z" },
            "Config": {}
        }"#;
        let parsed_quota = parse_container_resource_inspect(inspect_quota).unwrap();
        assert_eq!(parsed_quota.limits.cpus, Some(1.5));
        assert_eq!(parsed_quota.limits.memory_bytes, None);
        assert_eq!(parsed_quota.limits.memory_swap_bytes, Some(-1));
        assert!(!parsed_quota.oom.oom_killed);
        assert!(!parsed_quota.oom.oom_killed_flag);
        assert_eq!(parsed_quota.oom.finished_at, None);

        let inspect_unset_swap = r#"{
            "HostConfig": { "NanoCpus": 0, "Memory": 0, "MemorySwap": 0 },
            "State": { "Status": "running", "Running": true, "OOMKilled": false },
            "Config": {}
        }"#;
        let parsed_unset = parse_container_resource_inspect(inspect_unset_swap).unwrap();
        assert_eq!(parsed_unset.limits.memory_swap_bytes, None);
    }

    #[test]
    fn parses_cli_stats_stream_lines_with_ansi_screen_clear() {
        let line = "\x1b[2J\x1b[H{\"CPUPerc\":\"12.34%\",\"MemUsage\":\"891.8MiB / 114.3GiB\",\"MemPerc\":\"0.76%\",\"NetIO\":\"281MB / 1.2MB\",\"BlockIO\":\"274MB / 11.4GB\",\"PIDs\":\"17\"}";
        let sample = parse_cli_stats_sample(line, 42_000).unwrap();
        assert_eq!(sample.timestamp_ms, 42_000);
        assert!((sample.cpu_percent - 12.34).abs() < 1e-6);
        assert!(sample.mem_used_bytes > 930_000_000 && sample.mem_used_bytes < 940_000_000);
        assert_eq!(sample.net_rx_bytes, 281_000_000);
        assert_eq!(sample.net_tx_bytes, 1_200_000);
        assert_eq!(sample.disk_read_bytes, 274_000_000);
        assert_eq!(sample.disk_write_bytes, 11_400_000_000);
        assert_eq!(sample.pids, 17);
    }
}
