//! The dialogs for shelving and unshelving, and what is shown about their results.

use crate::{
    git_panel::GitPanel,
    shelf_tree::{
        DiffPreviewer, DiffTexts, FileChecklist, FileChecklistEvent, TreeFile, count_of_files,
        diff_texts,
    },
};
use anyhow::{Context as _, Result};
use collections::BTreeSet;
use editor::Editor;
use futures::{FutureExt as _, StreamExt as _, channel::mpsc, select_biased};
use git::repository::RepoPath;
use git_ui_core::notifications::show_error_toast;
use gpui::{
    App, AppContext as _, AsyncWindowContext, ClipboardItem, Context, DismissEvent, Entity,
    EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, PathPromptOptions, Render,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use merge_editor::ConflictsDialog;
use notifications::status_toast::StatusToast;
use project::{
    DirectoryLister, Project,
    git_store::{Repository, RepositoryEvent},
};
use settings::{RegisterSetting, Settings};
use shelf::{ChangeKind, Shelf, ShelfSide, ShelveOutcome, UnshelveOutcome};
use std::{path::Path, time::Duration};
use ui::{Checkbox, Headline, HeadlineSize, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, OpenPathPromptMode, Workspace};
use zed_actions::shelf::{ImportPatches, ShelveChanges, ShelveSilently, ShowShelf, Unshelve};

const DEFAULT_NAME: &str = "Uncommitted changes";
/// How long the status may take to show the conflicts that unshelving left.
const CONFLICTS_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub(crate) struct ShelfSettings {
    pub remove_applied_files: bool,
}

impl Settings for ShelfSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            remove_applied_files: content
                .shelf
                .as_ref()
                .and_then(|shelf| shelf.remove_applied_files)
                .unwrap_or(false),
        }
    }
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ShelveChanges, window, cx| {
        if let Some(repository) = supported_repository(workspace, cx) {
            open_shelve_dialog(workspace, repository, Vec::new(), window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ShelveSilently, window, cx| {
        if let Some(repository) = supported_repository(workspace, cx) {
            shelve_silently(workspace, repository, Vec::new(), window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ShowShelf, window, cx| {
        show_shelf(workspace, window, cx);
    });
    // Without a selected shelf there is nothing to apply yet.
    workspace.register_action(|workspace, _: &Unshelve, window, cx| {
        show_shelf(workspace, window, cx);
    });
    workspace.register_action(|workspace, _: &ImportPatches, window, cx| {
        if let Some(repository) = supported_repository(workspace, cx) {
            import_patches(workspace, repository, window, cx);
        }
    });
}

/// The active repository, or an explanation why there is none to work with.
fn supported_repository(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<Entity<Repository>> {
    let project = workspace.project().read(cx);
    if let Some(reason) = shelf::unsupported_reason(project, cx) {
        show_message(workspace, reason, cx);
        return None;
    }
    let repository = project.active_repository(cx);
    if repository.is_none() {
        show_message(workspace, "The project has no Git repository", cx);
    }
    repository
}

fn show_shelf(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some(panel) = workspace.focus_panel::<GitPanel>(window, cx) {
        panel.update(cx, |panel, cx| panel.activate_shelf_tab(window, cx));
    }
}

pub(crate) fn show_message(
    workspace: &mut Workspace,
    message: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let toast = StatusToast::new(message, cx, |toast, _| {
        toast.icon(
            Icon::new(IconName::Info)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
    });
    workspace.toggle_status_toast(toast, cx);
}

/// Stays until it is dismissed.
pub(crate) fn show_problem(
    workspace: &mut Workspace,
    message: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let toast = StatusToast::new(message, cx, |toast, _| {
        toast
            .icon(
                Icon::new(IconName::XCircle)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .auto_dismiss(false)
            .dismiss_button(true)
    });
    workspace.toggle_status_toast(toast, cx);
}

/// Shows an error of an operation that the user started.
pub(crate) fn report<R: 'static>(
    workspace: WeakEntity<Workspace>,
    title: &'static str,
    task: Task<Result<R>>,
    on_success: impl FnOnce(&mut Workspace, R, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            workspace
                .update_in(cx, |workspace, window, cx| match result {
                    Ok(result) => on_success(workspace, result, window, cx),
                    Err(error) => show_problem(workspace, format!("{title}: {error:#}"), cx),
                })
                .log_err();
        })
        .detach();
}

fn patch_file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    format!("{name}.patch")
}

/// Asks where to save the patch.
pub(crate) fn save_patch(
    workspace: &mut Workspace,
    name: &str,
    patch: Task<Result<Vec<u8>>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let fs = project.read(cx).fs().clone();
    let lister = DirectoryLister::Local(project, fs.clone());
    let chosen = workspace.prompt_for_new_path(lister, Some(patch_file_name(name)), window, cx);
    let written = cx.background_spawn(async move {
        let patch = patch.await?;
        let Some(path) = chosen.await?.and_then(|paths| paths.into_iter().next()) else {
            return Ok(None);
        };
        fs.write(&path, &patch).await?;
        anyhow::Ok(Some(path))
    });
    report(
        cx.weak_entity(),
        "Cannot create a patch",
        written,
        |workspace, path, _, cx| {
            if let Some(path) = path {
                show_message(workspace, format!("Created {}", path.display()), cx);
            }
        },
        window,
        cx,
    );
}

pub(crate) fn copy_patch(
    workspace: WeakEntity<Workspace>,
    patch: Task<Result<Vec<u8>>>,
    window: &mut Window,
    cx: &mut App,
) {
    let text = cx.background_spawn(async move {
        String::from_utf8(patch.await?).ok().context(
            "The patch contains text that is not Unicode, which the clipboard would damage. \
             Use Create Patch… instead",
        )
    });
    report(
        workspace,
        "Cannot copy the patch",
        text,
        |workspace, text, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            show_message(workspace, "Patch copied to the clipboard", cx);
        },
        window,
        cx,
    );
}

struct ChangedFile {
    file: TreeFile,
    is_untracked: bool,
}

/// Files of the last commit that only have changes in an editor, which Git does not know yet.
/// Shelving saves them first.
fn unsaved_paths(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    cx: &mut App,
) -> Task<Vec<RepoPath>> {
    let candidates: BTreeSet<RepoPath> = project
        .read(cx)
        .opened_buffers(cx)
        .into_iter()
        .filter_map(|buffer| {
            let buffer = buffer.read(cx);
            if !buffer.is_dirty() {
                return None;
            }
            let path = buffer.file()?.as_local()?.abs_path(cx);
            let repository = repository.read(cx);
            let path = repository.abs_path_to_repo_path(&path)?;
            repository.status_for_path(&path).is_none().then_some(path)
        })
        .collect();
    let committed: Vec<_> = candidates
        .into_iter()
        .map(|path| {
            let text = merge_editor::git_ops::load_revision_text(
                repository,
                "HEAD".into(),
                path.clone(),
                cx,
            );
            (path, text)
        })
        .collect();
    cx.background_spawn(async move {
        let mut paths = Vec::new();
        for (path, text) in committed {
            // New files are only shelved when the user selects them.
            if text.await.log_err().flatten().is_some() {
                paths.push(path);
            }
        }
        paths
    })
}

/// The changes that Git reports, and `unsaved` files.
fn changed_files(repository: &Repository, unsaved: Vec<RepoPath>) -> Vec<ChangedFile> {
    let mut files: Vec<_> = repository
        .cached_status()
        .map(|entry| ChangedFile {
            is_untracked: entry.status.is_untracked(),
            file: TreeFile {
                path: entry.repo_path.as_unix_str().to_string().into(),
                kind: if entry.status.is_created() || entry.status.is_untracked() {
                    ChangeKind::Added
                } else if entry.status.is_deleted() {
                    ChangeKind::Deleted
                } else {
                    ChangeKind::Modified
                },
            },
        })
        .collect();
    for path in unsaved {
        let path = SharedString::from(path.as_unix_str().to_string());
        if files.iter().all(|changed| changed.file.path != path) {
            files.push(ChangedFile {
                is_untracked: false,
                file: TreeFile {
                    path,
                    kind: ChangeKind::Modified,
                },
            });
        }
    }
    files.sort_by(|left, right| left.file.path.cmp(&right.file.path));
    files
}

pub(crate) fn repo_paths(paths: &[SharedString]) -> Result<Vec<RepoPath>> {
    paths
        .iter()
        .map(|path| RepoPath::new(path.as_ref()))
        .collect()
}

/// `selection` are the files that are checked at first. If it is empty, these are all files that
/// Git tracks.
pub(crate) fn open_shelve_dialog(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    selection: Vec<RepoPath>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(reason) = shelf::unsupported_reason(workspace.project().read(cx), cx) {
        show_message(workspace, reason, cx);
        return;
    }
    let project = workspace.project().clone();
    let unsaved = unsaved_paths(&project, &repository, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let unsaved = unsaved.await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                let files = changed_files(repository.read(cx), unsaved);
                if files.is_empty() {
                    show_message(workspace, "No changes to shelve", cx);
                    return;
                }
                let workspace_handle = cx.weak_entity();
                workspace.toggle_modal(window, cx, |window, cx| {
                    ShelveDialog::new(
                        project,
                        repository,
                        workspace_handle,
                        files,
                        selection,
                        window,
                        cx,
                    )
                });
            })
            .log_err();
    })
    .detach();
}

