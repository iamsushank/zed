use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use run_configurations::RunConfigurationType;

/// Per-type saved display order of configuration IDs.
pub type ServiceOrder = BTreeMap<RunConfigurationType, Vec<String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceStatus {
    NotStarted,
    Running,
    Finished,
    Failed { exit_code: Option<i32> },
    Stopped,
}

impl ServiceStatus {
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn is_dim(self) -> bool {
        !self.is_live()
    }

    pub fn label(self) -> String {
        match self {
            Self::NotStarted => "Not started".to_string(),
            Self::Running => "Running".to_string(),
            Self::Finished => "Finished".to_string(),
            Self::Failed {
                exit_code: Some(code),
            } => format!("Failed (exit {code})"),
            Self::Failed { exit_code: None } => "Failed".to_string(),
            Self::Stopped => "Stopped".to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionKind {
    Terminal { terminal_id: u64 },
    Debug { session_id: u64 },
    TestRun { run_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfig {
    pub id: String,
    pub name: String,
    pub config_type: RunConfigurationType,
    pub command: Option<String>,
    pub debuggable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceSession {
    pub id: String,
    pub config_id: String,
    pub config_name: String,
    pub config_type: RunConfigurationType,
    pub label: String,
    pub kind: SessionKind,
    pub status: ServiceStatus,
    pub started_at_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfigNode {
    pub config: ServiceConfig,
    pub deleted: bool,
    pub status: ServiceStatus,
    pub sessions: Vec<ServiceSession>,
}

impl ServiceConfigNode {
    pub fn is_running(&self) -> bool {
        self.sessions.iter().any(|session| session.status.is_live())
    }

    pub fn latest_session(&self) -> Option<&ServiceSession> {
        self.sessions.first()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceTypeGroup {
    pub config_type: RunConfigurationType,
    pub label: &'static str,
    pub running_count: usize,
    pub configs: Vec<ServiceConfigNode>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceTree {
    pub groups: Vec<ServiceTypeGroup>,
    pub flat_configs: Vec<ServiceConfigNode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ServiceNodeKey {
    Type(RunConfigurationType),
    Config { id: String },
    Session { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleServiceRow {
    pub key: ServiceNodeKey,
    pub indent: usize,
    pub expanded: Option<bool>,
}

impl ServiceTree {
    pub fn is_empty(&self) -> bool {
        self.flat_configs.is_empty()
    }

    pub fn running_count(&self) -> usize {
        self.flat_configs
            .iter()
            .filter(|node| node.is_running())
            .count()
    }

    pub fn find_config(&self, config_id: &str) -> Option<&ServiceConfigNode> {
        self.flat_configs
            .iter()
            .find(|node| node.config.id == config_id)
    }

    pub fn find_session(&self, session_id: &str) -> Option<(&ServiceConfigNode, &ServiceSession)> {
        for node in &self.flat_configs {
            if let Some(session) = node.sessions.iter().find(|session| session.id == session_id) {
                return Some((node, session));
            }
        }
        None
    }

    pub fn all_type_keys(&self) -> Vec<RunConfigurationType> {
        self.groups.iter().map(|group| group.config_type).collect()
    }

    pub fn all_config_keys_with_sessions(&self) -> Vec<String> {
        self.flat_configs
            .iter()
            .filter(|node| !node.sessions.is_empty())
            .map(|node| node.config.id.clone())
            .collect()
    }

    pub fn visible_rows(
        &self,
        group_by_type: bool,
        collapsed_types: &HashSet<RunConfigurationType>,
        collapsed_configs: &HashSet<String>,
    ) -> Vec<VisibleServiceRow> {
        let mut rows = Vec::new();
        if group_by_type {
            for group in &self.groups {
                let is_expanded = !collapsed_types.contains(&group.config_type);
                rows.push(VisibleServiceRow {
                    key: ServiceNodeKey::Type(group.config_type),
                    indent: 0,
                    expanded: Some(is_expanded),
                });
                if is_expanded {
                    for node in &group.configs {
                        push_config_rows(node, 1, collapsed_configs, &mut rows);
                    }
                }
            }
        } else {
            for node in &self.flat_configs {
                push_config_rows(node, 0, collapsed_configs, &mut rows);
            }
        }
        rows
    }
}

fn push_config_rows(
    node: &ServiceConfigNode,
    indent: usize,
    collapsed_configs: &HashSet<String>,
    rows: &mut Vec<VisibleServiceRow>,
) {
    let has_sessions = !node.sessions.is_empty();
    let is_expanded = has_sessions && !collapsed_configs.contains(&node.config.id);
    rows.push(VisibleServiceRow {
        key: ServiceNodeKey::Config {
            id: node.config.id.clone(),
        },
        indent,
        expanded: has_sessions.then_some(is_expanded),
    });
    if is_expanded {
        for session in &node.sessions {
            rows.push(VisibleServiceRow {
                key: ServiceNodeKey::Session {
                    id: session.id.clone(),
                },
                indent: indent + 1,
                expanded: None,
            });
        }
    }
}

/// Orders entries according to a saved ID list. Entries missing from `saved`
/// follow the ranked entries in their original relative order.
pub fn order_services<T>(
    mut entries: Vec<T>,
    saved: &[String],
    id: impl Fn(&T) -> &str,
) -> Vec<T> {
    let mut rank: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, saved_id) in saved.iter().enumerate() {
        rank.entry(saved_id.as_str()).or_insert(index);
    }
    let fallback = saved.len();
    entries.sort_by_key(|entry| rank.get(id(entry)).copied().unwrap_or(fallback));
    entries
}

/// Moves `source` before or after `target` inside the saved order, mirroring
/// OpenIDEA's `moveServiceOrder`.
pub fn move_service_order(
    saved: &[String],
    ids: &[String],
    source: &str,
    target: &str,
    after: bool,
) -> Vec<String> {
    if source == target
        || !ids.iter().any(|id| id == source)
        || !ids.iter().any(|id| id == target)
    {
        return saved.to_vec();
    }

    let mut order: Vec<String> = Vec::with_capacity(saved.len() + ids.len());
    let mut seen: HashSet<&str> = HashSet::new();
    for id in saved.iter().chain(ids.iter()) {
        if id != source && seen.insert(id.as_str()) {
            order.push(id.clone());
        }
    }

    if let Some(target_index) = order.iter().position(|id| id == target) {
        let insert_at = target_index + usize::from(after);
        order.insert(insert_at, source.to_string());
    }
    order
}

/// Orders sessions with live sessions first, newest start sequence next,
/// debug sessions before non-debug sessions on ties, and ID ascending last.
fn compare_sessions(left: &ServiceSession, right: &ServiceSession) -> Ordering {
    right
        .status
        .is_live()
        .cmp(&left.status.is_live())
        .then_with(|| right.started_at_seq.cmp(&left.started_at_seq))
        .then_with(|| {
            let left_debug = matches!(left.kind, SessionKind::Debug { .. });
            let right_debug = matches!(right.kind, SessionKind::Debug { .. });
            right_debug.cmp(&left_debug)
        })
        .then_with(|| left.id.cmp(&right.id))
}

fn aggregate_status(sessions: &[ServiceSession]) -> ServiceStatus {
    sessions
        .first()
        .map_or(ServiceStatus::NotStarted, |session| session.status)
}

/// Builds the Services tree from configured entries, active/retained sessions,
/// and per-type display order. Sessions whose configuration was deleted are
/// kept under a synthetic config node marked `deleted: true`.
pub fn build_tree(
    configs: &[ServiceConfig],
    sessions: &[ServiceSession],
    order: &ServiceOrder,
) -> ServiceTree {
    let mut sessions_by_config: BTreeMap<&str, Vec<ServiceSession>> = BTreeMap::new();
    for session in sessions {
        sessions_by_config
            .entry(session.config_id.as_str())
            .or_default()
            .push(session.clone());
    }
    for config_sessions in sessions_by_config.values_mut() {
        config_sessions.sort_by(compare_sessions);
    }

    let mut nodes_by_type: BTreeMap<RunConfigurationType, Vec<ServiceConfigNode>> = BTreeMap::new();
    let mut known_config_ids: HashSet<&str> = HashSet::new();

    for config in configs {
        known_config_ids.insert(config.id.as_str());
        let config_sessions = sessions_by_config.remove(config.id.as_str()).unwrap_or_default();
        let status = aggregate_status(&config_sessions);
        nodes_by_type
            .entry(config.config_type)
            .or_default()
            .push(ServiceConfigNode {
                config: config.clone(),
                deleted: false,
                status,
                sessions: config_sessions,
            });
    }

    // Synthesize nodes for sessions whose configuration was deleted.
    for (config_id, config_sessions) in sessions_by_config {
        if known_config_ids.contains(config_id) {
            continue;
        }
        let Some(representative) = config_sessions.first() else {
            continue;
        };
        let status = aggregate_status(&config_sessions);
        let config_type = representative.config_type;
        let synthetic_config = ServiceConfig {
            id: config_id.to_string(),
            name: representative.config_name.clone(),
            config_type,
            command: None,
            debuggable: false,
        };
        nodes_by_type
            .entry(config_type)
            .or_default()
            .push(ServiceConfigNode {
                config: synthetic_config,
                deleted: true,
                status,
                sessions: config_sessions,
            });
    }

    let mut groups: Vec<ServiceTypeGroup> = Vec::with_capacity(nodes_by_type.len());
    let mut flat_configs: Vec<ServiceConfigNode> = Vec::new();

    let mut types: Vec<RunConfigurationType> = nodes_by_type.keys().copied().collect();
    types.sort_by_key(|config_type| config_type.sort_order());

    for config_type in types {
        let Some(nodes) = nodes_by_type.remove(&config_type) else {
            continue;
        };
        let saved = order
            .get(&config_type)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let ordered_nodes = order_services(nodes, saved, |node| node.config.id.as_str());
        let running_count = ordered_nodes.iter().filter(|node| node.is_running()).count();
        flat_configs.extend(ordered_nodes.iter().cloned());
        groups.push(ServiceTypeGroup {
            config_type,
            label: config_type.label(),
            running_count,
            configs: ordered_nodes,
        });
    }

    ServiceTree {
        groups,
        flat_configs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(id: &str, name: &str, config_type: RunConfigurationType) -> ServiceConfig {
        ServiceConfig {
            id: id.to_string(),
            name: name.to_string(),
            config_type,
            command: None,
            debuggable: false,
        }
    }

    fn session(
        id: &str,
        config_id: &str,
        config_name: &str,
        config_type: RunConfigurationType,
        kind: SessionKind,
        status: ServiceStatus,
        started_at_seq: u64,
    ) -> ServiceSession {
        ServiceSession {
            id: id.to_string(),
            config_id: config_id.to_string(),
            config_name: config_name.to_string(),
            config_type,
            label: format!("{config_name} ({id})"),
            kind,
            status,
            started_at_seq,
        }
    }

    #[test]
    fn status_labels_and_liveness() {
        assert!(!ServiceStatus::NotStarted.is_live());
        assert_eq!(ServiceStatus::NotStarted.label(), "Not started");
        assert!(ServiceStatus::Running.is_live());
        assert!(!ServiceStatus::Running.is_dim());
        assert_eq!(ServiceStatus::Running.label(), "Running");
        assert!(!ServiceStatus::Finished.is_live());
        assert_eq!(ServiceStatus::Finished.label(), "Finished");
        assert_eq!(
            ServiceStatus::Failed { exit_code: Some(2) }.label(),
            "Failed (exit 2)"
        );
        assert_eq!(
            ServiceStatus::Failed { exit_code: None }.label(),
            "Failed"
        );
        assert_eq!(ServiceStatus::Stopped.label(), "Stopped");
    }

    #[test]
    fn builds_hierarchy_with_two_sessions_of_one_configuration() {
        let configs = vec![
            config("go-run", "Run server", RunConfigurationType::GoBuild),
            config("cargo-run", "Run cli", RunConfigurationType::Cargo),
        ];
        let sessions = vec![
            session(
                "term-1",
                "go-run",
                "Run server",
                RunConfigurationType::GoBuild,
                SessionKind::Terminal { terminal_id: 1 },
                ServiceStatus::Finished,
                1,
            ),
            session(
                "term-2",
                "go-run",
                "Run server",
                RunConfigurationType::GoBuild,
                SessionKind::Terminal { terminal_id: 2 },
                ServiceStatus::Running,
                2,
            ),
        ];

        let tree = build_tree(&configs, &sessions, &ServiceOrder::new());
        assert_eq!(tree.groups.len(), 2);
        assert_eq!(tree.groups[0].config_type, RunConfigurationType::GoBuild);
        assert_eq!(tree.groups[0].running_count, 1);
        assert_eq!(tree.groups[1].config_type, RunConfigurationType::Cargo);
        assert_eq!(tree.groups[1].running_count, 0);
        // Two sessions of one config count as a single running configuration.
        assert_eq!(tree.running_count(), 1);

        let go_node = &tree.groups[0].configs[0];
        assert!(!go_node.deleted);
        assert_eq!(go_node.status, ServiceStatus::Running);
        assert_eq!(go_node.sessions.len(), 2);
        assert_eq!(go_node.sessions[0].id, "term-2");
        assert_eq!(go_node.sessions[1].id, "term-1");

        let cargo_node = &tree.groups[1].configs[0];
        assert_eq!(cargo_node.status, ServiceStatus::NotStarted);
        assert!(cargo_node.sessions.is_empty());
    }

    #[test]
    fn live_older_session_sorts_before_newer_finished_session() {
        let configs = vec![config("srv", "Server", RunConfigurationType::GoBuild)];
        let sessions = vec![
            session(
                "newer-finished",
                "srv",
                "Server",
                RunConfigurationType::GoBuild,
                SessionKind::Terminal { terminal_id: 10 },
                ServiceStatus::Failed { exit_code: Some(1) },
                100,
            ),
            session(
                "older-running",
                "srv",
                "Server",
                RunConfigurationType::GoBuild,
                SessionKind::Terminal { terminal_id: 5 },
                ServiceStatus::Running,
                5,
            ),
        ];

        let tree = build_tree(&configs, &sessions, &ServiceOrder::new());
        let node = tree.find_config("srv").expect("srv config node");
        assert_eq!(node.status, ServiceStatus::Running);
        assert_eq!(node.sessions[0].id, "older-running");
        assert_eq!(node.sessions[1].id, "newer-finished");
    }

    #[test]
    fn debug_session_sorts_before_terminal_on_tie() {
        let configs = vec![config("app", "App", RunConfigurationType::Cargo)];
        let sessions = vec![
            session(
                "term",
                "app",
                "App",
                RunConfigurationType::Cargo,
                SessionKind::Terminal { terminal_id: 1 },
                ServiceStatus::Running,
                7,
            ),
            session(
                "dbg",
                "app",
                "App",
                RunConfigurationType::Cargo,
                SessionKind::Debug { session_id: 2 },
                ServiceStatus::Running,
                7,
            ),
        ];

        let tree = build_tree(&configs, &sessions, &ServiceOrder::new());
        let node = tree.find_config("app").expect("app config node");
        assert_eq!(node.sessions[0].id, "dbg");
        assert_eq!(node.sessions[1].id, "term");
    }

    #[test]
    fn keeps_session_whose_configuration_was_deleted() {
        let configs = vec![config("live", "Live", RunConfigurationType::Npm)];
        let sessions = vec![
            session(
                "orphan-running",
                "removed-cfg",
                "Old Worker",
                RunConfigurationType::GoBuild,
                SessionKind::Terminal { terminal_id: 9 },
                ServiceStatus::Running,
                1,
            ),
            session(
                "orphan-stopped",
                "removed-cfg",
                "Old Worker",
                RunConfigurationType::GoBuild,
                SessionKind::Terminal { terminal_id: 8 },
                ServiceStatus::Stopped,
                2,
            ),
        ];

        let tree = build_tree(&configs, &sessions, &ServiceOrder::new());
        let deleted = tree
            .find_config("removed-cfg")
            .expect("deleted config synthesized");
        assert!(deleted.deleted);
        assert_eq!(deleted.config.name, "Old Worker");
        assert_eq!(deleted.config.config_type, RunConfigurationType::GoBuild);
        assert_eq!(deleted.status, ServiceStatus::Running);
        assert_eq!(deleted.sessions.len(), 2);
        assert_eq!(deleted.sessions[0].id, "orphan-running");
        assert_eq!(tree.running_count(), 1);
    }

    #[test]
    fn orders_services_per_saved_order_and_preserves_unranked_order() {
        let configs = vec![
            config("a", "A", RunConfigurationType::Cargo),
            config("b", "B", RunConfigurationType::Cargo),
            config("c", "C", RunConfigurationType::Cargo),
            config("d", "D", RunConfigurationType::Cargo),
        ];
        let mut order = ServiceOrder::new();
        order.insert(
            RunConfigurationType::Cargo,
            vec!["c".to_string(), "missing".to_string(), "a".to_string()],
        );

        let tree = build_tree(&configs, &[], &order);
        let ids: Vec<&str> = tree.groups[0]
            .configs
            .iter()
            .map(|node| node.config.id.as_str())
            .collect();
        assert_eq!(ids, vec!["c", "a", "b", "d"]);
    }

    #[test]
    fn move_service_order_before_after_and_invalid() {
        let ids = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        let saved = vec!["a".to_string(), "b".to_string()];

        assert_eq!(
            move_service_order(&saved, &ids, "d", "b", false),
            vec!["a", "d", "b", "c"]
        );
        assert_eq!(
            move_service_order(&saved, &ids, "a", "c", true),
            vec!["b", "c", "a", "d"]
        );
        // Same source and target or unknown IDs leave saved order unchanged.
        assert_eq!(move_service_order(&saved, &ids, "a", "a", false), saved);
        assert_eq!(move_service_order(&saved, &ids, "x", "b", false), saved);
        assert_eq!(move_service_order(&saved, &ids, "a", "x", true), saved);
    }

    #[test]
    fn visible_rows_respect_grouping_and_collapsed_state() {
        let configs = vec![
            config("go", "Go App", RunConfigurationType::GoBuild),
            config("npm", "Web", RunConfigurationType::Npm),
        ];
        let sessions = vec![session(
            "t1",
            "go",
            "Go App",
            RunConfigurationType::GoBuild,
            SessionKind::Terminal { terminal_id: 1 },
            ServiceStatus::Finished,
            1,
        )];
        let tree = build_tree(&configs, &sessions, &ServiceOrder::new());

        let grouped = tree.visible_rows(true, &HashSet::new(), &HashSet::new());
        assert_eq!(grouped.len(), 5);
        assert_eq!(grouped[0].key, ServiceNodeKey::Type(RunConfigurationType::GoBuild));
        assert_eq!(grouped[1].indent, 1);
        assert_eq!(grouped[2].key, ServiceNodeKey::Session { id: "t1".to_string() });
        assert_eq!(grouped[2].indent, 2);

        let mut collapsed_types = HashSet::new();
        collapsed_types.insert(RunConfigurationType::GoBuild);
        let collapsed_grouped = tree.visible_rows(true, &collapsed_types, &HashSet::new());
        assert_eq!(collapsed_grouped.len(), 3);
        assert_eq!(collapsed_grouped[0].expanded, Some(false));

        let mut collapsed_configs = HashSet::new();
        collapsed_configs.insert("go".to_string());
        let flat = tree.visible_rows(false, &HashSet::new(), &collapsed_configs);
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].indent, 0);
        assert_eq!(flat[0].expanded, Some(false));
        assert_eq!(flat[1].indent, 0);
        assert_eq!(flat[1].expanded, None);
    }
}
