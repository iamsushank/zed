//! Interactive rebase of the current branch from a plan, without an editor, and the plan itself.

use crate::operation::{self, OperationKind, OperationOutcome, Refusal};
use crate::repository::GitBinary;
use anyhow::{Context as _, Result, bail};
use collections::{HashMap, HashSet};
use gpui::SharedString;
use std::path::{Path, PathBuf};

/// Holds the steps and the new messages of a rebase, for as long as it is not over.
const WORK_DIRECTORY: &str = "oneide-rebase";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword,
    /// Stops after the commit, for it to be changed.
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    pub fn joins_previous(self) -> bool {
        matches!(self, Self::Squash | Self::Fixup)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseStep {
    pub commit: String,
    pub action: RebaseAction,
    /// The message the commit is to have after this step.
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseCommit {
    pub sha: SharedString,
    pub author_name: SharedString,
    pub message: SharedString,
}

impl RebaseCommit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}

/// The commits of the current branch from one of them up to its tip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseRange {
    /// The full name of the branch, unless HEAD is detached.
    pub branch: Option<String>,
    /// The parent of the oldest commit, which is missing for the first commit of a history.
    pub base: Option<String>,
    /// Oldest first.
    pub commits: Vec<RebaseCommit>,
}

impl RebaseRange {
    pub fn head(&self) -> Option<&str> {
        self.commits.last().map(|commit| commit.sha.as_ref())
    }

    /// Every commit is kept as it is, except that `selected` are removed.
    pub fn drop_steps(&self, selected: &HashSet<String>) -> Vec<RebaseStep> {
        self.commits
            .iter()
            .map(|commit| {
                let action = if selected.contains(commit.sha.as_ref()) {
                    RebaseAction::Drop
                } else {
                    RebaseAction::Pick
                };
                step(commit, action, None)
            })
            .collect()
    }

    /// `selected` become one commit at the place of the oldest of them. The others keep their
    /// order.
    pub fn squash_steps(&self, selected: &HashSet<String>, message: &str) -> Vec<RebaseStep> {
        let is_selected = |commit: &&RebaseCommit| selected.contains(commit.sha.as_ref());
        let first = self
            .commits
            .iter()
            .position(|commit| selected.contains(commit.sha.as_ref()))
            .unwrap_or_default();
        let joined = self.commits.iter().filter(is_selected).collect::<Vec<_>>();
        let last = joined.len().saturating_sub(1);
        let older = self
            .commits
            .iter()
            .take(first)
            .map(|commit| step(commit, RebaseAction::Pick, None));
        let squashed = joined.iter().enumerate().map(|(index, commit)| {
            let action = if index == 0 {
                RebaseAction::Pick
            } else {
                RebaseAction::Squash
            };
            let message = (index == last && index > 0).then(|| message.trim().to_string());
            step(commit, action, message)
        });
        let newer = self
            .commits
            .iter()
            .skip(first + 1)
            .filter(|commit| !is_selected(commit))
            .map(|commit| step(commit, RebaseAction::Pick, None));
        older.chain(squashed).chain(newer).collect()
    }

    /// The message proposed for squashing `selected`.
    pub fn combined_message(&self, selected: &HashSet<String>) -> String {
        combined_message(
            self.commits
                .iter()
                .filter(|commit| selected.contains(commit.sha.as_ref()))
                .map(|commit| commit.message.to_string()),
        )
    }
}

fn step(commit: &RebaseCommit, action: RebaseAction, message: Option<String>) -> RebaseStep {
    RebaseStep {
        commit: commit.sha.to_string(),
        action,
        message,
    }
}

/// The commit that `subject` asks to be joined to, and how.
fn autosquash_target(subject: &str) -> Option<(RebaseAction, &str)> {
    if let Some(target) = subject.strip_prefix("fixup! ") {
        Some((RebaseAction::Fixup, target.trim()))
    } else {
        let target = subject.strip_prefix("squash! ")?;
        Some((RebaseAction::Squash, target.trim()))
    }
}