/// Shelves `selection`, or if it is empty every changed file that Git tracks.
pub(crate) fn shelve_silently(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    selection: Vec<RepoPath>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(reason) = shelf::unsupported_reason(workspace.project().read(cx), cx) {
        show_message(workspace, reason, cx);
        return;
    }
    let project = workspace.project().clone();
    let is_everything = selection.is_empty();
    let unsaved = if is_everything {
        unsaved_paths(&project, &repository, cx)
    } else {
        Task::ready(Vec::new())
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let unsaved = unsaved.await;
        let workspace_handle = workspace.clone();
        workspace
            .update_in(cx, |workspace, window, cx| {
                let paths = if is_everything {
                    let paths: Vec<_> = changed_files(repository.read(cx), unsaved)
                        .into_iter()
                        .filter(|changed| !changed.is_untracked)
                        .map(|changed| changed.file.path)
                        .collect();
                    match repo_paths(&paths) {
                        Ok(paths) => paths,
                        Err(error) => {
                            show_problem(
                                workspace,
                                format!("Cannot shelve changes: {error:#}"),
                                cx,
                            );
                            return;
                        }
                    }
                } else {
                    selection
                };
                if paths.is_empty() {
                    show_message(workspace, "No changes to shelve", cx);
                    return;
                }
                shelve(
                    workspace_handle,
                    &project,
                    &repository,
                    DEFAULT_NAME.to_string(),
                    paths,
                    window,
                    cx,
                );
            })
            .log_err();
    })
    .detach();
}

