use crate::rebase;
use crate::repository::{GitBinary, LITERAL_PATHSPECS, RepoPath};
use crate::{REBASE_APPLY_DIR, REBASE_MERGE_DIR, REFTABLE_DIR, SEQUENCER_DIR};
use anyhow::{Context as _, Result, bail};
use collections::{HashMap, HashSet};
use futures::AsyncWriteExt as _;
use gpui::SharedString;
use std::path::Path;
use util::command::Stdio;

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

/// Why something was not even tried, in words for the user.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Refusal(pub String);

/// What is done with a commit of the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitOperation {
    CherryPick,
    Revert,
    /// Takes back the latest commit and leaves its changes staged.
    Undo,
    /// Removes the commit and its changes from the current branch.
    Drop,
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
    pub(crate) fn command(self) -> &'static str {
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

pub(crate) async fn unmerged_paths(git: &GitBinary) -> Result<Vec<String>> {
    let unmerged = paths(git, &["diff", "--name-only", "--diff-filter=U", "-z"]).await?;
    let mut unmerged = unmerged.into_iter().collect::<Vec<_>>();
    unmerged.sort();
    Ok(unmerged)
}

/// Compares with the index, or with `revision` if there is one.
pub(crate) async fn changed_paths(git: &GitBinary, arguments: &[&str]) -> Result<HashSet<String>> {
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
        rebase::clean_up(git_dir)?;
        return Ok(OperationOutcome::Finished { skipped });
    }
    while result.is_err() && is_stopped_at_empty_commit(git, git_dir, expected).await? {
        skipped += 1;
        result = git
            .run(&[expected.command(), OperationControl::Skip.flag()])
            .await;
    }
    let outcome = outcome(git, git_dir, expected, result, skipped).await?;
    if matches!(outcome, OperationOutcome::Finished { .. }) {
        rebase::clean_up(git_dir)?;
    }
    Ok(outcome)
}

pub(crate) async fn outcome(
    git: &GitBinary,
    git_dir: &Path,
    kind: OperationKind,
    result: Result<String>,
    skipped: usize,
) -> Result<OperationOutcome> {
    if let Err(error) = result {
        let unmerged = unmerged_paths(git).await?;
        if unmerged.is_empty() {
            return Err(error);
        }
        return Ok(OperationOutcome::Conflicts(unmerged));
    }
    let current = operation_in_progress(git, git_dir).await;
    if current.is_some_and(|operation| operation.kind == kind) {
        return Ok(OperationOutcome::Paused);
    }
    Ok(OperationOutcome::Finished { skipped })
}

pub(crate) async fn run_commit_operation(
    git: GitBinary,
    mut environment: HashMap<String, String>,
    git_dir: &Path,
    operation: CommitOperation,
    commit: &str,
) -> Result<OperationOutcome> {
    if let Some(current) = operation_in_progress(&git, git_dir).await {
        bail!(Refusal(format!(
            "Finish or abort the current git {} first",
            current.kind.command()
        )));
    }
    match operation {
        CommitOperation::CherryPick => {
            apply_commit(&git, git_dir, OperationKind::CherryPick, commit).await
        }
        CommitOperation::Revert => apply_commit(&git, git_dir, OperationKind::Revert, commit).await,
        CommitOperation::Undo => undo_commit(&git, commit).await,
        CommitOperation::Drop => {
            let todo_file = git_dir.join(format!("drop-{commit}"));
            std::fs::write(&todo_file, plan_without(&git, commit).await?)?;
            let editor = format!("cp {}", quote_for_shell(&todo_file));
            environment.insert("GIT_SEQUENCE_EDITOR".into(), editor);
            let outcome = drop_commit(&git.envs(environment), git_dir, commit).await;
            std::fs::remove_file(&todo_file)?;
            outcome
        }
    }
}