fn combined_message(messages: impl IntoIterator<Item = String>) -> String {
    let messages = messages.into_iter().collect::<Vec<_>>();
    let subjects = messages
        .iter()
        .map(|message| message.lines().next().unwrap_or_default())
        .collect::<HashSet<_>>();
    let mut combined: Vec<&str> = Vec::new();
    for message in &messages {
        let subject = message.lines().next().unwrap_or_default();
        // The line that only says which commit this one belongs to is of no use afterwards.
        let is_marker =
            autosquash_target(subject).is_some_and(|(_, target)| subjects.contains(target));
        let text = if is_marker {
            message.split_once('\n').map_or("", |(_, body)| body)
        } else {
            message.as_str()
        }
        .trim();
        if !text.is_empty() && !combined.contains(&text) {
            combined.push(text);
        }
    }
    combined.join("\n\n\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub commit: RebaseCommit,
    pub action: RebaseAction,
    /// The new message, which only counts for a reworded commit.
    pub message: String,
}

impl PlanRow {
    fn with_action(&self, action: RebaseAction) -> Self {
        Self {
            action,
            ..self.clone()
        }
    }
}

/// Picks every commit, and moves `fixup!` and `squash!` commits behind the ones they name.
pub fn initial_plan(commits: &[RebaseCommit]) -> Vec<PlanRow> {
    let target_of = |index: usize| {
        let (action, subject) = autosquash_target(commits.get(index)?.subject())?;
        let target = commits.iter().take(index).position(|target| {
            target.subject() == subject || (subject.len() >= 4 && target.sha.starts_with(subject))
        })?;
        Some((target, action))
    };
    let mut joined: HashMap<usize, Vec<(usize, RebaseAction)>> = HashMap::default();
    let mut moved = HashSet::default();
    for index in 0..commits.len() {
        let Some((mut root, action)) = target_of(index) else {
            continue;
        };
        // A fixup of a fixup belongs to the commit that both are about.
        while let Some((next, _)) = target_of(root) {
            root = next;
        }
        joined.entry(root).or_default().push((index, action));
        moved.insert(index);
    }
    let row = |commit: &RebaseCommit, action| PlanRow {
        commit: commit.clone(),
        action,
        message: commit.message.to_string(),
    };
    let mut rows = Vec::with_capacity(commits.len());
    for (index, commit) in commits.iter().enumerate() {
        if moved.contains(&index) {
            continue;
        }
        rows.push(row(commit, RebaseAction::Pick));
        for (child, action) in joined.remove(&index).unwrap_or_default() {
            if let Some(commit) = commits.get(child) {
                rows.push(row(commit, action));
            }
        }
    }
    rows
}

/// For each row, the row whose commit it ends up in.
pub fn plan_roots(rows: &[PlanRow]) -> Vec<usize> {
    let mut last_kept = None;
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            if row.action == RebaseAction::Drop {
                return index;
            }
            if !row.action.joins_previous() {
                last_kept = Some(index);
            }
            last_kept.unwrap_or(index)
        })
        .collect()
}

/// Changes the action of the selected commits, without handing commits that were joined to one
/// of them over to another commit.
pub fn set_plan_action(
    rows: &[PlanRow],
    selected: &HashSet<SharedString>,
    action: RebaseAction,
) -> Vec<PlanRow> {
    let is_selected = |row: &PlanRow| selected.contains(&row.commit.sha);
    if action.joins_previous() {
        return rows
            .iter()
            .map(|row| {
                if is_selected(row) {
                    row.with_action(action)
                } else {
                    row.clone()
                }
            })
            .collect();
    }
    let roots = plan_roots(rows);
    let mut remaining = Vec::with_capacity(rows.len());
    let mut detached: HashMap<usize, Vec<PlanRow>> = HashMap::default();
    for (index, (row, &root)) in rows.iter().zip(&roots).enumerate() {
        let is_root_selected = rows.get(root).is_some_and(is_selected);
        if action == RebaseAction::Drop && is_root_selected {
            remaining.push((root, row.with_action(action)));
        } else if !is_selected(row) {
            remaining.push((root, row.clone()));
        } else if root == index {
            remaining.push((root, row.with_action(action)));
        } else {
            detached
                .entry(root)
                .or_default()
                .push(row.with_action(action));
        }
    }
    let last = remaining
        .iter()
        .enumerate()
        .map(|(index, (root, _))| (*root, index))
        .collect::<HashMap<_, _>>();
    let mut result = Vec::with_capacity(rows.len());
    for (index, (root, row)) in remaining.into_iter().enumerate() {
        result.push(row);
        if last.get(&root) == Some(&index) {
            result.extend(detached.remove(&root).unwrap_or_default());
        }
    }
    result
}

/// Joins the selected commits to the oldest of them. Returns the rows and, for a squash, the
/// commit whose message is to be checked by the user.
pub fn combine_plan_rows(
    rows: &[PlanRow],
    selected: &HashSet<SharedString>,
    action: RebaseAction,
) -> (Vec<PlanRow>, Option<SharedString>) {
    let unchanged = || (rows.to_vec(), None);
    if selected.len() < 2 || !action.joins_previous() {
        return unchanged();
    }
    let roots = plan_roots(rows);
    let Some(root) = rows
        .iter()
        .position(|row| selected.contains(&row.commit.sha))
        .and_then(|first| roots.get(first).copied())
    else {
        return unchanged();
    };
    let Some(root_sha) = rows.get(root).map(|row| row.commit.sha.clone()) else {
        return unchanged();
    };
    let mut joins = Vec::new();
    let mut result = Vec::new();
    for (row, &parent) in rows.iter().zip(&roots) {
        let is_parent_selected = rows
            .get(parent)
            .is_some_and(|parent| selected.contains(&parent.commit.sha));
        if parent != root && (selected.contains(&row.commit.sha) || is_parent_selected) {
            joins.push(row.clone());
        } else {
            result.push(row.clone());
        }
    }
    if joins.is_empty() {
        return unchanged();
    }
    let Some(target) = result.iter().position(|row| row.commit.sha == root_sha) else {
        return unchanged();
    };
    if let Some(row) = result.get_mut(target)
        && (row.action == RebaseAction::Drop || row.action.joins_previous())
    {
        row.action = RebaseAction::Pick;
    }
    let result_roots = plan_roots(&result);
    let end = result_roots
        .iter()
        .rposition(|&parent| parent == target)
        .unwrap_or(target)
        + 1;
    let older = joins.iter().map(|row| row.with_action(RebaseAction::Fixup));
    result.splice(end..end, older);
    if action == RebaseAction::Fixup {
        return (result, None);
    }

    let own_message = |row: &PlanRow| {
        if row.action == RebaseAction::Reword {
            row.message.clone()
        } else {
            row.commit.message.to_string()
        }
    };
    let messages = result
        .iter()
        .enumerate()
        .take(end)
        .skip(target)
        .filter(|(index, row)| *index == target || row.action == RebaseAction::Squash)
        .map(|(_, row)| own_message(row))
        .chain(joins.iter().map(own_message))
        .collect::<Vec<_>>();
    for row in result.iter_mut().take(end).skip(target + 1) {
        if row.action == RebaseAction::Squash {
            row.action = RebaseAction::Fixup;
        }
    }
    if let Some(row) = result.get_mut(target) {
        row.action = RebaseAction::Reword;
        row.message = combined_message(messages);
    }
    (result, Some(root_sha))
}