fn shelve(
    workspace: WeakEntity<Workspace>,
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    name: String,
    paths: Vec<RepoPath>,
    window: &mut Window,
    cx: &mut App,
) {
    let task = shelf::shelve(project, repository, name, paths, cx);
    report(
        workspace,
        "Cannot shelve changes",
        task,
        |workspace, outcome, _, cx| show_shelved(workspace, outcome, cx),
        window,
        cx,
    );
}

fn show_shelved(workspace: &mut Workspace, outcome: ShelveOutcome, cx: &mut Context<Workspace>) {
    if !outcome.not_reverted.is_empty() {
        let files: Vec<_> = outcome
            .not_reverted
            .iter()
            .map(|file| format!("{}: {}", file.path, file.reason))
            .collect();
        show_problem(
            workspace,
            format!(
                "“{}” is on the shelf, but {} not reverted. {}",
                outcome.shelf.name,
                match files.len() {
                    1 => "1 file was".to_string(),
                    count => format!("{count} files were"),
                },
                files.join("\n")
            ),
            cx,
        );
        return;
    }
    let message = format!(
        "Shelved {}: {}",
        count_of_files(outcome.shelf.files.len()),
        outcome.shelf.name
    );
    let workspace_handle = cx.weak_entity();
    let toast = StatusToast::new(message, cx, |toast, _| {
        toast
            .icon(
                Icon::new(IconName::Check)
                    .size(IconSize::Small)
                    .color(Color::Success),
            )
            .action("Show Shelf", move |window, cx| {
                workspace_handle
                    .update(cx, |workspace, cx| show_shelf(workspace, window, cx))
                    .log_err();
            })
    });
    workspace.toggle_status_toast(toast, cx);
}

