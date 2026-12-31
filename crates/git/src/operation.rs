use crate::repository::{GitBinary, LITERAL_PATHSPECS};
use crate::{REBASE_APPLY_DIR, REBASE_MERGE_DIR, REFTABLE_DIR, SEQUENCER_DIR};
use anyhow::{Result, bail};
use collections::{HashMap, HashSet};
use gpui::SharedString;
use std::path::Path;

/// A command of Git that can stop half-way and wait for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationKind {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    ApplyPatches,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationControl {
    Continue,
    Skip,
    Abort,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationInProgress {
    pub kind: OperationKind,
    /// HEAD is detached during a rebase, so the branch comes from the state of the rebase.
    pub rebased_branch: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationOutcome {
    /// `skipped` commits had nothing left to apply.
    Finished { skipped: usize },
    /// It went on and stopped again, at a commit that is to be edited.
    Paused,
    /// It stopped at conflicts in these files.
    Conflicts(Vec<String>),
}

impl OperationKind {
    fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::ApplyPatches => "am",
        }
    }

    pub fn controls(self) -> &'static [OperationControl] {
        use OperationControl::*;
        match self {
            Self::Merge => &[Abort],
            Self::Rebase | Self::ApplyPatches => &[Continue, Skip, Abort],
            Self::CherryPick | Self::Revert => &[Continue, Abort],
        }
    }
}

impl OperationControl {
    fn flag(self) -> &'static str {
        match self {
            Self::Continue => "--continue",
            Self::Skip => "--skip",
            Self::Abort => "--abort",
        }
    }
}

pub(crate) async fn operation_in_progress(
    git: &GitBinary,
    git_dir: &Path,
) -> Option<OperationInProgress> {
    // A rebase comes first, since the commit it stops at can also leave a MERGE_HEAD or a
    // CHERRY_PICK_HEAD.
    for state_dir in [REBASE_MERGE_DIR, REBASE_APPLY_DIR] {
        let state_dir = git_dir.join(state_dir);
        if !state_dir.is_dir() {
            continue;
        }
        if state_dir.join("applying").exists() {
            return Some(OperationInProgress {
                kind: OperationKind::ApplyPatches,
                rebased_branch: None,
            });
        }
        return Some(OperationInProgress {
            kind: OperationKind::Rebase,
            rebased_branch: std::fs::read_to_string(state_dir.join("head-name"))
                .ok()
                .and_then(|name| {
                    let name = name.trim().strip_prefix("refs/heads/")?;
                    Some(SharedString::from(name.to_string()))
                }),
        });
    }
    let operation = |kind| OperationInProgress {
        kind,
        rebased_branch: None,
    };
    for kind in [
        OperationKind::Merge,
        OperationKind::CherryPick,
        OperationKind::Revert,
    ] {
        if stopped_commit(git, git_dir, kind).await.is_some() {
            return Some(operation(kind));
        }
    }
    // Committing one of several picks removes CHERRY_PICK_HEAD while others are still to come.
    let todo = std::fs::read_to_string(git_dir.join(SEQUENCER_DIR).join("todo")).ok()?;
    match todo.split_whitespace().next()? {
        "pick" => Some(operation(OperationKind::CherryPick)),
        "revert" => Some(operation(OperationKind::Revert)),
        _ => None,
    }
}

/// The name of the ref of the commit at which the operation has stopped.
async fn stopped_commit(
    git: &GitBinary,
    git_dir: &Path,
    kind: OperationKind,
) -> Option<&'static str> {
    let name = match kind {
        OperationKind::Merge => "MERGE_HEAD",
        OperationKind::Rebase => "REBASE_HEAD",
        OperationKind::CherryPick => "CHERRY_PICK_HEAD",
        OperationKind::Revert => "REVERT_HEAD",
        OperationKind::ApplyPatches => return None,
    };
    let exists = git_dir.join(name).is_file()
        // Such a repository has no files for its refs.
        || (git_dir.join(REFTABLE_DIR).is_dir()
            && git
                .run(&["rev-parse", "--verify", "--quiet", name])
                .await
                .is_ok());
    exists.then_some(name)
}