/// Swaps each selected element with an unselected neighbor in the direction of `offset`.
fn move_adjacent<T>(items: &mut [T], is_selected: impl Fn(&T) -> bool, offset: isize) {
    for step in 1..items.len() {
        let index = if offset < 0 {
            step
        } else {
            items.len() - 1 - step
        };
        let Some(next) = index.checked_add_signed(offset) else {
            continue;
        };
        if items.get(index).is_some_and(&is_selected)
            && items.get(next).is_some_and(|next| !is_selected(next))
        {
            items.swap(index, next);
        }
    }
}

/// Moves the selected commits up (`offset` -1) or down (1), each together with the commits that
/// are joined to it. A joined commit can leave its group. `None` if nothing can move.
pub fn move_plan_rows(
    rows: &[PlanRow],
    selected: &HashSet<SharedString>,
    offset: isize,
) -> Option<Vec<PlanRow>> {
    let is_selected = |row: &PlanRow| selected.contains(&row.commit.sha);
    let edge = if offset < 0 {
        rows.first()
    } else {
        rows.last()
    };
    if selected.is_empty() || edge.is_none_or(is_selected) {
        return None;
    }
    let roots = plan_roots(rows);
    let mut blocks: Vec<(Vec<PlanRow>, bool)> = Vec::new();
    let mut start = 0;
    while let Some(row) = rows.get(start) {
        let last = roots
            .iter()
            .rposition(|&root| root == start)
            .unwrap_or(start);
        let group = rows.get(start..=last)?;
        start = last + 1;
        if is_selected(row) || group.len() == 1 {
            blocks.push((group.to_vec(), is_selected(row)));
            continue;
        }
        let mut children = group.get(1..)?.to_vec();
        let split = if offset < 0 {
            children
                .iter()
                .position(|child| !is_selected(child))
                .unwrap_or(children.len())
        } else {
            children
                .iter()
                .rposition(|child| !is_selected(child))
                .map_or(0, |index| index + 1)
        };
        let mut rest = children.split_off(split);
        let (moving, mut staying) = if offset < 0 {
            (children, rest)
        } else {
            std::mem::swap(&mut children, &mut rest);
            (children, rest)
        };
        move_adjacent(&mut staying, is_selected, offset);
        let mut kept = vec![row.clone()];
        kept.extend(staying);
        blocks.push((kept, false));
        if !moving.is_empty() {
            let left_group = moving
                .iter()
                .map(|child| child.with_action(RebaseAction::Pick))
                .collect();
            blocks.push((left_group, true));
        }
    }
    let edge = if offset < 0 {
        blocks.first()
    } else {
        blocks.last()
    };
    if edge.is_none_or(|(_, is_moving)| *is_moving) {
        return None;
    }
    move_adjacent(&mut blocks, |(_, is_moving)| *is_moving, offset);
    let result = blocks
        .into_iter()
        .flat_map(|(rows, _)| rows)
        .collect::<Vec<_>>();
    (result != rows).then_some(result)
}

/// Why the rebase cannot be started as planned.
pub fn plan_problem(rows: &[PlanRow]) -> Option<&'static str> {
    let Some(first) = rows.iter().find(|row| row.action != RebaseAction::Drop) else {
        return Some("At least one commit must be kept");
    };
    match first.action {
        RebaseAction::Squash => Some("The first commit cannot be squashed into a previous one"),
        RebaseAction::Fixup => Some("The first commit cannot be fixed up into a previous one"),
        _ => rows
            .iter()
            .any(|row| row.action == RebaseAction::Reword && row.message.trim().is_empty())
            .then_some("A reworded commit needs a message"),
    }
}

/// Whether the plan would leave every commit as it is.
pub fn is_plan_unchanged(rows: &[PlanRow], commits: &[RebaseCommit]) -> bool {
    rows.len() == commits.len()
        && rows.iter().zip(commits).all(|(row, commit)| {
            row.commit.sha == commit.sha
                && (row.action == RebaseAction::Pick
                    || (row.action == RebaseAction::Reword
                        && row.message.trim() == commit.message.trim()))
        })
}