/// Applies files of a shelf and opens the merge view if there are conflicts.
pub(crate) fn unshelve(
    workspace: WeakEntity<Workspace>,
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    shelf: &Shelf,
    paths: Vec<RepoPath>,
    is_applied_removed: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let task = shelf::unshelve(
        project,
        repository,
        shelf.id.clone(),
        paths,
        is_applied_removed,
        cx,
    );
    let name = shelf.name.clone();
    let repository = repository.clone();
    report(
        workspace,
        "Cannot unshelve changes",
        task,
        move |workspace, outcome, window, cx| {
            show_unshelved(workspace, &name, &outcome, cx);
            if !outcome.conflicted.is_empty() {
                resolve_conflicts(repository, outcome.conflicted, window, cx);
            }
        },
        window,
        cx,
    );
}

fn unshelved_message(name: &str, outcome: &UnshelveOutcome) -> (String, bool) {
    let mut messages = Vec::new();
    if outcome.conflicted.is_empty() {
        messages.push(format!(
            "Unshelved “{name}”: {} changed",
            count_of_files(outcome.applied.len())
        ));
    } else {
        let mut files = outcome
            .conflicted
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if outcome.conflicted.len() > 3 {
            files.push('…');
        }
        messages.push(format!(
            "Unshelved “{name}”: {} with conflicts ({files})",
            count_of_files(outcome.conflicted.len())
        ));
    }
    for file in &outcome.failed {
        messages.push(format!("{} was left alone: {}", file.path, file.reason));
    }
    if !outcome.without_staged.is_empty() {
        messages.push(format!(
            "What was staged of {} could not be staged again and is only on the shelf",
            outcome.without_staged.join(", ")
        ));
    }
    if let Some(error) = &outcome.removal_error {
        messages.push(format!(
            "The files could not be removed from the shelf: {error}"
        ));
    }
    let is_problem = messages.len() > 1;
    (messages.join("\n"), is_problem)
}

