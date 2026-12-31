//! Shelving for the repositories of an open project.

use crate::{Git, Shelf, ShelfRepository, ShelfStore, ShelveOutcome, UnshelveOutcome};
use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use git::repository::RepoPath;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Task};
use language::Buffer;
use project::{
    Project,
    git_store::{LocalRepositoryState, Repository, RepositoryState},
};
use std::path::{Path, PathBuf};
use util::rel_path::RelPath;

/// Emitted when the shelves of any repository were changed by this application.
pub struct ShelvesChanged;

/// Tells every open Shelf tab what others did, so that none has to look for changes.
pub struct ShelfEvents {
    directory: PathBuf,
}

impl EventEmitter<ShelvesChanged> for ShelfEvents {}

struct GlobalShelfEvents(Entity<ShelfEvents>);

impl Global for GlobalShelfEvents {}

/// `directory` is where the shelves of all repositories are kept.
pub fn init(directory: PathBuf, cx: &mut App) {
    let events = cx.new(|_| ShelfEvents { directory });
    cx.set_global(GlobalShelfEvents(events));
}

pub fn events(cx: &App) -> Option<Entity<ShelfEvents>> {
    cx.try_global::<GlobalShelfEvents>()
        .map(|events| events.0.clone())
}

fn shelves_changed(cx: &mut App) {
    if let Some(events) = events(cx) {
        events.update(cx, |_, cx: &mut Context<ShelfEvents>| {
            cx.emit(ShelvesChanged)
        });
    }
}

/// Why the changes of a project cannot be shelved.
pub fn unsupported_reason(project: &Project, cx: &App) -> Option<&'static str> {
    if project.is_via_collab() {
        Some("The shelf is not available in projects that others share with you")
    } else if !project.is_local() || !project.git_store().read(cx).is_local() {
        Some("The shelf is only available for projects on this computer")
    } else {
        None
    }
}

/// The shelves of a repository. Reading them needs no Git.
pub fn store_of(repository: &Repository, cx: &App) -> Result<ShelfStore> {
    let events = events(cx).context("The shelf is not available")?;
    Ok(ShelfStore::new(
        &events.read(cx).directory,
        &repository.snapshot().common_dir_abs_path,
    ))
}

/// Changes the shelves of a repository without touching its files.
pub fn change_store<R: Send + 'static>(
    repository: &Entity<Repository>,
    change: impl FnOnce(&ShelfStore) -> Result<R> + Send + 'static,
    cx: &mut App,
) -> Task<Result<R>> {
    let store = store_of(repository.read(cx), cx);
    cx.spawn(async move |cx| {
        let store = store?;
        let result = cx.background_spawn(async move { change(&store) }).await;
        cx.update(shelves_changed);
        result
    })
}

pub fn shelve(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    name: String,
    paths: Vec<RepoPath>,
    cx: &mut App,
) -> Task<Result<ShelveOutcome>> {
    run(
        project,
        repository,
        "shelve",
        paths,
        move |shelf, paths| async move { shelf.shelve(&name, &paths).await },
        cx,
    )
}

/// The changes of `paths` since the last commit as a patch.
pub fn patch(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    paths: Vec<RepoPath>,
    cx: &mut App,
) -> Task<Result<Vec<u8>>> {
    let checked = check(project, repository, cx);
    let project = project.clone();
    let repository = repository.clone();
    cx.spawn(async move |cx| {
        let store = checked?;
        save_buffers(&project, &repository, &paths, cx).await?;
        repository
            .update(cx, |repository, _| {
                let work_directory = repository.work_directory_abs_path.to_path_buf();
                let paths: Vec<_> = paths
                    .iter()
                    .map(|path| path.as_unix_str().to_string())
                    .collect();
                repository.send_job(
                    "create_patch",
                    Some("Creating Patch".into()),
                    move |state, cx| async move {
                        let shelf = open(state, work_directory, store)?;
                        cx.background_spawn(async move { shelf.patch(&paths).await })
                            .await
                    },
                )
            })
            .await
            .context("the repository was closed")?
    })
}

/// Applies `paths` of a shelf, some or all.
pub fn unshelve(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    id: String,
    paths: Vec<RepoPath>,
    is_applied_removed: bool,
    cx: &mut App,
) -> Task<Result<UnshelveOutcome>> {
    run(
        project,
        repository,
        "unshelve",
        paths,
        move |shelf, paths| async move { shelf.unshelve(&id, Some(&paths), is_applied_removed).await },
        cx,
    )
}