/// Picks or reverts several commits in the given order, with one command of Git, so that it
/// goes on with the remaining ones after a conflict.
pub(crate) async fn apply_commits(
    git: &GitBinary,
    git_dir: &Path,
    operation: CommitOperation,
    commits: &[String],
) -> Result<OperationOutcome> {
    if let Some(current) = operation_in_progress(git, git_dir).await {
        bail!(Refusal(format!(
            "Finish or abort the current git {} first",
            current.kind.command()
        )));
    }
    let (kind, mut arguments) = match operation {
        CommitOperation::CherryPick => (OperationKind::CherryPick, vec!["cherry-pick"]),
        CommitOperation::Revert => (OperationKind::Revert, vec!["revert", "--no-edit"]),
        CommitOperation::Undo | CommitOperation::Drop => {
            bail!("only cherry-pick and revert take several commits")
        }
    };
    arguments.extend(commits.iter().map(String::as_str));
    let mut result = git.run(&arguments).await;
    let mut skipped = 0;
    while result.is_err() && is_stopped_at_empty_commit(git, git_dir, kind).await? {
        skipped += 1;
        result = git
            .run(&[kind.command(), OperationControl::Skip.flag()])
            .await;
    }
    outcome(git, git_dir, kind, result, skipped).await
}

async fn apply_commit(
    git: &GitBinary,
    git_dir: &Path,
    kind: OperationKind,
    commit: &str,
) -> Result<OperationOutcome> {
    let mut arguments = vec![kind.command()];
    if kind == OperationKind::Revert {
        arguments.push("--no-edit");
    }
    arguments.push(commit);
    let head = git.run(&["rev-parse", "HEAD"]).await?;
    let mut result = git.run(&arguments).await;
    let mut skipped = 0;
    if let Err(error) = &result {
        let error = error.to_string();
        let is_empty = [
            "nothing to commit",
            "nothing added to commit",
            "no changes added to commit",
            "is now empty",
        ]
        .iter()
        .any(|text| error.contains(text))
            && unmerged_paths(git).await?.is_empty()
            && changed_paths(git, &["--cached"]).await?.is_empty()
            && git.run(&["rev-parse", "HEAD"]).await? == head;
        if is_empty {
            skipped = 1;
            // An empty revert is over already, while an empty pick waits for the user.
            result = if stopped_commit(git, git_dir, kind).await.is_some() {
                git.run(&[kind.command(), OperationControl::Skip.flag()])
                    .await
            } else {
                Ok(String::new())
            };
        }
    }
    outcome(git, git_dir, kind, result, skipped).await
}

async fn undo_commit(git: &GitBinary, commit: &str) -> Result<OperationOutcome> {
    let latest = git
        .run(&["rev-list", "--parents", "--max-count=1", "HEAD"])
        .await?;
    let mut ids = latest.split_whitespace();
    if ids.next() != Some(commit) {
        bail!(Refusal(
            "Undo Commit is available only for the latest commit of the current branch".into()
        ));
    }
    match ids.count() {
        0 => {
            git.run(&["symbolic-ref", "--quiet", "HEAD"])
                .await
                .map_err(|_| {
                    Refusal("The initial commit cannot be undone on a detached HEAD".into())
                })?;
            // The branch is left without a commit, and all files stay staged.
            git.run(&["update-ref", "-d", "HEAD", commit]).await?;
        }
        1 => {
            git.run(&["reset", "--quiet", "--soft", "HEAD~1", "--"])
                .await?;
        }
        _ => bail!(Refusal(
            "A merge commit cannot be undone; use Reset Current Branch to Here on its parent \
             instead"
                .into()
        )),
    }
    Ok(OperationOutcome::Finished { skipped: 0 })
}

/// The steps of a rebase that leaves out `commit`.
async fn plan_without(git: &GitBinary, commit: &str) -> Result<String> {
    let base = first_parent(git, commit).await?;
    let range = base
        .as_ref()
        .map_or_else(|| "HEAD".to_string(), |base| format!("{base}..HEAD"));
    let history = git
        .run(&[
            "rev-list",
            "--reverse",
            "--topo-order",
            "--parents",
            range.as_str(),
        ])
        .await?;
    let mut todo = String::new();
    let mut is_found = false;
    let mut kept = 0;
    for line in history.lines() {
        let mut ids = line.split_whitespace();
        let Some(id) = ids.next() else {
            continue;
        };
        if ids.count() > 1 {
            bail!(Refusal(
                "A commit cannot be dropped if it or a later commit is a merge".into()
            ));
        }
        let verb = if id == commit {
            is_found = true;
            "drop"
        } else {
            kept += 1;
            "pick"
        };
        todo.push_str(&format!("{verb} {id}\n"));
    }
    if !is_found {
        bail!(Refusal("The commit is not in the current branch".into()));
    }
    if base.is_none() && kept == 0 {
        bail!(Refusal("It is the only commit of the branch".into()));
    }
    Ok(todo)
}

