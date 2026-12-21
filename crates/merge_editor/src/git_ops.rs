use anyhow::{Context as _, Result, bail};
use git::repository::RepoPath;
use gpui::{App, AsyncApp, Entity, Task};
use project::git_store::{LocalRepositoryState, Repository, RepositoryState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictSide {
    Ours,
    Theirs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlobs {
    /// Merge base (git index stage 1, `:1:<path>`).
    pub base: Option<String>,
    /// Ours / Yours (git index stage 2, `:2:<path>`).
    pub ours: Option<String>,
    /// Theirs (git index stage 3, `:3:<path>`).
    pub theirs: Option<String>,
}

/// Loads the `:1:` (base), `:2:` (ours), and `:3:` (theirs) blobs for a conflicted file.
pub fn load_conflict_blobs(
    repository: &Entity<Repository>,
    repo_path: RepoPath,
    cx: &mut App,
) -> Task<Result<ConflictBlobs>> {
    let rx = repository.update(cx, |repo, _cx| {
        let unix = repo_path.as_unix_str().to_string();
        let revisions = vec![
            format!(":1:{unix}"),
            format!(":2:{unix}"),
            format!(":3:{unix}"),
        ];
        repo.send_job("load_conflict_blobs", None, move |state, _| async move {
            match state {
                RepositoryState::Local(LocalRepositoryState { backend, .. }) => {
                    let mut results = backend.load_revisions(revisions).await?;
                    let mut iter = results.drain(..);
                    let base = iter
                        .next()
                        .flatten()
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                    let ours = iter
                        .next()
                        .flatten()
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                    let theirs = iter
                        .next()
                        .flatten()
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                    Ok(ConflictBlobs { base, ours, theirs })
                }
                RepositoryState::Remote(_) => {
                    bail!("loading conflict stage blobs is not yet supported for remote repositories")
                }
            }
        })
    });

    cx.spawn(async move |_: &mut AsyncApp| {
        let result = rx.await.context("load_conflict_blobs channel closed")?;
        result
    })
}

/// Loads the text content of `repo_path` at an arbitrary git revision (e.g. `HEAD`, `<sha>`, `<sha>^`, `""` for index).
pub fn load_revision_text(
    repository: &Entity<Repository>,
    revision: String,
    repo_path: RepoPath,
    cx: &mut App,
) -> Task<Result<Option<String>>> {
    let rx = repository.update(cx, |repo, _cx| {
        let spec = format!("{revision}:{}", repo_path.as_unix_str());
        repo.send_job("load_revision_text", None, move |state, _| async move {
            match state {
                RepositoryState::Local(LocalRepositoryState { backend, .. }) => {
                    let mut results = backend.load_revisions(vec![spec]).await?;
                    Ok(results
                        .pop()
                        .flatten()
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
                }
                RepositoryState::Remote(_) => {
                    bail!("loading revision text is not yet supported for remote repositories")
                }
            }
        })
    });

    cx.spawn(async move |_: &mut AsyncApp| {
        let result = rx.await.context("load_revision_text channel closed")?;
        result
    })
}

/// Writes `content` to the working copy at `repo_path` and stages it (`git add`) via the git store.
pub fn write_and_stage_file(
    repository: &Entity<Repository>,
    repo_path: RepoPath,
    content: String,
    cx: &mut App,
) -> Task<Result<()>> {
    let abs_path = repository.read(cx).repo_path_to_abs_path(&repo_path);
    let stage_task = repository.clone();
    let rx = stage_task.update(cx, |repo, _cx| {
        repo.send_job("write_and_stage_file", None, move |state, _| async move {
            match state {
                RepositoryState::Local(LocalRepositoryState {
                    fs,
                    backend,
                    environment,
                }) => {
                    fs.save(
                        &abs_path,
                        &rope::Rope::from(content.as_str()),
                        text::LineEnding::Unix,
                    )
                    .await
                    .with_context(|| format!("writing resolved file {}", abs_path.display()))?;
                    backend
                        .stage_paths(vec![repo_path], environment)
                        .await
                        .context("staging resolved file")?;
                    Ok(())
                }
                RepositoryState::Remote(_) => {
                    bail!("staging resolved files is not yet supported for remote repositories")
                }
            }
        })
    });

    cx.spawn(async move |_: &mut AsyncApp| {
        rx.await.context("write_and_stage_file channel closed")?
    })
}

/// Accepts `side` (Ours or Theirs) for each conflicted `repo_path`, writing the chosen blob
/// (or removing the file if that side deleted it) and staging it via the git store.
pub fn accept_conflict_side(
    repository: &Entity<Repository>,
    repo_paths: Vec<RepoPath>,
    side: ConflictSide,
    cx: &mut App,
) -> Task<Result<()>> {
    let stage_prefix = match side {
        ConflictSide::Ours => ":2:",
        ConflictSide::Theirs => ":3:",
    };
    let abs_paths: Vec<_> = {
        let repo = repository.read(cx);
        repo_paths
            .iter()
            .map(|path| repo.repo_path_to_abs_path(path))
            .collect()
    };

    let rx = repository.update(cx, |repo, _cx| {
        repo.send_job("accept_conflict_side", None, move |state, _| async move {
            match state {
                RepositoryState::Local(LocalRepositoryState {
                    fs,
                    backend,
                    environment,
                }) => {
                    let revisions: Vec<String> = repo_paths
                        .iter()
                        .map(|path| format!("{stage_prefix}{}", path.as_unix_str()))
                        .collect();
                    let blobs = backend.load_revisions(revisions).await?;
                    let mut to_stage = Vec::new();

                    for ((repo_path, abs_path), blob) in
                        repo_paths.into_iter().zip(abs_paths).zip(blobs)
                    {
                        match blob {
                            Some(bytes) => {
                                let text = String::from_utf8_lossy(&bytes);
                                fs.save(
                                    &abs_path,
                                    &rope::Rope::from(text.as_ref()),
                                    text::LineEnding::Unix,
                                )
                                .await
                                .with_context(|| format!("writing {}", abs_path.display()))?;
                                to_stage.push(repo_path);
                            }
                            None => {
                                if fs.is_file(&abs_path).await {
                                    fs.remove_file(&abs_path, Default::default())
                                        .await
                                        .with_context(|| {
                                            format!("removing {}", abs_path.display())
                                        })?;
                                }
                                to_stage.push(repo_path);
                            }
                        }
                    }

                    if !to_stage.is_empty() {
                        backend
                            .stage_paths(to_stage, environment)
                            .await
                            .context("staging accepted conflict files")?;
                    }
                    Ok(())
                }
                RepositoryState::Remote(_) => {
                    bail!("accepting conflict side is not yet supported for remote repositories")
                }
            }
        })
    });

    cx.spawn(async move |_: &mut AsyncApp| {
        let result = rx.await.context("accept_conflict_side channel closed")?;
        result
    })
}

/// Returns all currently conflicted (unmerged) repo paths in `repository`.
pub fn conflicted_repo_paths(repository: &Entity<Repository>, cx: &App) -> Vec<RepoPath> {
    repository
        .read(cx)
        .cached_status()
        .filter(|entry| entry.status.is_conflicted())
        .map(|entry| entry.repo_path)
        .collect()
}

#[cfg(test)]
mod tests {
    use git::repository::{GitRepository, RealGitRepository};

    async fn run_git(dir: &std::path::Path, args: &[&str]) {
        let output = smol::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .await
            .expect("git command should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[gpui::test]
    async fn test_real_git_conflict_stage_blobs(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        run_git(root, &["init", "-b", "main"]).await;
        run_git(root, &["config", "user.email", "test@example.com"]).await;
        run_git(root, &["config", "user.name", "Test User"]).await;

        std::fs::write(root.join("conflict.txt"), "base line\n").expect("write base");
        run_git(root, &["add", "conflict.txt"]).await;
        run_git(root, &["commit", "-m", "base"]).await;

        run_git(root, &["checkout", "-b", "feature"]).await;
        std::fs::write(root.join("conflict.txt"), "theirs line\n").expect("write theirs");
        run_git(root, &["add", "conflict.txt"]).await;
        run_git(root, &["commit", "-m", "theirs"]).await;

        run_git(root, &["checkout", "main"]).await;
        std::fs::write(root.join("conflict.txt"), "ours line\n").expect("write ours");
        run_git(root, &["add", "conflict.txt"]).await;
        run_git(root, &["commit", "-m", "ours"]).await;

        let merge_output = smol::process::Command::new("git")
            .current_dir(root)
            .args(["merge", "feature"])
            .output()
            .await
            .expect("git merge");
        assert!(!merge_output.status.success(), "merge should conflict");

        let dot_git = root.join(".git");
        let repo = RealGitRepository::new(
            &dot_git,
            None,
            Some(std::path::PathBuf::from("git")),
            cx.executor(),
        )
        .expect("RealGitRepository");

        let blobs = repo
            .load_revisions(vec![
                ":1:conflict.txt".to_string(),
                ":2:conflict.txt".to_string(),
                ":3:conflict.txt".to_string(),
            ])
            .await
            .expect("load_revisions");

        assert_eq!(blobs.len(), 3);
        assert_eq!(
            blobs[0].as_deref(),
            Some(b"base line\n".as_slice()),
            "stage 1 should be merge base"
        );
        assert_eq!(
            blobs[1].as_deref(),
            Some(b"ours line\n".as_slice()),
            "stage 2 should be ours"
        );
        assert_eq!(
            blobs[2].as_deref(),
            Some(b"theirs line\n".as_slice()),
            "stage 3 should be theirs"
        );
    }
}
