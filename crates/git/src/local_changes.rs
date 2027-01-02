//! Stashes, and what else is done around the local changes of a working copy.

use crate::operation::{Refusal, unmerged_paths};
use crate::repository::GitBinary;
use anyhow::{Context as _, Result, anyhow, bail};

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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalChangesOutcome {
    Done,
    /// The stash that was being restored is kept.
    Conflicts(Vec<String>),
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