pub(crate) async fn first_parent(git: &GitBinary, commit: &str) -> Result<Option<String>> {
    let commit_and_parents = git
        .run(&["rev-list", "--parents", "--max-count=1", commit])
        .await?;
    Ok(commit_and_parents
        .split_whitespace()
        .nth(1)
        .map(str::to_string))
}

/// The environment of `git` replaces the steps of the rebase.
async fn drop_commit(git: &GitBinary, git_dir: &Path, commit: &str) -> Result<OperationOutcome> {
    let base = first_parent(git, commit).await?;
    let mut arguments = vec!["rebase", "--interactive", "--no-autosquash", "--empty=drop"];
    // Git would bring back staged changes as unstaged ones, so it had better refuse then.
    if changed_paths(git, &["--cached"]).await?.is_empty() {
        arguments.push("--autostash");
    }
    arguments.push(base.as_deref().unwrap_or("--root"));
    let result = git.run(&arguments).await;
    if result.is_ok() {
        // The local changes that were put aside may not fit any more.
        let unmerged = unmerged_paths(git).await?;
        if !unmerged.is_empty() {
            return Ok(OperationOutcome::Conflicts(unmerged));
        }
    }
    outcome(git, git_dir, OperationKind::Rebase, result, 0).await
}

/// A commit as Git stores it.
struct CommitObject {
    headers: String,
    message: Vec<u8>,
}

impl CommitObject {
    async fn read(git: &GitBinary, id: &str) -> Result<Self> {
        // The message may be in another encoding than UTF-8.
        let output = git
            .build_command(&["cat-file", "commit", id])
            .output()
            .await?;
        let end = output
            .stdout
            .windows(2)
            .position(|bytes| bytes == b"\n\n")
            .filter(|_| output.status.success());
        let Some((headers, message)) = end.and_then(|end| output.stdout.split_at_checked(end))
        else {
            bail!("git cat-file: cannot read commit {id}");
        };
        Ok(Self {
            headers: String::from_utf8_lossy(headers).into_owned(),
            message: message.get(2..).unwrap_or_default().to_vec(),
        })
    }

    fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers
            .lines()
            .filter_map(move |line| line.strip_prefix(name)?.strip_prefix(' '))
    }

    fn value<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        self.values(name).next()
    }

    /// Stores the commit with other parents, and returns its id.
    async fn write(&self, git: &GitBinary, parents: &[String]) -> Result<String> {
        let (Some(tree), Some(author)) = (self.value("tree"), self.value("author")) else {
            bail!("git cat-file: the commit has no tree or no author");
        };
        let (name, rest) = author.split_once(" <").unwrap_or((author, ""));
        let (email, date) = rest.split_once("> ").unwrap_or((rest, ""));
        let encoding = self.value("encoding").unwrap_or("UTF-8");
        let mut command = git.build_command_with_config(
            &[("i18n.commitEncoding", encoding)],
            &["commit-tree", tree],
        );
        for parent in parents {
            command.args(["-p", parent]);
        }
        let mut process = command
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_AUTHOR_DATE", date)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = process
            .stdin
            .take()
            .context("git commit-tree process has no stdin")?;
        stdin.write_all(&self.message).await?;
        drop(stdin);
        let output = process.output().await?;
        anyhow::ensure!(
            output.status.success(),
            "git commit-tree: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }
}

/// Changes the message of a commit of the current branch. The commits after it are stored again
/// with their files unchanged, so neither the index nor the files on disk are touched.
pub(crate) async fn reword_commit(
    git: &GitBinary,
    git_dir: &Path,
    commit: &str,
    message: &str,
) -> Result<()> {
    if let Some(current) = operation_in_progress(git, git_dir).await {
        bail!(Refusal(format!(
            "Finish or abort the current git {} first",
            current.kind.command()
        )));
    }
    let message = message.trim();
    if message.is_empty() {
        bail!(Refusal("The commit message is empty".into()));
    }
    let head = git.run(&["rev-parse", "HEAD"]).await?;
    if !is_contained(git, commit, &head).await? {
        bail!(Refusal("The commit is not in the current branch".into()));
    }
    // Fails on a detached HEAD, which is moved itself then.
    let reference = git
        .run(&["symbolic-ref", "--quiet", "HEAD"])
        .await
        .unwrap_or_else(|_| "HEAD".to_string());
    let later = git
        .run(&[
            "rev-list",
            "--reverse",
            "--topo-order",
            "--ancestry-path",
            &format!("{commit}..{head}"),
        ])
        .await?;

    let mut replacements = HashMap::default();
    for id in std::iter::once(commit).chain(later.lines()) {
        let mut object = CommitObject::read(git, id).await?;
        if id == commit {
            object.message = format!("{message}\n").into_bytes();
            object.headers = object
                .headers
                .lines()
                .filter(|line| !line.starts_with("encoding "))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let parents = object
            .values("parent")
            .map(|parent| {
                replacements
                    .get(parent)
                    .cloned()
                    .unwrap_or_else(|| parent.to_string())
            })
            .collect::<Vec<_>>();
        let replacement = object.write(git, &parents).await?;
        replacements.insert(id.to_string(), replacement);
    }
    let Some(new_head) = replacements.get(&head) else {
        bail!("the last commit of the branch was not rewritten");
    };
    // The old value makes Git refuse if the branch has moved in the meantime.
    git.run(&[
        "update-ref",
        "--no-deref",
        "-m",
        &format!("reword: {}", message.lines().next().unwrap_or_default()),
        &reference,
        new_head,
        &head,
    ])
    .await?;
    Ok(())
}

/// Git runs its editor with a POSIX shell, on Windows too.
pub(crate) fn quote_for_shell(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    format!("'{}'", path.replace('\'', "'\\''"))
}

/// The changes of `commits`, which come newest first, as one patch. A merge is compared with its
/// first parent. In reverse the patch takes the changes back, the newest ones first.
pub(crate) async fn commits_patch(
    git: &GitBinary,
    commits: &[String],
    reverse: bool,
) -> Result<Vec<u8>> {
    let mut patch = Vec::new();
    let mut ordered = commits.iter().collect::<Vec<_>>();
    if !reverse {
        ordered.reverse();
    }
    for commit in ordered {
        let parent = first_parent(git, commit).await?;
        let mut arguments = vec![
            "diff-tree",
            "-p",
            "--binary",
            "--full-index",
            "-M",
            "--no-commit-id",
        ];
        if reverse {
            arguments.push("-R");
        }
        match &parent {
            Some(parent) => arguments.push(parent),
            None => arguments.push("--root"),
        }
        arguments.push(commit);
        // The files in a patch need not be text in Unicode.
        let output = git.build_command(&arguments).output().await?;
        anyhow::ensure!(
            output.status.success(),
            "git diff-tree: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        patch.extend(output.stdout);
    }
    if patch.is_empty() {
        bail!(Refusal("No changes to create a patch from".into()));
    }
    Ok(patch)
}

pub(crate) async fn revision_files(git: &GitBinary, commit: &str) -> Result<Vec<RepoPath>> {
    let files = git
        .run_raw(&["ls-tree", "-r", "-z", "--full-tree", "--name-only", commit])
        .await?;
    files
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(RepoPath::new)
        .collect()
}

/// The branches of remotes, such as `origin/main`, that contain `commit`.
pub(crate) async fn remote_branches_containing(
    git: &GitBinary,
    commit: &str,
) -> Result<Vec<SharedString>> {
    let references = git
        .run(&[
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            commit,
            "refs/remotes/",
        ])
        .await?;
    Ok(references
        .lines()
        .filter(|name| !name.ends_with("/HEAD"))
        .filter_map(|name| name.strip_prefix("refs/remotes/"))
        .map(|name| SharedString::from(name.to_string()))
        .collect())
}

/// Whether `commit` is `revision` or one of its ancestors.
pub(crate) async fn is_contained(git: &GitBinary, commit: &str, revision: &str) -> Result<bool> {
    let missing = git
        .run(&["rev-list", "--max-count=1", commit, "--not", revision])
        .await?;
    Ok(missing.trim().is_empty())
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