pub fn plan_steps(rows: &[PlanRow]) -> Vec<RebaseStep> {
    let mut steps = rows
        .iter()
        .map(|row| {
            let message =
                (row.action == RebaseAction::Reword).then(|| row.message.trim().to_string());
            step(&row.commit, row.action, message)
        })
        .collect::<Vec<_>>();
    // A new message must come after everything that is joined to its commit, or the messages of
    // the joined commits would be added to it.
    let mut head: Option<usize> = None;
    for index in 0..steps.len() {
        let Some(action) = steps.get(index).map(|step| step.action) else {
            continue;
        };
        if action == RebaseAction::Drop {
            continue;
        }
        if action.joins_previous()
            && let Some(previous) = head.and_then(|head| steps.get_mut(head))
            && let Some(message) = previous.message.take()
        {
            if previous.action == RebaseAction::Reword {
                previous.action = RebaseAction::Pick;
            }
            if let Some(step) = steps.get_mut(index) {
                step.message = Some(message);
            }
        }
        head = Some(index);
    }
    steps
}

/// The commits from the oldest of `selected` up to HEAD, which all have to be in the current
/// branch, without merges.
pub(crate) async fn rebase_range(
    git: &GitBinary,
    git_dir: &Path,
    selected: &[String],
) -> Result<RebaseRange> {
    refuse_during_operation(git, git_dir).await?;
    let not_in_branch = || {
        Refusal(if selected.len() == 1 {
            "The commit is not in the current branch".into()
        } else {
            "All selected commits must be on the current branch".into()
        })
    };
    // In a history without merges this is the oldest of the commits.
    let mut arguments = vec!["merge-base", "--octopus"];
    arguments.extend(selected.iter().map(String::as_str));
    let oldest = git.run(&arguments).await.map_err(|_| not_in_branch())?;
    if !selected.contains(&oldest) || !operation::is_contained(git, &oldest, "HEAD").await? {
        bail!(not_in_branch());
    }
    let base = operation::first_parent(git, &oldest).await?;
    let revisions = base
        .as_ref()
        .map_or_else(|| "HEAD".to_string(), |base| format!("{base}..HEAD"));
    let log = git
        .run_raw(&[
            "log",
            "--reverse",
            "--topo-order",
            "--no-decorate",
            "-z",
            "--format=%H%x00%P%x00%an%x00%B",
            revisions.as_str(),
            "--",
        ])
        .await?;
    let fields = log
        .strip_suffix('\0')
        .unwrap_or(&log)
        .split('\0')
        .collect::<Vec<_>>();
    let mut commits = Vec::new();
    for record in fields.chunks_exact(4) {
        let &[sha, parents, author_name, message] = record else {
            continue;
        };
        if parents.split_whitespace().count() > 1 {
            bail!(Refusal(
                "Interactive rebase is not supported for a range that contains merge commits"
                    .into()
            ));
        }
        commits.push(RebaseCommit {
            sha: sha.to_string().into(),
            author_name: author_name.to_string().into(),
            message: message.trim_end().to_string().into(),
        });
    }
    if !selected
        .iter()
        .all(|sha| commits.iter().any(|commit| commit.sha.as_ref() == sha))
    {
        bail!(not_in_branch());
    }
    Ok(RebaseRange {
        branch: current_branch(git).await,
        base,
        commits,
    })
}

async fn current_branch(git: &GitBinary) -> Option<String> {
    // Fails on a detached HEAD, which has no branch.
    git.run(&["symbolic-ref", "--quiet", "HEAD"]).await.ok()
}

async fn refuse_during_operation(git: &GitBinary, git_dir: &Path) -> Result<()> {
    if let Some(current) = operation::operation_in_progress(git, git_dir).await {
        bail!(Refusal(format!(
            "Finish or abort the current git {} first",
            current.kind.command()
        )));
    }
    Ok(())
}

/// Removes the files of a rebase that is over.
pub(crate) fn clean_up(git_dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(git_dir.join(WORK_DIRECTORY)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).context("removing the files of the rebase")
        }
        _ => Ok(()),
    }
}

fn check_steps(range: &RebaseRange, steps: &[RebaseStep]) -> Result<()> {
    let commits = range
        .commits
        .iter()
        .map(|commit| commit.sha.as_ref())
        .collect::<HashSet<_>>();
    let listed = steps
        .iter()
        .map(|step| step.commit.as_str())
        .collect::<HashSet<_>>();
    if steps.is_empty() || listed.len() != steps.len() || listed != commits {
        bail!(Refusal(
            "The list of commits does not match the commits being rebased".into()
        ));
    }
    let first_kept = steps.iter().find(|step| step.action != RebaseAction::Drop);
    if first_kept.is_some_and(|step| step.action.joins_previous()) {
        bail!(Refusal(
            "The first commit cannot be squashed or fixed up into a previous one".into()
        ));
    }
    if first_kept.is_none() && range.base.is_none() {
        bail!(Refusal(
            "At least one commit of the branch must be kept".into()
        ));
    }
    Ok(())
}