async fn paths(git: &GitBinary, arguments: &[&str]) -> Result<HashSet<String>> {
    let output = git.run_raw(arguments).await?;
    Ok(output
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

async fn unmerged_paths(git: &GitBinary) -> Result<Vec<String>> {
    let unmerged = paths(git, &["diff", "--name-only", "--diff-filter=U", "-z"]).await?;
    let mut unmerged = unmerged.into_iter().collect::<Vec<_>>();
    unmerged.sort();
    Ok(unmerged)
}

/// Compares with the index, or with `revision` if there is one.
async fn changed_paths(git: &GitBinary, arguments: &[&str]) -> Result<HashSet<String>> {
    let mut command = vec![
        "diff",
        "--name-only",
        "-z",
        "--no-ext-diff",
        "--no-renames",
        "--ignore-submodules",
    ];
    command.extend(arguments);
    paths(git, &command).await
}

pub(crate) fn environment(environment: &HashMap<String, String>) -> HashMap<String, String> {
    let mut environment = environment.clone();
    // Git must take the prepared messages instead of waiting for an editor.
    environment.insert("GIT_EDITOR".into(), "true".into());
    environment.insert("GIT_SEQUENCE_EDITOR".into(), "true".into());
    environment.insert(LITERAL_PATHSPECS.into(), "1".into());
    environment
}

pub(crate) async fn control_operation(
    git: &GitBinary,
    git_dir: &Path,
    expected: OperationKind,
    control: OperationControl,
) -> Result<OperationOutcome> {
    let current = operation_in_progress(git, git_dir).await;
    if current.map(|operation| operation.kind) != Some(expected) {
        bail!("Git operation changed before it could be controlled");
    }
    if !expected.controls().contains(&control) {
        bail!("git {} has no {}", expected.command(), control.flag());
    }
    if control == OperationControl::Continue {
        let unmerged = unmerged_paths(git).await?;
        if !unmerged.is_empty() {
            return Ok(OperationOutcome::Conflicts(unmerged));
        }
        if expected == OperationKind::Rebase {
            let unstaged = changed_paths(git, &[]).await?;
            if !unstaged.is_empty() {
                // Files that were edited again after they were resolved belong to the commit.
                if !unstaged.is_subset(&changed_paths(git, &["--cached"]).await?) {
                    bail!(
                        "There are unstaged changes in tracked files preventing rebase from continuing"
                    );
                }
                git.run(&["add", "-u"]).await?;
            }
        }
    }

    let mut skipped = 0;
    let mut result = git.run(&[expected.command(), control.flag()]).await;
    if control == OperationControl::Abort {
        result?;
        return Ok(OperationOutcome::Finished { skipped });
    }
    while result.is_err() && is_stopped_at_empty_commit(git, git_dir, expected).await? {
        skipped += 1;
        result = git
            .run(&[expected.command(), OperationControl::Skip.flag()])
            .await;
    }
    if let Err(error) = result {
        let unmerged = unmerged_paths(git).await?;
        if unmerged.is_empty() {
            return Err(error);
        }
        return Ok(OperationOutcome::Conflicts(unmerged));
    }
    let current = operation_in_progress(git, git_dir).await;
    if current.is_some_and(|operation| operation.kind == expected) {
        return Ok(OperationOutcome::Paused);
    }
    Ok(OperationOutcome::Finished { skipped })
}

/// Whether a pick or a revert has nothing left to commit. Local changes that are not staged
/// may be its forgotten result, so then the user has to decide.
async fn is_stopped_at_empty_commit(
    git: &GitBinary,
    git_dir: &Path,
    kind: OperationKind,
) -> Result<bool> {
    if !matches!(kind, OperationKind::CherryPick | OperationKind::Revert)
        || stopped_commit(git, git_dir, kind).await.is_none()
    {
        return Ok(false);
    }
    Ok(unmerged_paths(git).await?.is_empty()
        && changed_paths(git, &["HEAD"]).await?.is_empty()
        && changed_paths(git, &["--cached"]).await?.is_empty())
}

/// The files with changes of the user, other than those of the operation itself, that Git
/// resets without a word when the operation is skipped or aborted.
pub(crate) async fn changes_lost_by_reset(
    git: &GitBinary,
    git_dir: &Path,
    kind: OperationKind,
) -> Result<Vec<String>> {
    // Only a rebase also resets what is not staged. The others keep it or refuse to run.
    let mut changed = if kind == OperationKind::Rebase {
        changed_paths(git, &["HEAD"]).await?
    } else {
        changed_paths(git, &["--cached"]).await?
    };
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    let incoming = match kind {
        OperationKind::Merge => changed_paths(git, &["HEAD...MERGE_HEAD"]).await?,
        OperationKind::ApplyPatches => {
            let patch = git_dir.join(REBASE_APPLY_DIR).join("patch");
            let patch = patch.to_string_lossy();
            let output = git
                .run_raw(&["apply", "--numstat", "-z", patch.as_ref()])
                .await
                .unwrap_or_default();
            output
                .split('\0')
                .filter_map(|line| line.splitn(3, '\t').nth(2))
                .map(str::to_string)
                .collect()
        }
        OperationKind::Rebase | OperationKind::CherryPick | OperationKind::Revert => {
            match stopped_commit(git, git_dir, kind).await {
                Some(commit) => {
                    paths(
                        git,
                        &[
                            "diff-tree",
                            "--no-commit-id",
                            "--name-only",
                            "--no-renames",
                            "--root",
                            "-r",
                            "-m",
                            "-z",
                            commit,
                        ],
                    )
                    .await?
                }
                None => HashSet::default(),
            }
        }
    };
    for path in unmerged_paths(git).await? {
        changed.remove(&path);
    }
    let mut lost = changed
        .into_iter()
        .filter(|path| !incoming.contains(path))
        .collect::<Vec<_>>();
    lost.sort();
    Ok(lost)
}