fn show_unshelved(
    workspace: &mut Workspace,
    name: &str,
    outcome: &UnshelveOutcome,
    cx: &mut Context<Workspace>,
) {
    let (message, is_problem) = unshelved_message(name, outcome);
    if is_problem {
        show_problem(workspace, message, cx);
    } else if outcome.conflicted.is_empty() {
        show_message(workspace, message, cx);
    } else {
        let workspace_handle = cx.weak_entity();
        let toast = StatusToast::new(message, cx, |toast, _| {
            toast
                .icon(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .auto_dismiss(false)
                .dismiss_button(true)
                .action("Resolve…", move |window, cx| {
                    workspace_handle
                        .update(cx, |workspace, cx| {
                            ConflictsDialog::show(workspace, window, cx)
                        })
                        .log_err();
                })
        });
        workspace.toggle_status_toast(toast, cx);
    }
}

/// Shows why a Git operation failed. One that stopped at conflicts has not failed, so its conflicts
/// are shown instead.
pub(crate) async fn report_git_failure(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    had_conflicts: bool,
    command: impl Into<SharedString>,
    error: anyhow::Error,
    cx: &mut AsyncWindowContext,
) {
    let command = command.into();
    log::error!("git {command} failed: {error:#}");
    if !had_conflicts {
        let refreshed = repository.update(cx, |repository, cx| {
            repository.refresh(cx);
            repository.barrier()
        });
        refreshed.await.log_err();
        if repository.read_with(cx, |repository, _| has_conflicts(repository)) {
            repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
            workspace.update_in(cx, ConflictsDialog::show).log_err();
            return;
        }
    }
    if let Some(workspace) = workspace.upgrade() {
        cx.update(|_, cx| show_error_toast(workspace, command, error, cx))
            .log_err();
    }
}

/// Restores the changes of a stash, and keeps the stash unless `drops_stash`.
pub(crate) fn unstash(
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    index: Option<usize>,
    drops_stash: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let had_conflicts = has_conflicts(repository.read(cx));
    window
        .spawn(cx, async move |cx| {
            let result = repository
                .update(cx, |repository, cx| {
                    if drops_stash {
                        repository.stash_pop(index, cx)
                    } else {
                        repository.stash_apply(index, cx)
                    }
                })
                .await;
            if let Err(error) = result {
                let command = if drops_stash {
                    "stash pop"
                } else {
                    "stash apply"
                };
                report_git_failure(&workspace, &repository, had_conflicts, command, error, cx)
                    .await;
            }
        })
        .detach();
}

pub(crate) fn has_conflicts(repository: &Repository) -> bool {
    repository.status_summary().conflict > 0
}

/// The list of conflicts is made from the status, which is updated some time after the files.
pub(crate) fn resolve_conflicts(
    repository: Entity<Repository>,
    paths: Vec<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
    let has_conflicts = move |repository: &Repository| {
        repository.cached_status().any(|entry| {
            entry.status.is_conflicted()
                && paths
                    .iter()
                    .any(|path| path == entry.repo_path.as_unix_str())
        })
    };
    if has_conflicts(repository.read(cx)) {
        cx.defer_in(window, ConflictsDialog::show);
        return;
    }
    let (sender, mut receiver) = mpsc::unbounded();
    let subscription = cx.subscribe(&repository, move |_, repository, event, cx| {
        if matches!(event, RepositoryEvent::StatusesChanged) && has_conflicts(repository.read(cx)) {
            sender.unbounded_send(()).ok();
        }
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let _subscription = subscription;
        let mut timeout = cx.background_executor().timer(CONFLICTS_TIMEOUT).fuse();
        select_biased! {
            found = receiver.next().fuse() => {
                if found.is_some() {
                    workspace.update_in(cx, ConflictsDialog::show).log_err();
                }
            }
            _ = timeout => {}
        }
    })
    .detach();
}

/// Both sides of an uncommitted change.
pub(crate) fn working_copy_texts(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    path: &str,
    cx: &mut App,
) -> Task<Result<DiffTexts>> {
    let repo_path = match RepoPath::new(path) {
        Ok(repo_path) => repo_path,
        Err(error) => return Task::ready(Err(error)),
    };
    let absolute_path = repository.read(cx).repo_path_to_abs_path(&repo_path);
    let committed =
        merge_editor::git_ops::load_revision_text(repository, "HEAD".into(), repo_path, cx);
    let open_text = project
        .read(cx)
        .opened_buffers(cx)
        .into_iter()
        .find_map(|buffer| {
            let buffer = buffer.read(cx);
            let file = buffer.file()?.as_local()?;
            (file.abs_path(cx) == absolute_path && !file.disk_state().is_deleted())
                .then(|| buffer.text().into_bytes())
        });
    let fs = project.read(cx).fs().clone();
    cx.background_spawn(async move {
        let committed = committed.await?;
        // Bytes that are not text were replaced.
        if committed
            .as_ref()
            .is_some_and(|text| text.contains(char::REPLACEMENT_CHARACTER))
        {
            return Ok(None);
        }
        let current = match open_text {
            Some(text) => Some(text),
            None => match fs.metadata(&absolute_path).await? {
                Some(metadata) if metadata.is_dir || metadata.is_symlink => return Ok(None),
                Some(_) => Some(fs.load_bytes(&absolute_path).await?),
                None => None,
            },
        };
        Ok(diff_texts(committed.map(String::into_bytes), current))
    })
}

/// Both sides of a shelved change.
pub(crate) fn shelved_texts(
    repository: &Entity<Repository>,
    id: &str,
    path: &str,
    cx: &mut App,
) -> Task<Result<DiffTexts>> {
    let store = shelf::store_of(repository.read(cx), cx);
    let id = id.to_string();
    let path = path.to_string();
    cx.background_spawn(async move {
        let store = store?;
        Ok(diff_texts(
            store.file_content(&id, &path, ShelfSide::Base)?,
            store.file_content(&id, &path, ShelfSide::Shelved)?,
        ))
    })
}

/// Lets the user choose patch files and puts each of them on the shelf.
pub(crate) fn import_patches(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(reason) = shelf::unsupported_reason(workspace.project().read(cx), cx) {
        show_message(workspace, reason, cx);
        return;
    }
    let project = workspace.project().clone();
    let lister = DirectoryLister::Local(project.clone(), project.read(cx).fs().clone());
    let paths = workspace.prompt_for_open_path(
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import".into()),
        },
        lister,
        OpenPathPromptMode::SelectPath,
        window,
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        let Some(chosen) = paths.await.log_err().flatten() else {
            return;
        };
        let mut imported = 0;
        let mut errors = Vec::new();
        for path in chosen.paths {
            match import_patch(&project, &repository, &path, cx).await {
                Ok(_) => imported += 1,
                Err(error) => errors.push(format!("{}: {error:#}", path.display())),
            }
        }
        workspace
            .update_in(cx, |workspace, window, cx| {
                if imported > 0 {
                    show_shelf(workspace, window, cx);
                }
                if errors.is_empty() {
                    let count = match imported {
                        1 => "1 patch".to_string(),
                        count => format!("{count} patches"),
                    };
                    show_message(workspace, format!("Imported {count} to the shelf"), cx);
                } else {
                    show_problem(
                        workspace,
                        format!("Cannot import {}", errors.join("\n")),
                        cx,
                    );
                }
            })
            .log_err();
    })
    .detach();
}

