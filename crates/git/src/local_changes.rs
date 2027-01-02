//! Stashes, and what else is done around the local changes of a working copy.

use crate::operation::{Refusal, unmerged_paths};
use crate::repository::{GitBinary, split_remote_branch, switch_branch};
use anyhow::{Context as _, Result, anyhow, bail};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

pub const WORKTREE_INCLUDE: &str = ".worktreeinclude";

/// What switches or joins branches and can find local changes in its way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchOperation {
    /// A local branch, or a branch of a remote, of which a local one is made.
    Branch(String),
    /// A commit or a tag, with no branch checked out afterwards.
    Detached(String),
    NewBranch {
        name: String,
        base: String,
    },
    Merge(String),
    CheckoutAndRebase {
        branch: String,
        onto: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchMode {
    /// Stashes the local changes, switches, and brings them back.
    Smart,
    /// Discards the local changes.
    Force,
}

/// The files that Git names when it refuses to touch them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InTheWay {
    LocalChanges(Vec<String>),
    UntrackedFiles { files: Vec<String>, removed: bool },
}

pub fn files_in_the_way(error: &str) -> Option<InTheWay> {
    let listed = |header: &str| {
        let mut lines = error.lines();
        lines.find(|line| line.contains(header))?;
        let files: Vec<String> = lines
            .map_while(|line| line.strip_prefix('\t').or_else(|| line.strip_prefix("  ")))
            .map(|file| file.trim().to_string())
            .collect();
        (!files.is_empty()).then_some(files)
    };
    if let Some(files) = listed("local changes to the following files would be overwritten") {
        return Some(InTheWay::LocalChanges(files));
    }
    if let Some(files) = listed("untracked working tree files would be removed") {
        return Some(InTheWay::UntrackedFiles {
            files,
            removed: true,
        });
    }
    let files = listed("untracked working tree files would be overwritten")?;
    Some(InTheWay::UntrackedFiles {
        files,
        removed: false,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalChangesRequest {
    StashPush {
        message: Option<String>,
        keep_index: bool,
        include_untracked: bool,
    },
    /// Stashes are named by their commit, since their numbers move.
    Unstash {
        stash: String,
        pop: bool,
        reinstate_index: bool,
        new_branch: Option<String>,
    },
    DropStash {
        stash: String,
    },
    ClearStashes,
    Switch {
        operation: SwitchOperation,
        mode: SwitchMode,
    },
    /// Makes a deleted branch again where it was.
    RestoreBranch {
        name: String,
        tip: String,
        /// The full name of what it tracked.
        upstream: Option<String>,
    },
    AddWorktree {
        path: PathBuf,
        /// The branch, or the full name of the remote branch or tag, to check out.
        source: String,
        new_branch: Option<String>,
        /// Copies the local files that `.worktreeinclude` lists.
        copies_local_files: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalChangesOutcome {
    Done,
    /// The stash that was being restored is kept.
    Conflicts(Vec<String>),
    /// The switch is done, but the local changes are still in the stash.
    RestoreFailed(String),
    /// A merge or rebase stopped at conflicts; the local changes are still in the stash.
    StoppedWithChangesStashed(Vec<String>),
    /// The worktree exists, but not all local files were copied into it.
    CopyFailed(String),
}

impl LocalChangesRequest {
    /// The Git command that stands for this in messages.
    pub fn command(&self) -> &'static str {
        match self {
            Self::StashPush { .. } => "stash push",
            Self::Unstash {
                new_branch: Some(_),
                ..
            } => "stash branch",
            Self::Unstash { pop: true, .. } => "stash pop",
            Self::Unstash { .. } => "stash apply",
            Self::DropStash { .. } => "stash drop",
            Self::ClearStashes => "stash clear",
            Self::Switch { operation, .. } => match operation {
                SwitchOperation::Merge(_) => "merge",
                _ => "checkout",
            },
            Self::RestoreBranch { .. } => "branch",
            Self::AddWorktree { .. } => "worktree add",
        }
    }
}

pub(crate) async fn run(
    git: GitBinary,
    request: LocalChangesRequest,
) -> Result<LocalChangesOutcome> {
    match request {
        LocalChangesRequest::StashPush {
            message,
            keep_index,
            include_untracked,
        } => {
            let mut arguments = vec!["stash", "push"];
            if include_untracked {
                arguments.push("--include-untracked");
            }
            if keep_index {
                arguments.push("--keep-index");
            }
            if let Some(message) = message.as_deref() {
                arguments.extend(["--message", message]);
            }
            let output = git.run(&arguments).await?;
            if output
                .lines()
                .any(|line| line == "No local changes to save")
            {
                bail!(Refusal("No local changes to save".into()));
            }
        }
        LocalChangesRequest::Unstash {
            stash,
            pop,
            reinstate_index,
            new_branch,
        } => return unstash(&git, &stash, pop, reinstate_index, new_branch.as_deref()).await,
        LocalChangesRequest::DropStash { stash } => drop_stash(&git, &stash).await?,
        LocalChangesRequest::ClearStashes => {
            git.run(&["stash", "clear"]).await?;
        }
        LocalChangesRequest::Switch { operation, mode } => match mode {
            SwitchMode::Smart => return smart_switch(&git, &operation).await,
            SwitchMode::Force => switch(&git, &operation, true).await?,
        },
        LocalChangesRequest::RestoreBranch {
            name,
            tip,
            upstream,
        } => restore_branch(&git, &name, &tip, upstream.as_deref()).await?,
        LocalChangesRequest::AddWorktree {
            path,
            source,
            new_branch,
            copies_local_files,
        } => {
            add_worktree(&git, &path, &source, new_branch.as_deref()).await?;
            if copies_local_files && let Err(error) = copy_local_files(&git, &path).await {
                return Ok(LocalChangesOutcome::CopyFailed(format!("{error:#}")));
            }
        }
    }
    Ok(LocalChangesOutcome::Done)
}

/// The name of the entry of the stash list that is this commit.
async fn stash_name(git: &GitBinary, stash: &str) -> Result<String> {
    let list = git.run(&["stash", "list", "--format=%H"]).await?;
    let index = list
        .lines()
        .position(|commit| commit == stash)
        .ok_or_else(|| Refusal("The selected stash is no longer available".into()))?;
    Ok(format!("stash@{{{index}}}"))
}

async fn drop_stash(git: &GitBinary, stash: &str) -> Result<()> {
    let name = stash_name(git, stash).await?;
    git.run(&["stash", "drop", "--quiet", &name]).await?;
    Ok(())
}

async fn unstash(
    git: &GitBinary,
    stash: &str,
    pop: bool,
    reinstate_index: bool,
    new_branch: Option<&str>,
) -> Result<LocalChangesOutcome> {
    // Conflicts from before would look like conflicts of the stash.
    if !unmerged_paths(git).await?.is_empty() {
        bail!(Refusal(
            "Resolve the conflicts in the working tree first".into()
        ));
    }
    stash_name(git, stash).await?;
    let mut arguments = match new_branch {
        Some(branch) => {
            git.run(&["check-ref-format", "--branch", branch])
                .await
                .map_err(|_| anyhow!("'{branch}' is not a valid branch name"))?;
            vec!["stash", "branch", branch]
        }
        None => vec!["stash", "apply", "--quiet"],
    };
    if reinstate_index && new_branch.is_none() {
        arguments.push("--index");
    }
    arguments.push(stash);
    if let Err(error) = git.run(&arguments).await {
        let conflicts = unmerged_paths(git).await?;
        if conflicts.is_empty() {
            return Err(error);
        }
        return Ok(LocalChangesOutcome::Conflicts(conflicts));
    }
    if pop || new_branch.is_some() {
        drop_stash(git, stash)
            .await
            .context("Stash changes were restored, but the stash entry could not be dropped")?;
    }
    Ok(LocalChangesOutcome::Done)
}

async fn switch(git: &GitBinary, operation: &SwitchOperation, force: bool) -> Result<()> {
    match operation {
        SwitchOperation::Branch(name) => switch_branch(git, name.clone(), force).await?,
        SwitchOperation::Detached(revision) => {
            let mut arguments = vec!["checkout", "--detach"];
            if force {
                arguments.push("--force");
            }
            arguments.extend([revision.as_str(), "--"]);
            git.run(&arguments).await?;
        }
        SwitchOperation::NewBranch { name, base } => {
            let mut arguments = vec!["switch", "--create", name.as_str()];
            if force {
                arguments.push("--discard-changes");
            }
            arguments.push(base);
            git.run(&arguments).await?;
        }
        SwitchOperation::Merge(branch) => {
            if force {
                bail!("A merge cannot discard local changes");
            }
            git.run(&["merge", "--no-edit", branch]).await?;
        }
        SwitchOperation::CheckoutAndRebase { branch, onto } => {
            switch_branch(git, branch.clone(), force).await?;
            git.run(&["rebase", onto]).await?;
        }
    }
    Ok(())
}

async fn smart_switch(git: &GitBinary, operation: &SwitchOperation) -> Result<LocalChangesOutcome> {
    if !unmerged_paths(git).await?.is_empty() {
        bail!(Refusal(
            "Resolve the conflicts in the working tree first".into()
        ));
    }
    let target = match operation {
        SwitchOperation::Branch(name) | SwitchOperation::Detached(name) => name,
        SwitchOperation::NewBranch { name, .. } => name,
        SwitchOperation::Merge(branch) => branch,
        SwitchOperation::CheckoutAndRebase { branch, .. } => branch,
    };
    let message = format!("Uncommitted changes before checkout of {target}");
    let previous = git
        .run(&["rev-parse", "--quiet", "--verify", "refs/stash"])
        .await;
    git.run(&["stash", "push", "--message", &message]).await?;
    let stash = git.run(&["rev-parse", "--verify", "refs/stash"]).await.ok();
    // Nothing was saved if the changes are only inside submodules, say.
    let stash = stash.filter(|stash| previous.ok().as_ref() != Some(stash));

    let switched = switch(git, operation, false).await;
    let Some(stash) = stash else {
        switched?;
        return Ok(LocalChangesOutcome::Done);
    };
    if switched.is_err() {
        let conflicts = unmerged_paths(git).await?;
        if !conflicts.is_empty() {
            return Ok(LocalChangesOutcome::StoppedWithChangesStashed(conflicts));
        }
    }
    let restored = restore(git, &stash).await;
    match (switched, restored) {
        (Ok(()), Ok(outcome)) => Ok(outcome),
        (Ok(()), Err(error)) => Ok(LocalChangesOutcome::RestoreFailed(format!("{error:#}"))),
        (Err(error), Ok(LocalChangesOutcome::Done)) => Err(error),
        (Err(error), _) => {
            Err(error.context("The local changes could not be restored and are still stashed"))
        }
    }
}

/// Applies the stash, what was staged as staged if that works, and drops it only then.
async fn restore(git: &GitBinary, stash: &str) -> Result<LocalChangesOutcome> {
    let applied = git
        .run(&["stash", "apply", "--quiet", "--index", stash])
        .await;
    if applied.is_err() {
        let conflicts = unmerged_paths(git).await?;
        if !conflicts.is_empty() {
            return Ok(LocalChangesOutcome::Conflicts(conflicts));
        }
        if let Err(error) = git.run(&["stash", "apply", "--quiet", stash]).await {
            let conflicts = unmerged_paths(git).await?;
            if conflicts.is_empty() {
                return Err(error);
            }
            return Ok(LocalChangesOutcome::Conflicts(conflicts));
        }
    }
    drop_stash(git, stash).await?;
    Ok(LocalChangesOutcome::Done)
}

async fn restore_branch(
    git: &GitBinary,
    name: &str,
    tip: &str,
    upstream: Option<&str>,
) -> Result<()> {
    git.run(&["branch", "--no-track", "--", name, tip]).await?;
    let Some(upstream) = upstream else {
        return Ok(());
    };
    let set_upstream = format!("--set-upstream-to={upstream}");
    if git
        .run(&["branch", &set_upstream, "--", name])
        .await
        .is_ok()
    {
        return Ok(());
    }
    // The remote-tracking branch has been pruned; the configuration can name it all the same.
    let (remote, merge) = match upstream.strip_prefix("refs/remotes/") {
        Some(tracked) => {
            let remotes = git.run(&["remote"]).await?;
            let (remote, branch) = split_remote_branch(tracked, remotes.lines())
                .context("The remote of the branch is gone")?;
            (remote.to_string(), format!("refs/heads/{branch}"))
        }
        None => (".".to_string(), upstream.to_string()),
    };
    let remote_key = format!("branch.{name}.remote");
    git.run(&["config", "--local", "--replace-all", &remote_key, &remote])
        .await?;
    let merge_key = format!("branch.{name}.merge");
    git.run(&["config", "--local", "--replace-all", &merge_key, &merge])
        .await?;
    Ok(())
}

async fn add_worktree(
    git: &GitBinary,
    path: &Path,
    source: &str,
    new_branch: Option<&str>,
) -> Result<()> {
    let path = path.to_str().context("The location is not valid UTF-8")?;
    let mut arguments = vec!["worktree", "add"];
    if let Some(branch) = new_branch {
        // The local branch of a remote one tracks it. Under another name it tracks nothing, or
        // pushing it would go to the branch that it was started from.
        let tracks = source
            .strip_prefix("refs/remotes/")
            .is_some_and(|remote_branch| remote_branch.ends_with(&format!("/{branch}")));
        arguments.push(if tracks { "--track" } else { "--no-track" });
        arguments.extend(["-b", branch]);
    }
    arguments.extend(["--", path, source]);
    git.run(&arguments).await?;
    Ok(())
}

async fn copy_local_files(git: &GitBinary, target: &Path) -> Result<()> {
    let root = git.run(&["rev-parse", "--show-toplevel"]).await?;
    let root = Path::new(&root);
    if !root.join(WORKTREE_INCLUDE).is_file() {
        return Ok(());
    }
    let listed = git
        .run(&[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--ignored",
            "--exclude-from=.worktreeinclude",
        ])
        .await?;
    let mut failures = Vec::new();
    for relative in listed.split_terminator('\0') {
        let relative = Path::new(relative);
        let is_plain = relative.components().all(
            |part| matches!(part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")),
        );
        let destination = target.join(relative);
        // What the checkout made stays as it is.
        if !is_plain || destination.symlink_metadata().is_ok() {
            continue;
        }
        if let Err(error) = copy_file(root, target, relative) {
            failures.push(format!("{}: {error:#}", relative.display()));
        }
    }
    if !failures.is_empty() {
        bail!(failures.join("\n"));
    }
    Ok(())
}

/// Follows no link, so that nothing is read or written outside of the two folders.
fn copy_file(source: &Path, target: &Path, relative: &Path) -> Result<()> {
    let mut from = source.to_path_buf();
    let mut to = target.to_path_buf();
    let count = relative.components().count();
    for (index, part) in relative.components().enumerate() {
        from.push(part);
        to.push(part);
        let metadata = from.symlink_metadata()?;
        if index + 1 < count {
            anyhow::ensure!(metadata.is_dir(), "not in an ordinary folder");
            match to.symlink_metadata() {
                Ok(metadata) => anyhow::ensure!(metadata.is_dir(), "not into an ordinary folder"),
                Err(error) if error.kind() == ErrorKind::NotFound => std::fs::create_dir(&to)?,
                Err(error) => return Err(error.into()),
            }
        } else {
            anyhow::ensure!(metadata.is_file(), "not an ordinary file");
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
