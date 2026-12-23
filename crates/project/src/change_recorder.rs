use crate::{ProjectTransaction, git_store::RepositorySnapshot};
use git::repository::RepoPath;
use gpui::{App, Entity, Task};
use std::sync::Arc;
use util::rel_path::RelPath;
use worktree::Worktree;

/// Keeps the content of files that the project itself is about to delete or rewrite.
///
/// The operation waits for the returned task, whether or not recording succeeded. Without a task
/// it starts at once.
pub trait ChangeRecorder {
    fn before_deletion(
        &self,
        worktree: &Entity<Worktree>,
        path: Arc<RelPath>,
        cx: &mut App,
    ) -> Option<Task<()>>;

    /// `paths` are the files the operation is about, if it does not concern the whole repository.
    fn before_git_operation(
        &self,
        operation: &'static str,
        repository: RepositorySnapshot,
        paths: Vec<RepoPath>,
        cx: &mut App,
    ) -> Option<Task<()>>;

    fn after_git_operation(
        &self,
        operation: &'static str,
        repository: RepositorySnapshot,
        cx: &mut App,
    );

    /// Called with the buffers changed, but not saved.
    fn refactored(&self, name: &str, transaction: &ProjectTransaction, cx: &mut App);
}
