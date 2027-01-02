//! What the Push dialog reads from a repository, and the commands it runs.

use crate::console;
use crate::repository::GitBinary;
use anyhow::{Context as _, Result, anyhow, bail};
use collections::HashMap;

const OUTGOING_LIMIT: &str = "--max-count=1000";
const RECENT_HISTORY_LIMIT: &str = "--max-count=50";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushQuery {
    /// A local branch. Without one it is the checked-out branch, or a detached HEAD.
    pub branch: Option<String>,
    /// Push only the commits up to this one.
    pub revision: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushPreview {
    pub branch: Option<String>,
    /// The commit that is pushed. None before the first commit.
    pub tip: Option<String>,
    /// The remote and branch that the branch pulls from.
    pub upstream: Option<(String, String)>,
    pub remotes: Vec<String>,
    pub default_remote: Option<String>,
    /// Names such as `origin/main` of the branches of the remotes that are known here.
    pub remote_branches: Vec<String>,
    pub has_pre_push_hook: bool,
}

impl PushPreview {
    /// The branch that is proposed on `remote`.
    pub fn default_target(&self, remote: &str) -> String {
        // The remote branch of a renamed branch is only followed while it is still there.
        if let Some((upstream_remote, upstream_branch)) = &self.upstream
            && upstream_remote == remote
            && self.has_remote_branch(remote, upstream_branch)
        {
            return upstream_branch.clone();
        }
        self.branch
            .clone()
            .unwrap_or_else(|| "detached".to_string())
    }

    pub fn has_remote_branch(&self, remote: &str, target: &str) -> bool {
        let name = format!("{remote}/{target}");
        self.remote_branches.iter().any(|branch| *branch == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutgoingCommit {
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub message: String,
    pub is_merge: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outgoing {
    /// Newest first.
    pub commits: Vec<OutgoingCommit>,
    /// Where the target branch was on the remote when it was last seen. None if the push
    /// creates the branch.
    pub remote_tip: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushedFile {
    pub path: String,
    pub change: FileChange,
    pub oldest_commit: String,
    pub newest_commit: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushTags {
    All,
    CurrentBranch,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushRequest {
    /// A full name such as `refs/heads/main`, or a commit.
    pub source: String,
    pub remote: String,
    /// A branch of the remote, or a full name that starts with `refs/`.
    pub target: String,
    /// Replace the commits of the target, but only if it is still at this commit. An empty
    /// string means that the target must not exist yet. There is no way to force without this.
    pub lease: Option<String>,
    pub set_upstream: bool,
    pub tags: Option<PushTags>,
    pub skip_hooks: bool,
}

impl PushRequest {
    pub fn target_ref(&self) -> String {
        if self.target.starts_with("refs/") {
            self.target.clone()
        } else {
            format!("refs/heads/{}", self.target)
        }
    }

    pub fn arguments(&self) -> Result<Vec<String>> {
        anyhow::ensure!(
            !self.remote.is_empty() && !self.remote.starts_with('-'),
            "Invalid remote '{}'",
            self.remote
        );
        // An empty source would delete the target, and a leading `+` would force without a lease.
        anyhow::ensure!(
            !self.source.is_empty() && !self.source.starts_with(['-', '+']),
            "Invalid push source '{}'",
            self.source
        );
        if let Some(problem) = target_problem(&self.target) {
            bail!(problem);
        }
        let mut arguments = vec!["push".to_string(), "--progress".to_string()];
        if let Some(expected) = &self.lease {
            anyhow::ensure!(
                expected.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "Invalid commit '{expected}'"
            );
            arguments.push(format!(
                "--force-with-lease={}:{expected}",
                self.target_ref()
            ));
        }
        if self.skip_hooks {
            arguments.push("--no-verify".to_string());
        }
        if self.set_upstream {
            arguments.push("--set-upstream".to_string());
        }
        match self.tags {
            Some(PushTags::All) => arguments.push("--tags".to_string()),
            Some(PushTags::CurrentBranch) => arguments.push("--follow-tags".to_string()),
            None => {}
        }
        arguments.extend([
            "--".to_string(),
            self.remote.clone(),
            format!("{}:{}", self.source, self.target_ref()),
        ]);
        Ok(arguments)
    }
}

/// Why `target` cannot be the name of a branch, if it cannot.
pub fn target_problem(target: &str) -> Option<&'static str> {
    if target.is_empty() {
        return Some("Name must not be empty");
    }
    let is_invalid = target.starts_with(['-', '/', '.'])
        || target.ends_with(['/', '.'])
        || target.ends_with(".lock")
        || target.contains("..")
        || target.contains("//")
        || target.contains("@{")
        || target.contains("/.")
        || target == "@"
        || target == "HEAD"
        || target
            .chars()
            .any(|character| character.is_control() || " ~^:?*[\\".contains(character));
    is_invalid.then_some("Invalid branch name")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushedRef {
    Updated(String),
    Created(String),
    Forced(String),
    Tag(String),
    Deleted(String),
}

/// Reads the lines that Git prints for the references it changed on the remote.
pub fn parse_pushed_refs(stderr: &str) -> Vec<PushedRef> {
    stderr
        .lines()
        .filter_map(|line| {
            let (summary, names) = line.split_once(" -> ")?;
            let destination = names.split_whitespace().next()?.to_string();
            let flag = line.strip_prefix(' ')?.chars().next()?;
            match flag {
                '*' if summary.contains("[new tag]") => Some(PushedRef::Tag(destination)),
                '*' => Some(PushedRef::Created(destination)),
                '+' => Some(PushedRef::Forced(destination)),
                't' => Some(PushedRef::Tag(destination)),
                ' ' => Some(PushedRef::Updated(destination)),
                _ => None,
            }
        })
        .chain(stderr.lines().filter_map(|line| {
            let name = line.strip_prefix(" - [deleted]")?.trim();
            Some(PushedRef::Deleted(name.to_string()))
        }))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushRejection {
    /// The remote has commits that are known here and are missing on the branch.
    NonFastForward,
    /// The remote has commits that were not fetched yet.
    FetchFirst,
    /// The branch of the remote is not where the lease expected it.
    StaleLease,
}

impl PushRejection {
    /// Only for refusals that an update or a review can help with, not for hooks or tags.
    pub fn of(message: &str) -> Option<Self> {
        let mut rejection = None;
        for line in message.lines().filter(|line| line.starts_with(" ! ")) {
            let found = if line.ends_with("(non-fast-forward)") {
                Self::NonFastForward
            } else if line.ends_with("(fetch first)") {
                Self::FetchFirst
            } else if line.ends_with("(stale info)") {
                Self::StaleLease
            } else {
                return None;
            };
            rejection = Some(found);
        }
        rejection
    }
}

/// The error of a command, without credentials that an address may contain.
pub(crate) fn without_credentials(error: anyhow::Error) -> anyhow::Error {
    anyhow!("{}", console::redact(&error.to_string()))
}

async fn optional(git: &GitBinary, arguments: &[&str]) -> Option<String> {
    git.run(arguments)
        .await
        .ok()
        .map(|output| output.trim().to_string())
        .filter(|output| !output.is_empty())
}

async fn commit_of(git: &GitBinary, revision: &str) -> Option<String> {
    let revision = format!("{revision}^{{commit}}");
    optional(
        git,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &revision,
        ],
    )
    .await
}

pub(crate) async fn preview(git: &GitBinary, query: &PushQuery) -> Result<PushPreview> {
    let branch = match &query.branch {
        Some(branch) => Some(branch.clone()),
        None => optional(git, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await,
    };
    let source = match (&query.revision, &query.branch) {
        (Some(revision), _) => revision.clone(),
        (None, Some(branch)) => format!("refs/heads/{branch}"),
        (None, None) => "HEAD".to_string(),
    };
    let tip = commit_of(git, &source).await;
    if query.branch.is_some() || query.revision.is_some() {
        anyhow::ensure!(tip.is_some(), "'{source}' is no longer available");
    }
    let remotes = git
        .run(&["remote"])
        .await?
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();

    let mut upstream = None;
    let mut push_remote = None;
    if let Some(branch) = &branch {
        let remote = optional(
            git,
            &["config", "--get", &format!("branch.{branch}.remote")],
        )
        .await;
        let merge = optional(git, &["config", "--get", &format!("branch.{branch}.merge")]).await;
        if let (Some(remote), Some(merge)) = (remote, merge)
            && remote != "."
        {
            let name = merge.strip_prefix("refs/heads/").unwrap_or(&merge);
            upstream = Some((remote, name.to_string()));
        }
        push_remote = optional(
            git,
            &["config", "--get", &format!("branch.{branch}.pushRemote")],
        )
        .await;
    }
    if push_remote.is_none() {
        push_remote = optional(git, &["config", "--get", "remote.pushDefault"]).await;
    }
    let default_remote = [
        push_remote,
        upstream.as_ref().map(|(remote, _)| remote.clone()),
        Some("origin".to_string()),
    ]
    .into_iter()
    .flatten()
    .find(|name| remotes.contains(name))
    .or_else(|| remotes.first().cloned());

    let remote_branches = git
        .run(&["for-each-ref", "--format=%(refname)", "refs/remotes/"])
        .await?
        .lines()
        .filter_map(|name| name.strip_prefix("refs/remotes/"))
        .filter(|name| !name.ends_with("/HEAD"))
        .map(str::to_string)
        .collect();

    let has_pre_push_hook = optional(
        git,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "hooks/pre-push",
        ],
    )
    .await
    .is_some_and(|path| is_executable(std::path::Path::new(&path)));

    Ok(PushPreview {
        branch,
        tip,
        upstream,
        remotes,
        default_remote,
        remote_branches,
        has_pre_push_hook,
    })
}

fn is_executable(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    metadata.is_file()
}

/// The commits that a push of `tip` to `target` of `remote` would send.
pub(crate) async fn outgoing(
    git: &GitBinary,
    tip: &str,
    remote: &str,
    target: &str,
) -> Result<Outgoing> {
    let tip = commit_of(git, tip)
        .await
        .with_context(|| format!("'{tip}' is no longer available"))?;
    let remote_tip = if target.starts_with("refs/") {
        None
    } else {
        commit_of(git, &format!("refs/remotes/{remote}/{target}")).await
    };
    let has_remote_branches = optional(
        git,
        &[
            "for-each-ref",
            "--count=1",
            "--format=%(refname)",
            "refs/remotes/",
        ],
    )
    .await
    .is_some();
    let mut arguments = vec![
        "log".to_string(),
        "-z".to_string(),
        "--no-show-signature".to_string(),
        "--date=format-local:%Y-%m-%d %H:%M".to_string(),
        "--format=%H%x1f%h%x1f%an%x1f%ad%x1f%s%x1f%P%x1f%B".to_string(),
    ];
    match &remote_tip {
        Some(remote_tip) => {
            arguments.extend([OUTGOING_LIMIT.to_string(), format!("{remote_tip}..{tip}")])
        }
        None if has_remote_branches => arguments.extend([
            OUTGOING_LIMIT.to_string(),
            tip,
            "--not".to_string(),
            "--remotes".to_string(),
        ]),
        None => arguments.extend([RECENT_HISTORY_LIMIT.to_string(), tip]),
    }
    let output = git.run_raw(&arguments).await?;
    let commits = output
        .split('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(7, '\x1f');
            Some(OutgoingCommit {
                sha: fields.next()?.trim_start_matches('\n').to_string(),
                short_sha: fields.next()?.to_string(),
                author: fields.next()?.to_string(),
                date: fields.next()?.to_string(),
                subject: fields.next()?.to_string(),
                is_merge: fields.next()?.contains(' '),
                message: fields.next()?.trim_end().to_string(),
            })
        })
        .collect();
    Ok(Outgoing {
        commits,
        remote_tip,
    })
}

/// The files that `commits`, newest first, change.
pub(crate) async fn changed_files(git: &GitBinary, commits: &[String]) -> Result<Vec<PushedFile>> {
    // For each path the first and the last change, and the commits that made them.
    let mut files = HashMap::<String, (PushedFile, FileChange)>::default();
    for commit in commits {
        anyhow::ensure!(
            commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Invalid commit '{commit}'"
        );
        let output = git
            .run_raw(&[
                "show",
                "--format=",
                "-z",
                "--no-renames",
                "--name-status",
                "--no-show-signature",
                "--diff-merges=first-parent",
                commit.as_str(),
                "--",
            ])
            .await?;
        let mut tokens = output
            .split('\0')
            .map(|token| token.trim_start_matches('\n'));
        while let Some(status) = tokens.next() {
            if status.is_empty() {
                continue;
            }
            let path = tokens.next().context("git show printed no path")?;
            let change = match status.chars().next() {
                Some('A') => FileChange::Added,
                Some('D') => FileChange::Deleted,
                _ => FileChange::Modified,
            };
            match files.get_mut(path) {
                // The commits come newest first, so each one is older than what was seen.
                Some((file, oldest_change)) => {
                    file.oldest_commit = commit.clone();
                    *oldest_change = change;
                }
                None => {
                    let file = PushedFile {
                        path: path.to_string(),
                        change,
                        oldest_commit: commit.clone(),
                        newest_commit: commit.clone(),
                    };
                    files.insert(path.to_string(), (file, change));
                }
            }
        }
    }
    let mut files = files
        .into_values()
        .filter_map(|(mut file, oldest_change)| {
            let newest_change = file.change;
            file.change = match (oldest_change, newest_change) {
                (FileChange::Added, FileChange::Deleted) => return None,
                (FileChange::Added, _) => FileChange::Added,
                (_, FileChange::Deleted) => FileChange::Deleted,
                _ => FileChange::Modified,
            };
            Some(file)
        })
        .collect::<Vec<_>>();
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

/// The arguments that bring the commits of a branch of the remote into the current branch,
/// before a rejected push is tried again. Uncommitted changes are put aside and restored.
pub fn update_arguments(remote: &str, branch: &str, rebase: bool) -> Result<Vec<String>> {
    anyhow::ensure!(
        !remote.is_empty() && !remote.starts_with('-'),
        "Invalid remote '{remote}'"
    );
    Ok(vec![
        "pull".to_string(),
        if rebase { "--rebase" } else { "--no-rebase" }.to_string(),
        "--autostash".to_string(),
        "--no-edit".to_string(),
        "--".to_string(),
        remote.to_string(),
        format!("refs/heads/{branch}"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> PushRequest {
        PushRequest {
            source: "refs/heads/main".into(),
            remote: "origin".into(),
            target: "main".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_push_is_only_forced_with_a_lease() {
        let mut request = request();
        let plain = request.arguments().unwrap();
        assert!(!plain.iter().any(|argument| argument.starts_with("--force")));

        request.lease = Some("abc123".into());
        let forced = request.arguments().unwrap();
        assert!(forced.contains(&"--force-with-lease=refs/heads/main:abc123".to_string()));
        assert!(!forced.contains(&"--force".to_string()));

        for source in ["", "+refs/heads/main", "--mirror"] {
            request.source = source.into();
            assert!(request.arguments().is_err(), "{source}");
        }
    }

    #[test]
    fn invalid_targets_are_refused() {
        for target in ["", "a b", "a..b", "-x", "a:b", "HEAD", "a.lock"] {
            assert!(target_problem(target).is_some(), "{target}");
        }
        for target in ["main", "feature/one", "refs/for/main"] {
            assert_eq!(target_problem(target), None, "{target}");
        }
    }

    #[test]
    fn the_output_of_a_push_is_read() {
        let output = "To /tmp/remote.git\n   1a2b..3c4d  main -> main\n \
            * [new branch]      topic -> topic\n * [new tag]         v1 -> v1\n \
            + 1a2b...3c4d main -> other (forced update)\n - [deleted]         gone\n";
        assert_eq!(
            parse_pushed_refs(output),
            [
                PushedRef::Updated("main".into()),
                PushedRef::Created("topic".into()),
                PushedRef::Tag("v1".into()),
                PushedRef::Forced("other".into()),
                PushedRef::Deleted("gone".into()),
            ]
        );
        assert_eq!(parse_pushed_refs("Everything up-to-date\n"), []);
    }

    #[test]
    fn only_refusals_that_an_update_helps_with_are_rejections() {
        let rejected =
            |reason: &str| format!("To x\n ! [rejected]        main -> main ({reason})\n");
        assert_eq!(
            PushRejection::of(&rejected("fetch first")),
            Some(PushRejection::FetchFirst)
        );
        assert_eq!(
            PushRejection::of(&rejected("non-fast-forward")),
            Some(PushRejection::NonFastForward)
        );
        assert_eq!(
            PushRejection::of(&rejected("stale info")),
            Some(PushRejection::StaleLease)
        );
        assert_eq!(PushRejection::of(&rejected("already exists")), None);
        assert_eq!(PushRejection::of("fatal: unable to access"), None);
    }
}