async fn import_patch(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    path: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<Shelf> {
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let patch = fs.load_bytes(path).await?;
    let name = path
        .file_stem()
        .context("the file has no name")?
        .to_string_lossy()
        .into_owned();
    cx.update(|_, cx| shelf::import(project, repository, name, patch, cx))?
        .await
}

pub(crate) fn dialog_frame(
    title: impl Into<SharedString>,
    has_preview: bool,
    cx: &App,
) -> gpui::Div {
    v_flex()
        .elevation_3(cx)
        .w(if has_preview { px(900.) } else { px(540.) })
        .p_4()
        .gap_3()
        .child(Headline::new(title).size(HeadlineSize::XSmall))
}

pub(crate) fn text_field(editor: &Entity<Editor>, cx: &App) -> impl IntoElement {
    div()
        .flex_1()
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().colors().border)
        .child(editor.clone())
}

pub(crate) struct ShelveDialog {
    project: Entity<Project>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    pub(crate) checklist: Entity<FileChecklist>,
    pub(crate) name_editor: Entity<Editor>,
    pub(crate) previewer: Entity<DiffPreviewer>,
    has_preview: bool,
    _subscriptions: [Subscription; 2],
}

impl ShelveDialog {
    fn new(
        project: Entity<Project>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        files: Vec<ChangedFile>,
        selection: Vec<RepoPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let checked = files
            .iter()
            .enumerate()
            .filter(|(_, changed)| {
                if selection.is_empty() {
                    !changed.is_untracked
                } else {
                    selection
                        .iter()
                        .any(|path| path.as_unix_str() == changed.file.path.as_ref())
                }
            })
            .map(|(index, _)| index)
            .collect();
        let files = files.into_iter().map(|changed| changed.file).collect();
        let root_label = repository.read(cx).display_name();
        let checklist = cx.new(|cx| FileChecklist::new(root_label, files, checked, false, cx));
        let name_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(DEFAULT_NAME, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        let previewer = cx.new(|_| DiffPreviewer::new(project.clone(), workspace.clone()));
        let subscriptions = [
            cx.subscribe_in(&checklist, window, Self::on_checklist_event),
            cx.subscribe(&name_editor, |_, _, event: &editor::EditorEvent, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    cx.notify();
                }
            }),
        ];
        Self {
            project,
            repository,
            workspace,
            checklist,
            name_editor,
            previewer,
            has_preview: false,
            _subscriptions: subscriptions,
        }
    }

    fn on_checklist_event(
        &mut self,
        _: &Entity<FileChecklist>,
        event: &FileChecklistEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let FileChecklistEvent::ShowDiff(index) = event
            && let Some(file) = self.checklist.read(cx).files().get(*index).cloned()
        {
            let texts = working_copy_texts(&self.project, &self.repository, &file.path, cx);
            self.previewer.update(cx, |previewer, cx| {
                previewer.show(
                    file.path,
                    ("Last commit".into(), "Your version".into()),
                    texts,
                    window,
                    cx,
                )
            });
            self.has_preview = true;
        }
        cx.notify();
    }

    fn name(&self, cx: &App) -> String {
        self.name_editor.read(cx).text(cx).trim().to_string()
    }

    fn can_confirm(&self, cx: &App) -> bool {
        !self.name(cx).is_empty() && !self.checklist.read(cx).checked_paths().is_empty()
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_confirm(cx) {
            return;
        }
        let Some(paths) = repo_paths(&self.checklist.read(cx).checked_paths()).log_err() else {
            return;
        };
        shelve(
            self.workspace.clone(),
            &self.project,
            &self.repository,
            self.name(cx),
            paths,
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }

    pub(crate) fn summary(&self, cx: &App) -> String {
        let checklist = self.checklist.read(cx);
        let count = checklist.checked_paths().len();
        let total = checklist.files().len();
        format!(
            "{count} of {total} {} will be shelved and reverted in the working tree.",
            if total == 1 { "file" } else { "files" }
        )
    }
}