/// Writes the steps for Git, with the messages in files beside them. New messages are set by
/// `exec` lines, so that the rebase also needs no editor when it is continued after a conflict.
fn write_plan(work: &Path, range: &RebaseRange, steps: &[RebaseStep]) -> Result<PathBuf> {
    let message_of = |step: &RebaseStep| {
        step.message
            .as_deref()
            .map(str::trim)
            .filter(|message| {
                !message.is_empty()
                    && !matches!(step.action, RebaseAction::Edit | RebaseAction::Drop)
            })
            .map(str::to_string)
    };
    let first_kept = steps
        .iter()
        .position(|step| step.action != RebaseAction::Drop);
    // The step whose commit a joined one goes into.
    let target_of = |index: usize| {
        steps
            .get(index)
            .filter(|step| step.action.joins_previous())?;
        steps
            .iter()
            .take(index)
            .rposition(|step| !step.action.joins_previous() && step.action != RebaseAction::Drop)
    };
    let recorded = (0..steps.len())
        .filter(|&index| steps.get(index).and_then(message_of).is_some())
        .flat_map(|index| [Some(index), target_of(index)])
        .flatten()
        .collect::<HashSet<_>>();
    let head_before = |index: usize| quote_for_shell(&work.join(format!("head-{index}")));
    let mut todo = String::new();
    for (index, step) in steps.iter().enumerate() {
        if recorded.contains(&index) {
            todo.push_str(&format!(
                "exec git rev-parse HEAD >{}\n",
                head_before(index)
            ));
        }
        let verb = match step.action {
            RebaseAction::Pick | RebaseAction::Reword => "pick",
            RebaseAction::Edit => "edit",
            RebaseAction::Squash => "squash",
            RebaseAction::Fixup => "fixup",
            RebaseAction::Drop => "drop",
        };
        todo.push_str(&format!("{verb} {}\n", step.commit));
        let Some(message) = message_of(step) else {
            continue;
        };
        let next = steps
            .iter()
            .skip(index + 1)
            .find(|step| step.action != RebaseAction::Drop);
        if next.is_some_and(|next| next.action.joins_previous()) {
            bail!(Refusal(
                "A new message belongs on the last commit of the ones that are joined".into()
            ));
        }
        let file = work.join(format!("message-{index}"));
        std::fs::write(&file, format!("{message}\n"))?;
        // After a step that was skipped or came out empty, HEAD is still the commit below.
        let mut is_made = format!(
            "test \"$(git rev-parse HEAD)\" != \"$(cat {})\"",
            head_before(index)
        );
        // When its target was skipped, Git joins the commit to the one below and so replaces
        // that. The first commit of a history never descends from the HEAD before it.
        if let Some(target) =
            target_of(index).filter(|&target| range.base.is_some() || Some(target) != first_kept)
        {
            is_made.push_str(&format!(
                " && git merge-base --is-ancestor \"$(cat {})\" HEAD",
                head_before(target)
            ));
        }
        todo.push_str(&format!(
            "exec if {is_made}; then git commit --amend --allow-empty --no-verify --quiet \
             --cleanup=whitespace -F {}; fi\n",
            quote_for_shell(&file)
        ));
    }
    let todo_file = work.join("todo");
    std::fs::write(&todo_file, todo)?;
    Ok(todo_file)
}

/// Git runs its editor and `exec` lines with a POSIX shell, on Windows too.
fn quote_for_shell(path: &Path) -> String {
    operation::quote_for_shell(path)
}

