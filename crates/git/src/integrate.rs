//! Update Project, Pull, Merge and Rebase with their options, and the edits of the remotes.

use crate::operation::{self, OperationKind, Refusal};
use crate::repository::GitBinary;
use anyhow::{Result, bail, ensure};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeOptions {
    pub no_ff: bool,
    pub ff_only: bool,
    pub squash: bool,
    pub no_commit: bool,
    pub no_verify: bool,
    pub allow_unrelated_histories: bool,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RebaseOptions {
    pub onto: Option<String>,
    /// The branch to switch to and rebase, instead of the current one.
    pub branch: Option<String>,
    pub rebase_merges: bool,
    pub keep_empty: bool,
    pub update_refs: bool,
    pub autosquash: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntegrationCommand {
    /// Pulls what the current branch tracks.
    Update { rebase: bool },
    /// Checks out what the superproject records for a submodule with a detached HEAD.
    UpdateSubmodule { path: String },
    Pull {
        remote: String,
        branch: String,
        rebase: bool,
        options: MergeOptions,
    },
    Merge {
        branch: String,
        options: MergeOptions,
    },
    /// Without an upstream every commit is rebased, from the root.
    Rebase {
        upstream: Option<String>,
        options: RebaseOptions,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntegrationOutcome {
    Updated,
    UpToDate,
    Conflicts(Vec<String>),
    /// A rebase stopped at a commit that is to be edited.
    Paused,
    /// `--no-commit` left the merge to be committed.
    ReadyToCommit,
    /// `--squash` left the changes to be committed.
    Squashed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrationReport {
    pub outcome: IntegrationOutcome,
    pub from: Option<String>,
    pub to: Option<String>,
    pub commits: usize,
    pub files: usize,
    /// Where the local changes could not be put back. Git keeps them in a stash as well.
    pub restore_conflicts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteEdit {
    Add {
        name: String,
        url: String,
    },
    Remove {
        name: String,
    },
    Change {
        name: String,
        new_name: String,
        /// `None` keeps the address.
        url: Option<String>,
    },
}

fn argument(value: &str) -> Result<String> {
    let value = value.trim();
    ensure!(
        !value.is_empty() && !value.starts_with('-'),
        "Invalid argument '{value}'"
    );
    Ok(value.to_string())
}

fn merge_flags(options: &MergeOptions) -> Result<Vec<String>> {
    ensure!(
        !(options.no_ff && options.ff_only)
            && !(options.squash && (options.no_ff || options.ff_only)),
        "--no-ff, --ff-only and --squash exclude each other"
    );
    Ok([
        (options.no_ff, "--no-ff"),
        (options.ff_only, "--ff-only"),
        (options.squash, "--squash"),
        (options.no_commit, "--no-commit"),
        (options.no_verify, "--no-verify"),
    ]
    .into_iter()
    .filter(|(is_set, _)| *is_set)
    .map(|(_, flag)| flag.to_string())
    .collect())
}

impl IntegrationCommand {
    pub fn arguments(&self) -> Result<Vec<String>> {
        let words = |words: &[&str]| {
            words
                .iter()
                .map(|word| word.to_string())
                .collect::<Vec<_>>()
        };
        Ok(match self {
            Self::Update { rebase } => {
                let mut arguments = words(&[
                    "-c",
                    "submodule.recurse=false",
                    "pull",
                    "--progress",
                    "--no-recurse-submodules",
                    "--autostash",
                ]);
                if *rebase {
                    arguments.push("--rebase".into());
                } else {
                    arguments.extend(words(&["--no-rebase", "--ff"]));
                }
                arguments
            }
            Self::UpdateSubmodule { path } => {
                let mut arguments = words(&["submodule", "update", "--progress", "--init", "--"]);
                arguments.push(argument(path)?);
                arguments
            }
            Self::Pull {
                remote,
                branch,
                rebase,
                options,
            } => {
                let mut arguments = words(&["pull", "--progress", "--autostash"]);
                let flags = merge_flags(options)?;
                if *rebase {
                    ensure!(
                        !(options.no_ff || options.ff_only || options.squash || options.no_commit),
                        "--rebase cannot be combined with merge options"
                    );
                    arguments.push("--rebase".into());
                }
                arguments.extend(flags);
                arguments.push(argument(remote)?);
                arguments.push(argument(branch)?);
                arguments
            }
            Self::Merge { branch, options } => {
                let mut arguments = words(&["merge", "--autostash"]);
                arguments.extend(merge_flags(options)?);
                if options.allow_unrelated_histories {
                    arguments.push("--allow-unrelated-histories".into());
                }
                match options.message.as_deref().map(str::trim) {
                    Some(message) if !message.is_empty() => {
                        arguments.extend(["-m".into(), message.to_string()])
                    }
                    _ => arguments.push("--no-edit".into()),
                }
                arguments.push(argument(branch)?);
                arguments
            }
            Self::Rebase { upstream, options } => {
                let mut arguments = words(&["rebase", "--autostash"]);
                for (is_set, flag) in [
                    (options.rebase_merges, "--rebase-merges"),
                    (options.keep_empty, "--keep-empty"),
                    (options.update_refs, "--update-refs"),
                    (options.autosquash == Some(true), "--autosquash"),
                    (options.autosquash == Some(false), "--no-autosquash"),
                ] {
                    if is_set {
                        arguments.push(flag.into());
                    }
                }
                if let Some(onto) = &options.onto {
                    arguments.extend(["--onto".into(), argument(onto)?]);
                }
                match upstream {
                    Some(upstream) => arguments.push(argument(upstream)?),
                    None => arguments.push("--root".into()),
                }
                if let Some(branch) = &options.branch {
                    arguments.push(argument(branch)?);
                }
                arguments
            }
        })
    }

    pub fn needs_remote(&self) -> bool {
        matches!(
            self,
            Self::Update { .. } | Self::UpdateSubmodule { .. } | Self::Pull { .. }
        )
    }

    /// The command as it is shown while it runs. It names no address.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Update { .. } | Self::Pull { .. } => "git pull",
            Self::UpdateSubmodule { .. } => "git submodule update",
            Self::Merge { .. } => "git merge",
            Self::Rebase { .. } => "git rebase",
        }
    }
}

async fn revision(git: &GitBinary, name: &str) -> Option<String> {
    git.run(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{name}^{{commit}}"),
    ])
    .await
    .ok()
}

/// What has to be known about the repository before the command runs.
pub(crate) struct Preparation {
    from: Option<String>,
    submodule: Option<String>,
}

pub(crate) async fn prepare(
    git: &GitBinary,
    git_dir: &Path,
    command: &IntegrationCommand,
) -> Result<Preparation> {
    if let Some(current) = operation::operation_in_progress(git, git_dir).await {
        bail!(Refusal(format!(
            "Finish or abort the current git {} first",
            current.kind.command()
        )));
    }
    if !operation::unmerged_paths(git).await?.is_empty() {
        bail!(Refusal("Resolve the conflicts first".into()));
    }
    let rebased = match command {
        IntegrationCommand::Rebase { options, .. } => options.branch.as_deref(),
        _ => None,
    };
    let from = match rebased {
        Some(branch) => revision(git, &format!("refs/heads/{branch}")).await,
        None => revision(git, "HEAD").await,
    };
    let submodule = match command {
        IntegrationCommand::UpdateSubmodule { path } => {
            let entry = git.run(&["ls-files", "--stage", "--", path]).await?;
            if !entry.starts_with("160000 ") {
                bail!(Refusal(format!(
                    "HEAD is detached in '{path}', which is not a submodule. Check out a branch first"
                )));
            }
            Some(path.clone())
        }
        _ => None,
    };
    Ok(Preparation { from, submodule })
}

/// Turns the result of the command into what it did. A command that stopped at conflicts has not
/// failed.
pub(crate) async fn report(
    git: &GitBinary,
    git_dir: &Path,
    command: &IntegrationCommand,
    preparation: Preparation,
    result: Result<()>,
) -> Result<IntegrationReport> {
    let unmerged = operation::unmerged_paths(git).await?;
    let current = operation::operation_in_progress(git, git_dir)
        .await
        .map(|operation| operation.kind);
    let mut report = IntegrationReport {
        outcome: IntegrationOutcome::UpToDate,
        from: preparation.from,
        to: None,
        commits: 0,
        files: 0,
        restore_conflicts: Vec::new(),
    };
    if let Err(error) = result {
        if unmerged.is_empty() {
            return Err(error);
        }
        report.outcome = IntegrationOutcome::Conflicts(unmerged);
        return Ok(report);
    }
    // For a submodule it is the commit of the submodule that moved.
    if let Some(path) = preparation.submodule {
        let recorded = git.run(&["ls-files", "--stage", "--", &path]).await?;
        let recorded = recorded.split_whitespace().nth(1).map(str::to_string);
        let checked_out = git.run(&["-C", &path, "rev-parse", "HEAD"]).await.ok();
        if recorded == checked_out {
            report.outcome = IntegrationOutcome::Updated;
        }
        report.from = None;
        return Ok(report);
    }
    report.to = revision(git, "HEAD").await;
    let is_squash = matches!(
        command,
        IntegrationCommand::Merge { options, .. } | IntegrationCommand::Pull { options, .. }
            if options.squash
    );
    report.outcome = match current {
        Some(OperationKind::Merge) if unmerged.is_empty() => IntegrationOutcome::ReadyToCommit,
        Some(OperationKind::Rebase) if unmerged.is_empty() => IntegrationOutcome::Paused,
        Some(_) => IntegrationOutcome::Conflicts(unmerged.clone()),
        None if is_squash && git_dir.join("SQUASH_MSG").exists() => IntegrationOutcome::Squashed,
        None if report.from == report.to => IntegrationOutcome::UpToDate,
        None => IntegrationOutcome::Updated,
    };
    if current.is_none() {
        report.restore_conflicts = unmerged;
    }
    if report.outcome == IntegrationOutcome::Updated
        && let (Some(from), Some(to)) = (&report.from, &report.to)
    {
        let range = format!("{from}..{to}");
        report.commits = git.run(&["rev-list", "--count", &range]).await?.parse()?;
        report.files = operation::changed_paths(git, &[from, to]).await?.len();
    }
    Ok(report)
}

/// A revision that names a commit, and how it stands to HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundCommit {
    /// HEAD already has all of it.
    pub is_merged: bool,
    /// The oldest commit that HEAD has and it does not, if HEAD is built on it.
    pub first_after: Option<String>,
}

pub(crate) async fn find_commit(git: &GitBinary, name: &str) -> Result<Option<FoundCommit>> {
    let Ok(name) = argument(name) else {
        return Ok(None);
    };
    let Some(commit) = revision(git, &name).await else {
        return Ok(None);
    };
    let Some(head) = revision(git, "HEAD").await else {
        return Ok(Some(FoundCommit {
            is_merged: false,
            first_after: None,
        }));
    };
    let base = git.run(&["merge-base", &commit, &head]).await.ok();
    let is_built_on_it = base.as_deref() == Some(commit.as_str());
    let first_after = if is_built_on_it {
        git.run(&["rev-list", "--reverse", &format!("{commit}..{head}")])
            .await?
            .lines()
            .next()
            .map(str::to_string)
    } else {
        None
    };
    Ok(Some(FoundCommit {
        is_merged: is_built_on_it,
        first_after,
    }))
}

pub(crate) async fn edit_remote(git: &GitBinary, edit: &RemoteEdit) -> Result<()> {
    match edit {
        RemoteEdit::Add { name, url } => {
            git.run(&["remote", "add", "--", &argument(name)?, &argument(url)?])
                .await?;
        }
        RemoteEdit::Remove { name } => {
            git.run(&["remote", "remove", &argument(name)?]).await?;
        }
        RemoteEdit::Change {
            name,
            new_name,
            url,
        } => {
            let (name, new_name) = (argument(name)?, argument(new_name)?);
            let url = url.as_deref().map(argument).transpose()?;
            if name != new_name {
                git.run(&["remote", "rename", &name, &new_name]).await?;
            }
            if let Some(url) = url {
                git.run(&["remote", "set-url", "--", &new_name, &url])
                    .await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(command: IntegrationCommand) -> Result<String> {
        Ok(command.arguments()?.join(" "))
    }

    #[test]
    fn the_options_make_the_command_line() -> Result<()> {
        let options = MergeOptions {
            no_ff: true,
            no_verify: true,
            allow_unrelated_histories: true,
            message: Some(" Join them ".into()),
            ..Default::default()
        };
        assert_eq!(
            arguments(IntegrationCommand::Merge {
                branch: "refs/heads/dev".into(),
                options: options.clone(),
            })?,
            "merge --autostash --no-ff --no-verify --allow-unrelated-histories -m Join them \
             refs/heads/dev"
        );
        assert_eq!(
            arguments(IntegrationCommand::Rebase {
                upstream: None,
                options: RebaseOptions {
                    onto: Some("main".into()),
                    branch: Some("topic".into()),
                    update_refs: true,
                    autosquash: Some(false),
                    ..Default::default()
                },
            })?,
            "rebase --autostash --update-refs --no-autosquash --onto main --root topic"
        );
        assert_eq!(
            arguments(IntegrationCommand::Pull {
                remote: "origin".into(),
                branch: "main".into(),
                rebase: true,
                options: MergeOptions::default(),
            })?,
            "pull --progress --autostash --rebase origin main"
        );
        assert!(
            arguments(IntegrationCommand::Pull {
                remote: "origin".into(),
                branch: "main".into(),
                rebase: true,
                options,
            })
            .is_err()
        );
        assert!(
            arguments(IntegrationCommand::Merge {
                branch: "--quit".into(),
                options: MergeOptions::default(),
            })
            .is_err()
        );
        assert!(
            arguments(IntegrationCommand::Merge {
                branch: "dev".into(),
                options: MergeOptions {
                    ff_only: true,
                    squash: true,
                    ..Default::default()
                },
            })
            .is_err()
        );
        Ok(())
    }
}