impl EventEmitter<DismissEvent> for ShelveDialog {}
impl ModalView for ShelveDialog {}

impl Focusable for ShelveDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name_editor.focus_handle(cx)
    }
}

impl Render for ShelveDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dialog_frame("Shelve Changes", self.has_preview, cx)
            .key_context("ShelveDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            // In the list the other key shows a diff.
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.confirm(&menu::Confirm, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &editor::actions::Tab, window, cx| {
                this.checklist.focus_handle(cx).focus(window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    this.name_editor.focus_handle(cx).focus(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(Label::new(self.summary(cx)).size(LabelSize::Small))
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new("Files to shelve").size(LabelSize::Small))
                    .child(div().h(px(240.)).child(self.checklist.clone())),
            )
            .when(self.has_preview, |dialog| {
                dialog.child(div().h(px(260.)).child(self.previewer.clone()))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("Name:").size(LabelSize::Small))
                    .child(text_field(&self.name_editor, cx)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "shelve",
                        "Shelve Changes",
                        self.can_confirm(cx),
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                        cx,
                    )),
            )
    }
}

pub(crate) fn tree_files(shelf: &Shelf) -> Vec<TreeFile> {
    shelf
        .files
        .iter()
        .map(|file| TreeFile {
            path: file.path.clone().into(),
            kind: file.kind(),
        })
        .collect()
}

pub(crate) struct UnshelveDialog {
    project: Entity<Project>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    shelf: Shelf,
    pub(crate) checklist: Entity<FileChecklist>,
    pub(crate) is_applied_removed: bool,
    previewer: Entity<DiffPreviewer>,
    has_preview: bool,
    _subscription: Subscription,
}

impl UnshelveDialog {
    /// `selection` are the files that are checked at first, or `None` for all.
    pub fn new(
        project: Entity<Project>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        shelf: Shelf,
        selection: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let checked = shelf
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| {
                selection
                    .as_ref()
                    .is_none_or(|selection| selection.contains(&file.path))
            })
            .map(|(index, _)| index)
            .collect();
        let root_label = repository.read(cx).display_name();
        let files = tree_files(&shelf);
        let checklist = cx.new(|cx| FileChecklist::new(root_label, files, checked, true, cx));
        let previewer = cx.new(|_| DiffPreviewer::new(project.clone(), workspace.clone()));
        let subscription = cx.subscribe_in(&checklist, window, Self::on_checklist_event);
        Self {
            project,
            repository,
            workspace,
            shelf,
            checklist,
            is_applied_removed: ShelfSettings::get_global(cx).remove_applied_files,
            previewer,
            has_preview: false,
            _subscription: subscription,
        }
    }

    fn on_checklist_event(
        &mut self,
        _: &Entity<FileChecklist>,
        event: &FileChecklistEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let FileChecklistEvent::ShowDiff(index) = event
            && let Some(file) = self.checklist.read(cx).files().get(*index).cloned()
        {
            let texts = shelved_texts(&self.repository, &self.shelf.id, &file.path, cx);
            self.previewer.update(cx, |previewer, cx| {
                previewer.show(
                    file.path,
                    ("Shelved base".into(), "Shelved version".into()),
                    texts,
                    window,
                    cx,
                )
            });
            self.has_preview = true;
        }
        cx.notify();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let checked = self.checklist.read(cx).checked_paths();
        if checked.is_empty() {
            return;
        }
        let Some(paths) = repo_paths(&checked).log_err() else {
            return;
        };
        unshelve(
            self.workspace.clone(),
            &self.project,
            &self.repository,
            &self.shelf,
            paths,
            self.is_applied_removed,
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for UnshelveDialog {}
impl ModalView for UnshelveDialog {}

impl Focusable for UnshelveDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.checklist.focus_handle(cx)
    }
}