/// Rewrites the current branch. Refuses if the branch is not what the plan was made for.
pub(crate) async fn interactive_rebase(
    git: GitBinary,
    mut environment: collections::HashMap<String, String>,
    git_dir: &Path,
    range: &RebaseRange,
    steps: &[RebaseStep],
) -> Result<OperationOutcome> {
    refuse_during_operation(&git, git_dir).await?;
    if !operation::unmerged_paths(&git).await?.is_empty() {
        bail!(Refusal("Resolve the conflicts first".into()));
    }
    let head = git.run(&["rev-parse", "HEAD"]).await?;
    if range.head() != Some(head.as_str()) || current_branch(&git).await != range.branch {
        bail!(Refusal(
            "The branch changed while this history rewrite was being prepared".into()
        ));
    }
    check_steps(range, steps)?;
    // Git would bring staged changes back as unstaged ones, so nothing is done with them.
    if !operation::changed_paths(&git, &["--cached"])
        .await?
        .is_empty()
    {
        bail!(Refusal(
            "There are staged changes. Commit, stash or unstage them first".into()
        ));
    }

    clean_up(git_dir)?;
    let work = git_dir.join(WORK_DIRECTORY);
    std::fs::create_dir_all(&work)?;
    let todo_file = match write_plan(&work, range, steps) {
        Ok(todo_file) => todo_file,
        Err(error) => {
            clean_up(git_dir)?;
            return Err(error);
        }
    };
    environment.insert(
        "GIT_SEQUENCE_EDITOR".into(),
        format!("cp {}", quote_for_shell(&todo_file)),
    );
    let git = git.envs(environment);
    let result = git
        .run(&[
            "rebase",
            "--interactive",
            "--no-autosquash",
            "--no-rebase-merges",
            "--empty=drop",
            // Changes that are not staged are put aside until the rebase is over.
            "--autostash",
            range.base.as_deref().unwrap_or("--root"),
        ])
        .await;
    let outcome = match result {
        Ok(output) => {
            // The changes that were put aside may not fit any more.
            let unmerged = operation::unmerged_paths(&git).await?;
            if unmerged.is_empty() {
                operation::outcome(&git, git_dir, OperationKind::Rebase, Ok(output), 0).await
            } else {
                Ok(OperationOutcome::Conflicts(unmerged))
            }
        }
        Err(error) => operation::outcome(&git, git_dir, OperationKind::Rebase, Err(error), 0).await,
    };
    // A rebase that has stopped still needs the messages.
    if operation::operation_in_progress(&git, git_dir)
        .await
        .is_none()
    {
        clean_up(git_dir)?;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::OperationControl;
    use crate::repository::{GitRepository as _, RealGitRepository};
    use gpui::TestAppContext;
    use std::sync::Arc;

    #[allow(clippy::disallowed_methods)]
    #[track_caller]
    fn git(root: &Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(arguments)
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "")
            .env("GIT_CONFIG_SYSTEM", "")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn commit(root: &Path, file: &str, content: &str, message: &str) {
        std::fs::write(root.join(file), content).unwrap();
        git(root, &["add", file]);
        git(root, &["commit", "-q", "-m", message]);
    }

    struct Fixture {
        directory: tempfile::TempDir,
        repository: RealGitRepository,
    }

    impl Fixture {
        /// A branch with the commits one to three, each of which adds a file of its name.
        fn new(cx: &mut TestAppContext) -> Self {
            cx.executor().allow_parking();
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            git(root, &["init", "-q", "-b", "main"]);
            git(root, &["config", "user.name", "Test"]);
            git(root, &["config", "user.email", "test@example.com"]);
            git(root, &["config", "commit.gpgsign", "false"]);
            git(root, &["config", "core.hooksPath", "/dev/null"]);
            for name in ["one", "two", "three"] {
                commit(root, name, &format!("{name}\n"), name);
            }
            let repository =
                RealGitRepository::new(&root.join(".git"), None, Some("git".into()), cx.executor())
                    .unwrap();
            Self {
                directory,
                repository,
            }
        }

        fn root(&self) -> &Path {
            self.directory.path()
        }

        fn id(&self, revision: &str) -> String {
            git(self.root(), &["rev-parse", revision])
                .trim()
                .to_string()
        }

        fn subjects(&self) -> String {
            git(self.root(), &["log", "--format=%s"])
                .trim()
                .replace('\n', " ")
        }

        fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.root().join(file)).unwrap()
        }

        async fn range(&self, commits: &[&str]) -> Result<RebaseRange> {
            let commits = commits.iter().map(|revision| self.id(revision)).collect();
            self.repository.rebase_range(commits).await
        }

        async fn rebase(
            &self,
            range: &RebaseRange,
            steps: Vec<RebaseStep>,
        ) -> Result<OperationOutcome> {
            self.repository
                .interactive_rebase(range.clone(), steps, Arc::default())
                .await
        }

        fn is_clean_of_rebase(&self) -> bool {
            let git_dir = self.root().join(".git");
            !git_dir.join("rebase-merge").exists() && !git_dir.join(WORK_DIRECTORY).exists()
        }
    }

    fn selected(range: &RebaseRange, positions: &[usize]) -> HashSet<String> {
        positions
            .iter()
            .map(|&position| range.commits[position].sha.to_string())
            .collect()
    }

    fn shas(rows: &[PlanRow], positions: &[usize]) -> HashSet<SharedString> {
        positions
            .iter()
            .map(|&position| rows[position].commit.sha.clone())
            .collect()
    }

    fn described(rows: &[PlanRow]) -> Vec<String> {
        rows.iter()
            .map(|row| format!("{:?} {}", row.action, row.commit.subject()))
            .collect()
    }

    fn row(name: &str) -> PlanRow {
        let commit = RebaseCommit {
            sha: format!("{name}-sha").into(),
            author_name: "Test".into(),
            message: name.to_string().into(),
        };
        PlanRow {
            action: RebaseAction::Pick,
            message: name.to_string(),
            commit,
        }
    }

    #[test]
    fn fixups_move_behind_their_commits() {
        let commits = [
            "a",
            "b",
            "squash! a",
            "fixup! b",
            "fixup! fixup! b",
            "fixup! gone",
        ]
        .map(|name| row(name).commit);
        assert_eq!(
            described(&initial_plan(&commits)),
            [
                "Pick a",
                "Squash squash! a",
                "Pick b",
                "Fixup fixup! b",
                "Fixup fixup! fixup! b",
                "Pick fixup! gone",
            ]
        );
    }

    #[test]
    fn rows_are_moved_joined_and_changed() {
        let rows = ["a", "b", "c", "d"].map(row).to_vec();
        let moved = move_plan_rows(&rows, &shas(&rows, &[1]), -1).unwrap();
        assert_eq!(described(&moved), ["Pick b", "Pick a", "Pick c", "Pick d"]);
        assert_eq!(move_plan_rows(&rows, &shas(&rows, &[0]), -1), None);
        assert_eq!(move_plan_rows(&rows, &shas(&rows, &[3]), 1), None);

        let (fixed, message) = combine_plan_rows(&rows, &shas(&rows, &[1, 3]), RebaseAction::Fixup);
        assert_eq!(message, None);
        assert_eq!(described(&fixed), ["Pick a", "Pick b", "Fixup d", "Pick c"]);
        // The group moves as one, and a joined commit can leave it.
        let moved = move_plan_rows(&fixed, &shas(&fixed, &[1]), 1).unwrap();
        assert_eq!(described(&moved), ["Pick a", "Pick c", "Pick b", "Fixup d"]);
        let left = move_plan_rows(&fixed, &shas(&fixed, &[2]), 1).unwrap();
        assert_eq!(described(&left), ["Pick a", "Pick b", "Pick c", "Pick d"]);

        let (squashed, message) =
            combine_plan_rows(&rows, &shas(&rows, &[0, 2]), RebaseAction::Squash);
        assert_eq!(message, Some("a-sha".into()));
        assert_eq!(
            described(&squashed),
            ["Reword a", "Fixup c", "Pick b", "Pick d"]
        );
        assert_eq!(squashed[0].message, "a\n\n\nc");
        let steps = plan_steps(&squashed);
        assert_eq!(steps[0].action, RebaseAction::Pick);
        assert_eq!(steps[0].message, None);
        assert_eq!(steps[1].message.as_deref(), Some("a\n\n\nc"));

        let dropped = set_plan_action(&fixed, &shas(&fixed, &[1]), RebaseAction::Drop);
        assert_eq!(
            described(&dropped),
            ["Pick a", "Drop b", "Drop d", "Pick c"]
        );

        let first = set_plan_action(&rows, &shas(&rows, &[0]), RebaseAction::Squash);
        assert!(plan_problem(&first).unwrap().contains("squashed"));
        let all = set_plan_action(&rows, &shas(&rows, &[0, 1, 2, 3]), RebaseAction::Drop);
        assert!(plan_problem(&all).unwrap().contains("kept"));
        let commits = rows
            .iter()
            .map(|row| row.commit.clone())
            .collect::<Vec<_>>();
        assert!(is_plan_unchanged(&rows, &commits));
        assert!(!is_plan_unchanged(&moved, &commits));
    }

    #[gpui::test]
    async fn the_plan_is_carried_out_and_local_changes_stay(cx: &mut TestAppContext) {
        let fixture = Fixture::new(cx);
        let root = fixture.root();
        commit(root, "four", "four\n", "four");
        std::fs::write(root.join("one"), "changed\n").unwrap();
        std::fs::write(root.join("new"), "new\n").unwrap();
        let range = fixture.range(&["HEAD~2"]).await.unwrap();
        assert_eq!(range.commits.len(), 3);
        let mut rows = initial_plan(&range.commits);
        rows.swap(0, 1);
        rows[0].action = RebaseAction::Reword;
        rows[0].message = "renamed\n\nbody".into();
        rows[2].action = RebaseAction::Squash;
        let outcome = fixture.rebase(&range, plan_steps(&rows)).await.unwrap();
        assert_eq!(outcome, OperationOutcome::Finished { skipped: 0 });
        assert_eq!(fixture.subjects(), "two renamed one");
        assert_eq!(
            git(root, &["log", "-1", "--format=%B", "HEAD~1"]).trim(),
            "renamed\n\nbody"
        );
        let squashed = git(root, &["log", "-1", "--format=%B"]);
        assert!(
            squashed.contains("two") && squashed.contains("four"),
            "{squashed}"
        );
        assert_eq!(fixture.read("one"), "changed\n");
        assert_eq!(fixture.read("new"), "new\n");
        assert!(fixture.is_clean_of_rebase());
        assert_eq!(git(root, &["stash", "list"]), "");
    }

    #[gpui::test]
    async fn several_commits_are_squashed_or_dropped(cx: &mut TestAppContext) {
        let fixture = Fixture::new(cx);
        let root = fixture.root();
        commit(root, "four", "four\n", "four");
        let range = fixture.range(&["HEAD", "HEAD~2"]).await.unwrap();
        let chosen = selected(&range, &[0, 2]);
        assert_eq!(range.combined_message(&chosen), "two\n\n\nfour");
        let steps = range.squash_steps(&chosen, "both");
        fixture.rebase(&range, steps).await.unwrap();
        assert_eq!(fixture.subjects(), "three both one");
        assert_eq!(
            git(root, &["show", "--format=", "--name-only", "HEAD~1"]),
            "four\ntwo\n"
        );

        let range = fixture.range(&["HEAD", "HEAD~1"]).await.unwrap();
        let steps = range.drop_steps(&selected(&range, &[0, 1]));
        fixture.rebase(&range, steps).await.unwrap();
        assert_eq!(fixture.subjects(), "one");

        let range = fixture.range(&["HEAD"]).await.unwrap();
        let steps = range.drop_steps(&selected(&range, &[0]));
        let error = fixture.rebase(&range, steps).await.unwrap_err();
        assert!(error.to_string().contains("At least one commit"), "{error}");
        assert_eq!(fixture.subjects(), "one");
    }

    #[gpui::test]
    async fn a_conflict_can_be_aborted_or_continued(cx: &mut TestAppContext) {
        for control in [OperationControl::Abort, OperationControl::Continue] {
            let fixture = Fixture::new(cx);
            let root = fixture.root();
            commit(root, "three", "four\n", "four");
            std::fs::write(root.join("one"), "changed\n").unwrap();
            let head = fixture.id("HEAD");
            let range = fixture.range(&["HEAD~1"]).await.unwrap();
            let mut rows = initial_plan(&range.commits);
            rows.swap(0, 1);
            rows[1].action = RebaseAction::Reword;
            rows[1].message = "added".into();
            let outcome = fixture.rebase(&range, plan_steps(&rows)).await.unwrap();
            assert_eq!(outcome, OperationOutcome::Conflicts(vec!["three".into()]));

            let error = fixture.range(&["HEAD"]).await.unwrap_err();
            assert!(error.to_string().contains("git rebase first"), "{error}");
            let error = fixture.rebase(&range, plan_steps(&rows)).await.unwrap_err();
            assert!(error.to_string().contains("git rebase first"), "{error}");

            if control == OperationControl::Continue {
                // "four" goes first now, and "three" comes on top of it.
                std::fs::write(root.join("three"), "four\n").unwrap();
                git(root, &["add", "three"]);
                fixture
                    .repository
                    .control_operation(OperationKind::Rebase, control, Arc::default())
                    .await
                    .unwrap();
                std::fs::write(root.join("three"), "both\n").unwrap();
                git(root, &["add", "three"]);
            }
            let outcome = fixture
                .repository
                .control_operation(OperationKind::Rebase, control, Arc::default())
                .await;
            if control == OperationControl::Abort {
                outcome.unwrap();
                assert_eq!(fixture.id("HEAD"), head);
                assert_eq!(fixture.read("three"), "four\n");
            }
            assert_eq!(fixture.read("one"), "changed\n");
            assert!(fixture.is_clean_of_rebase());
            assert_eq!(git(root, &["stash", "list"]), "");
        }
    }

    #[gpui::test]
    async fn nothing_is_lost_when_a_step_fails(cx: &mut TestAppContext) {
        let fixture = Fixture::new(cx);
        let root = fixture.root();
        std::fs::write(root.join("one"), "changed\n").unwrap();
        let head = fixture.id("HEAD");
        let range = fixture.range(&["HEAD"]).await.unwrap();
        // The new message is set by a commit, which cannot be signed here.
        git(root, &["config", "commit.gpgsign", "true"]);
        git(root, &["config", "gpg.program", "false"]);
        let mut rows = initial_plan(&range.commits);
        rows[0].action = RebaseAction::Reword;
        rows[0].message = "renamed".into();
        fixture.rebase(&range, plan_steps(&rows)).await.unwrap_err();
        assert!(root.join(".git/rebase-merge").exists());
        fixture
            .repository
            .control_operation(
                OperationKind::Rebase,
                OperationControl::Abort,
                Arc::default(),
            )
            .await
            .unwrap();
        assert_eq!(fixture.id("HEAD"), head);
        assert_eq!(fixture.read("one"), "changed\n");
        assert!(fixture.is_clean_of_rebase());
    }

    #[gpui::test]
    async fn what_cannot_be_rewritten_is_refused(cx: &mut TestAppContext) {
        let fixture = Fixture::new(cx);
        let root = fixture.root();
        let range = fixture.range(&["HEAD~1"]).await.unwrap();
        let steps = || plan_steps(&initial_plan(&range.commits));

        std::fs::write(root.join("one"), "staged\n").unwrap();
        git(root, &["add", "one"]);
        let error = fixture.rebase(&range, steps()).await.unwrap_err();
        assert!(error.to_string().contains("staged changes"), "{error}");
        assert_eq!(git(root, &["status", "--porcelain"]), "M  one\n");
        git(root, &["reset", "-q", "--hard"]);

        commit(root, "four", "four\n", "four");
        let error = fixture.rebase(&range, steps()).await.unwrap_err();
        assert!(error.to_string().contains("branch changed"), "{error}");

        git(root, &["checkout", "-q", "-b", "side", "HEAD~2"]);
        commit(root, "side", "side\n", "side");
        git(root, &["checkout", "-q", "main"]);
        let error = fixture.range(&["side"]).await.unwrap_err();
        assert!(
            error.to_string().contains("not in the current branch"),
            "{error}"
        );
        let error = fixture.range(&["side", "HEAD"]).await.unwrap_err();
        assert!(error.to_string().contains("current branch"), "{error}");

        git(root, &["merge", "-q", "--no-edit", "side"]);
        let error = fixture.range(&["HEAD~1"]).await.unwrap_err();
        assert!(error.to_string().contains("merge commits"), "{error}");
        assert!(fixture.is_clean_of_rebase());
    }
}
