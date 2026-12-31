use std::{collections::BTreeMap, path::Path};

use collections::HashSet;
use db::kvp::KeyValueStore;
use git::repository::Branch;
use gpui::{App, AppContext as _, SharedString, TaskExt as _};
use util::ResultExt;

const DEFAULT_FAVORITE_BRANCHES: [&str; 4] = ["master", "main", "origin/master", "origin/main"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BranchSection {
    Local,
    Remote,
    Tags,
}

impl BranchSection {
    pub(crate) fn key(self) -> &'static str {
        match self {
            BranchSection::Local => "section:local",
            BranchSection::Remote => "section:remote",
            BranchSection::Tags => "section:tags",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            BranchSection::Local => "Local",
            BranchSection::Remote => "Remote",
            BranchSection::Tags => "Tags",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TreeRow {
    Section {
        section: BranchSection,
        expanded: bool,
    },
    Folder {
        key: SharedString,
        name: SharedString,
        depth: usize,
        expanded: bool,
    },
    Branch {
        branch: Branch,
        label: SharedString,
        depth: usize,
    },
    Tag {
        name: String,
        depth: usize,
    },
}

pub(crate) struct TreeInput<'a> {
    pub branches: &'a [Branch],
    pub tags: &'a [String],
    pub favorites: &'a HashSet<String>,
    pub expanded: &'a HashSet<SharedString>,
}

pub(crate) fn default_expanded() -> HashSet<SharedString> {
    let mut expanded = HashSet::default();
    expanded.insert(SharedString::new_static(BranchSection::Local.key()));
    expanded
}

pub(crate) fn build_tree(input: &TreeInput) -> Vec<TreeRow> {
    let mut rows = Vec::new();

    let local_expanded = input.expanded.contains(BranchSection::Local.key());
    rows.push(TreeRow::Section {
        section: BranchSection::Local,
        expanded: local_expanded,
    });
    if local_expanded {
        add_local_rows(input, &mut rows);
    }

    let remote_expanded = input.expanded.contains(BranchSection::Remote.key());
    rows.push(TreeRow::Section {
        section: BranchSection::Remote,
        expanded: remote_expanded,
    });
    if remote_expanded {
        add_remote_rows(input, &mut rows);
    }

    let tags_expanded = input.expanded.contains(BranchSection::Tags.key());
    rows.push(TreeRow::Section {
        section: BranchSection::Tags,
        expanded: tags_expanded,
    });
    if tags_expanded {
        rows.extend(input.tags.iter().map(|name| TreeRow::Tag {
            name: name.clone(),
            depth: 1,
        }));
    }

    rows
}

fn add_local_rows(input: &TreeInput, rows: &mut Vec<TreeRow>) {
    let local_branches = || input.branches.iter().filter(|branch| !branch.is_remote());

    for branch in local_branches().filter(|branch| branch.is_head) {
        rows.push(TreeRow::Branch {
            label: branch.name().to_string().into(),
            branch: branch.clone(),
            depth: 1,
        });
    }

    let mut favorites = local_branches()
        .filter(|branch| !branch.is_head && input.favorites.contains(branch.name()))
        .collect::<Vec<_>>();
    favorites.sort_by(|left, right| left.name().cmp(right.name()));
    for branch in favorites {
        rows.push(TreeRow::Branch {
            label: branch.name().to_string().into(),
            branch: branch.clone(),
            depth: 1,
        });
    }

    let remaining = local_branches()
        .filter(|branch| !branch.is_head && !input.favorites.contains(branch.name()))
        .map(|branch| (branch.name().to_string(), branch))
        .collect::<Vec<_>>();
    add_grouped_rows(&remaining, "local", 1, input.expanded, rows);
}

fn add_remote_rows(input: &TreeInput, rows: &mut Vec<TreeRow>) {
    let mut by_remote: BTreeMap<&str, Vec<(String, &Branch)>> = BTreeMap::new();
    for branch in input.branches.iter().filter(|branch| branch.is_remote()) {
        let Some(remote_name) = branch.remote_name() else {
            continue;
        };
        let Some(short_name) = branch
            .name()
            .strip_prefix(remote_name)
            .and_then(|name| name.strip_prefix('/'))
        else {
            continue;
        };
        if short_name == "HEAD" {
            continue;
        }
        by_remote
            .entry(remote_name)
            .or_default()
            .push((short_name.to_string(), branch));
    }

    for (remote_name, branches) in by_remote {
        let key = SharedString::from(format!("remote/{remote_name}"));
        let expanded = input.expanded.contains(&key);
        rows.push(TreeRow::Folder {
            key: key.clone(),
            name: remote_name.to_string().into(),
            depth: 1,
            expanded,
        });
        if expanded {
            add_grouped_rows(&branches, key.as_ref(), 2, input.expanded, rows);
        }
    }
}

/// Groups `entries` (a remaining name paired with its branch) into folders by
/// their first `/`-separated segment. Folders come first, sorted by name,
/// followed by the loose branches in their original order.
fn add_grouped_rows(
    entries: &[(String, &Branch)],
    key_prefix: &str,
    depth: usize,
    expanded: &HashSet<SharedString>,
    rows: &mut Vec<TreeRow>,
) {
    let mut folders: BTreeMap<&str, Vec<(String, &Branch)>> = BTreeMap::new();
    let mut loose = Vec::new();
    for (name, branch) in entries {
        match name.split_once('/') {
            Some((folder, rest)) if !folder.is_empty() && !rest.is_empty() => {
                folders
                    .entry(folder)
                    .or_default()
                    .push((rest.to_string(), *branch));
            }
            _ => loose.push((name, *branch)),
        }
    }

    for (folder, children) in folders {
        let key = SharedString::from(format!("{key_prefix}/{folder}"));
        let is_expanded = expanded.contains(&key);
        rows.push(TreeRow::Folder {
            key: key.clone(),
            name: folder.to_string().into(),
            depth,
            expanded: is_expanded,
        });
        if is_expanded {
            add_grouped_rows(&children, key.as_ref(), depth + 1, expanded, rows);
        }
    }

    for (name, branch) in loose {
        rows.push(TreeRow::Branch {
            branch: (*branch).clone(),
            label: name.clone().into(),
            depth,
        });
    }
}

pub(crate) fn favorites_key(work_directory: &Path) -> String {
    format!("branch_favorites:{}", work_directory.to_string_lossy())
}

pub(crate) fn load_favorites(key: &str, cx: &App) -> HashSet<String> {
    let stored = KeyValueStore::global(cx).read_kvp(key).log_err().flatten();
    match stored {
        Some(stored) => serde_json::from_str::<Vec<String>>(&stored)
            .log_err()
            .unwrap_or_default()
            .into_iter()
            .collect(),
        None => DEFAULT_FAVORITE_BRANCHES
            .iter()
            .map(|name| name.to_string())
            .collect(),
    }
}

pub(crate) fn save_favorites(key: String, favorites: &HashSet<String>, cx: &App) {
    let mut names = favorites.iter().cloned().collect::<Vec<_>>();
    names.sort();
    let Some(serialized) = serde_json::to_string(&names).log_err() else {
        return;
    };
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move { store.write_kvp(key, serialized).await })
        .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::repository::{Upstream, UpstreamTracking};

    fn branch(ref_name: &str, is_head: bool) -> Branch {
        Branch {
            ref_name: ref_name.to_string().into(),
            is_head,
            upstream: None::<Upstream>,
            most_recent_commit: None,
        }
    }

    fn expanded(keys: &[&'static str]) -> HashSet<SharedString> {
        keys.iter().copied().map(SharedString::new_static).collect()
    }

    fn describe(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                TreeRow::Section { section, expanded } => {
                    format!("section {} {}", section.label(), expanded)
                }
                TreeRow::Folder {
                    name,
                    depth,
                    expanded,
                    ..
                } => format!("{}folder {name} {expanded}", "  ".repeat(*depth)),
                TreeRow::Branch { label, depth, .. } => {
                    format!("{}branch {label}", "  ".repeat(*depth))
                }
                TreeRow::Tag { name, depth } => format!("{}tag {name}", "  ".repeat(*depth)),
            })
            .collect()
    }

    fn sample_branches() -> Vec<Branch> {
        vec![
            branch("refs/heads/staging", true),
            branch("refs/heads/feat/login", false),
            branch("refs/heads/feat/ui/menu", false),
            branch("refs/heads/fix/crash", false),
            branch("refs/heads/master", false),
            branch("refs/heads/scratch", false),
            branch("refs/remotes/origin/HEAD", false),
            branch("refs/remotes/origin/master", false),
            branch("refs/remotes/origin/feat/login", false),
            branch("refs/remotes/upstream/dev", false),
        ]
    }

    #[test]
    fn test_collapsed_tree_shows_only_local_children() {
        let branches = sample_branches();
        let favorites = ["master".to_string()].into_iter().collect();
        let expanded = expanded(&["section:local"]);
        let tags = vec!["v1.0".to_string()];
        let rows = build_tree(&TreeInput {
            branches: &branches,
            tags: &tags,
            favorites: &favorites,
            expanded: &expanded,
        });

        assert_eq!(
            describe(&rows),
            vec![
                "section Local true",
                "  branch staging",
                "  branch master",
                "  folder feat false",
                "  folder fix false",
                "  branch scratch",
                "section Remote false",
                "section Tags false",
            ]
        );
    }

    #[test]
    fn test_expanded_folders_remotes_and_tags() {
        let branches = sample_branches();
        let favorites = HashSet::default();
        let expanded = expanded(&[
            "section:local",
            "local/feat",
            "local/feat/ui",
            "section:remote",
            "remote/origin",
            "section:tags",
        ]);
        let tags = vec!["v1.0".to_string(), "v0.9".to_string()];
        let rows = build_tree(&TreeInput {
            branches: &branches,
            tags: &tags,
            favorites: &favorites,
            expanded: &expanded,
        });

        assert_eq!(
            describe(&rows),
            vec![
                "section Local true",
                "  branch staging",
                "  folder feat true",
                "    folder ui true",
                "      branch menu",
                "    branch login",
                "  folder fix false",
                "  branch master",
                "  branch scratch",
                "section Remote true",
                "  folder origin true",
                "    folder feat false",
                "    branch master",
                "  folder upstream false",
                "section Tags true",
                "  tag v1.0",
                "  tag v0.9",
            ]
        );
    }

    #[test]
    fn test_upstream_tracking_does_not_change_tree_shape() {
        let mut tracked = branch("refs/heads/staging", true);
        tracked.upstream = Some(Upstream {
            ref_name: "refs/remotes/origin/staging".into(),
            tracking: UpstreamTracking::Gone,
        });
        let branches = vec![tracked];
        let favorites = HashSet::default();
        let expanded = default_expanded();
        let rows = build_tree(&TreeInput {
            branches: &branches,
            tags: &[],
            favorites: &favorites,
            expanded: &expanded,
        });
        assert_eq!(rows.len(), 4);
    }
}