/// Puts a patch on the shelf, without changing files of the project.
pub fn import(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    name: String,
    patch: Vec<u8>,
    cx: &mut App,
) -> Task<Result<Shelf>> {
    let checked = check(project, repository, cx);
    let repository = repository.clone();
    cx.spawn(async move |cx| {
        let store = checked?;
        let imported = repository
            .update(cx, |repository, _| {
                let work_directory = repository.work_directory_abs_path.to_path_buf();
                repository.send_job(
                    "import_shelf",
                    Some("Importing Patch".into()),
                    move |state, cx| async move {
                        let shelf = open(state, work_directory, store)?;
                        cx.background_spawn(async move { shelf.import(&name, &patch).await })
                            .await
                    },
                )
            })
            .await
            .context("the repository was closed")?;
        cx.update(shelves_changed);
        imported
    })
}

fn check(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    cx: &App,
) -> Result<ShelfStore> {
    if let Some(reason) = unsupported_reason(project.read(cx), cx) {
        bail!(reason);
    }
    store_of(repository.read(cx), cx)
}

fn open(
    state: RepositoryState,
    work_directory: PathBuf,
    store: ShelfStore,
) -> Result<ShelfRepository> {
    let RepositoryState::Local(LocalRepositoryState {
        backend,
        environment,
        ..
    }) = state
    else {
        bail!("The shelf is only available for projects on this computer");
    };
    // Its configuration could run any program.
    if !backend.is_trusted() {
        bail!("Trust the project before you shelve or unshelve changes");
    }
    let binary = backend.git_binary_path().unwrap_or_else(|| "git".into());
    Ok(ShelfRepository::new(
        Git::new(binary, work_directory, environment),
        store,
    ))
}

fn run<Fut, R>(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    operation: &'static str,
    paths: Vec<RepoPath>,
    job: impl FnOnce(ShelfRepository, Vec<String>) -> Fut + Send + 'static,
    cx: &mut App,
) -> Task<Result<R>>
where
    Fut: Future<Output = Result<R>> + Send + 'static,
    R: Send + 'static,
{
    let checked = check(project, repository, cx);
    let project = project.clone();
    let repository = repository.clone();
    cx.spawn(async move |cx| {
        let store = checked?;
        save_buffers(&project, &repository, &paths, cx).await?;
        let result = repository
            .update(cx, |repository, _| {
                let work_directory = repository.work_directory_abs_path.to_path_buf();
                let names = paths
                    .iter()
                    .map(|path| path.as_unix_str().to_string())
                    .collect();
                let status = match operation {
                    "shelve" => "Shelving Changes",
                    _ => "Unshelving Changes",
                };
                repository.send_recorded_job(
                    operation,
                    operation,
                    paths,
                    Some(status.into()),
                    move |state, cx| async move {
                        let shelf = open(state, work_directory, store)?;
                        cx.background_spawn(async move { job(shelf, names).await })
                            .await
                    },
                )
            })
            .await
            .context("the repository was closed")?;
        cx.update(shelves_changed);
        result
    })
}

/// Shelving works on the files, so what is only in an editor has to be saved first.
async fn save_buffers(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    paths: &[RepoPath],
    cx: &mut AsyncApp,
) -> Result<()> {
    let is_selected = |buffer: &Buffer, cx: &App| {
        let absolute_path = buffer.file()?.as_local()?.abs_path(cx);
        let path = repository.read(cx).abs_path_to_repo_path(&absolute_path)?;
        is_named(&path, paths).then_some(absolute_path)
    };
    let save = project.update(cx, |project, cx| {
        let mut buffers = HashSet::default();
        for buffer in project.opened_buffers(cx) {
            let state = buffer.read(cx);
            if !state.is_dirty() {
                continue;
            }
            let Some(path) = is_selected(state, cx) else {
                continue;
            };
            let name = file_name(&path);
            if state.has_conflict() {
                bail!("“{name}” was changed on disk and in the editor. Save or reload it first");
            }
            // Saving would bring back a file that the user deleted.
            if state
                .file()
                .is_some_and(|file| file.disk_state().is_deleted())
            {
                bail!("“{name}” was deleted but has unsaved changes. Save or close it first");
            }
            buffers.insert(buffer);
        }
        Ok(project.save_buffers(buffers, cx))
    })?;
    save.await.context("saving the open files")?;
    let unsaved = project.read_with(cx, |project, cx| {
        project.opened_buffers(cx).into_iter().find_map(|buffer| {
            let buffer = buffer.read(cx);
            if buffer.is_dirty() {
                is_selected(buffer, cx)
            } else {
                None
            }
        })
    });
    if let Some(path) = unsaved {
        bail!("“{}” could not be saved", file_name(&path));
    }
    Ok(())
}

/// Names that differ only in case can be the same file.
fn is_named(path: &RelPath, paths: &[RepoPath]) -> bool {
    let name = path.as_unix_str().to_lowercase();
    paths
        .iter()
        .any(|path| path.as_unix_str().to_lowercase() == name)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(all(test, unix))]
#[path = "project_shelf_tests.rs"]
mod tests;