impl Render for UnshelveDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_confirm = !self.checklist.read(cx).checked_paths().is_empty();
        dialog_frame("Unshelve Changes", self.has_preview, cx)
            .key_context("UnshelveDialog")
            .on_action(cx.listener(Self::cancel))
            // In the list this key shows a diff.
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.confirm(&menu::Confirm, window, cx)
            }))
            .child(Label::new(self.shelf.name.clone()).single_line())
            .child(
                v_flex()
                    .gap_1()
                    .child(Label::new("Files to unshelve").size(LabelSize::Small))
                    .child(div().h(px(240.)).child(self.checklist.clone())),
            )
            .when(self.has_preview, |dialog| {
                dialog.child(div().h(px(260.)).child(self.previewer.clone()))
            })
            .child(
                Checkbox::new("remove-applied", self.is_applied_removed.into())
                    .label("Remove successfully applied files from the shelf")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.is_applied_removed = *state == ToggleState::Selected;
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "unshelve",
                        "Unshelve",
                        can_confirm,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                        cx,
                    )),
            )
    }
}

pub(crate) struct RenameShelfDialog {
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    id: String,
    pub(crate) name_editor: Entity<Editor>,
}

impl RenameShelfDialog {
    pub fn new(
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        shelf: &Shelf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            repository,
            workspace,
            id: shelf.id.clone(),
            name_editor: cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(shelf.name.clone(), window, cx);
                editor.select_all(&Default::default(), window, cx);
                editor
            }),
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_editor.read(cx).text(cx).trim().to_string();
        if name.is_empty() {
            return;
        }
        let id = self.id.clone();
        let renamed =
            shelf::change_store(&self.repository, move |store| store.rename(&id, &name), cx);
        report(
            self.workspace.clone(),
            "Cannot rename the shelf",
            renamed,
            |_, (), _, _| {},
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for RenameShelfDialog {}
impl ModalView for RenameShelfDialog {}

impl Focusable for RenameShelfDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name_editor.focus_handle(cx)
    }
}

impl Render for RenameShelfDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dialog_frame("Rename Shelved Changes", false, cx)
            .key_context("RenameShelfDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("Name:").size(LabelSize::Small))
                    .child(text_field(&self.name_editor, cx)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "rename",
                        "Rename",
                        true,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                        cx,
                    )),
            )
    }
}

/// The default button of a dialog, in the accent color of the Commit button.
pub(crate) fn confirm_button(
    id: &'static str,
    label: &'static str,
    is_enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let accent_fill = cx.theme().colors().border_focused;
    div()
        .id(id)
        .debug_selector(move || format!("dialog-button-{id}"))
        .px_3()
        .py_1()
        .rounded_md()
        .text_ui(cx)
        .font_weight(gpui::FontWeight::MEDIUM)
        .map(|this| {
            if is_enabled {
                this.bg(accent_fill)
                    .text_color(gpui::white())
                    .cursor_pointer()
                    .hover(|style| style.bg(accent_fill.opacity(0.9)))
                    .on_click(on_click)
            } else {
                this.bg(accent_fill.opacity(0.45))
                    .text_color(gpui::white().opacity(0.7))
            }
        })
        .child(label)
}
