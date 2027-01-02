//! Runs Update Project, Pull, Merge and Rebase, and says what they did.

use crate::{
    git_graph::open_or_reuse_graph,
    git_panel::{GitPanel, RemoteOperationKind},
    shelf_ui::{report_git_failure, resolve_conflicts, show_message, show_problem},
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use git::{
    integrate::{IntegrationCommand, IntegrationOutcome, IntegrationReport},
    operation::Refusal,
    repository::LogSource,
};
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, SharedString, WeakEntity, Window,
};
use project::git_store::{Repository, RepositoryId};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{
    Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

pub(crate) struct Integration {
    pub repository: Entity<Repository>,
    pub command: IntegrationCommand,
}

/// What the message after a successful run is about.
#[derive(Clone)]
pub(crate) enum Purpose {
    Update,
    Pull,
    Merge,
    /// With the message of a finished rebase.
    Rebase(SharedString),
}

struct IntegrationNotice;

/// The repositories of the project in the order of their paths, so that a repository comes before
/// those inside it.
pub(crate) fn repositories(workspace: &Workspace, cx: &App) -> Vec<Entity<Repository>> {
    let git_store = workspace.project().read(cx).git_store().read(cx);
    let mut repositories = git_store
        .repositories()
        .values()
        .cloned()
        .collect::<Vec<_>>();
    repositories.sort_by(|first, second| {
        first
            .read(cx)
            .work_directory_abs_path
            .cmp(&second.read(cx).work_directory_abs_path)
    });
    repositories
}

/// Git reads the files on disk, so what is only in the editors is written first.
fn save_buffers(
    workspace: &WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<gpui::Task<Result<()>>> {
    workspace.update(cx, |workspace, cx| {
        workspace.project().clone().update(cx, |project, cx| {
            let dirty = project
                .opened_buffers(cx)
                .into_iter()
                .filter(|buffer| {
                    let buffer = buffer.read(cx);
                    // One whose file has changed since would overwrite that change.
                    buffer.is_dirty() && !buffer.has_conflict() && buffer.file().is_some()
                })
                .collect::<HashSet<_>>();
            project.save_buffers(dirty, cx)
        })
    })
}

async fn run_one(
    workspace: &WeakEntity<Workspace>,
    integration: &Integration,
    cx: &mut AsyncWindowContext,
) -> Result<IntegrationReport> {
    let repository = integration.repository.clone();
    let command = integration.command.clone();
    if !command.needs_remote() {
        return repository
            .update(cx, |repository, _| repository.integrate(command, None))
            .await?;
    }
    let label = command.label();
    workspace
        .update_in(cx, |workspace, window, cx| {
            let panel = workspace
                .panel::<GitPanel>(cx)
                .context("The Commit tool window is not available")?;
            anyhow::Ok(panel.update(cx, |panel, cx| {
                panel.run_remote_operation(
                    RemoteOperationKind::Pull,
                    label,
                    async move |askpass, cx| {
                        repository
                            .update(cx, |repository, _| {
                                repository.integrate(command, Some(askpass))
                            })
                            .await?
                    },
                    window,
                    cx,
                )
            }))
        })??
        .await
}

fn counted(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

struct Updated {
    repository: RepositoryId,
    range: Option<String>,
    commits: usize,
    files: usize,
}

pub(crate) fn run(
    workspace: WeakEntity<Workspace>,
    integrations: Vec<Integration>,
    purpose: Purpose,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = save_buffers(&workspace, cx)?.await {
                let message = format!("Not run, since a file could not be saved: {error}");
                return workspace.update(cx, |workspace, cx| show_problem(workspace, message, cx));
            }
            let mut updated = Vec::new();
            let mut conflicts = None;
            let mut ready = None;
            let mut is_paused = false;
            let mut has_failed = false;
            let mut succeeded = 0;
            for integration in &integrations {
                let report = match run_one(&workspace, integration, cx).await {
                    Ok(report) => report,
                    Err(error) => {
                        has_failed = true;
                        if let Some(refusal) = error.downcast_ref::<Refusal>() {
                            let reason = refusal.to_string();
                            workspace
                                .update(cx, |workspace, cx| show_problem(workspace, reason, cx))?;
                        } else {
                            report_git_failure(
                                &workspace,
                                &integration.repository,
                                false,
                                integration.command.label(),
                                error,
                                cx,
                            )
                            .await;
                        }
                        continue;
                    }
                };
                succeeded += 1;
                let repository = integration
                    .repository
                    .read_with(cx, |repository, _| repository.id);
                if !report.restore_conflicts.is_empty() {
                    workspace.update(cx, |workspace, cx| {
                        show_problem(
                            workspace,
                            "Your local changes could not be restored without conflicts. They are \
                             also kept in a stash.",
                            cx,
                        )
                    })?;
                    conflicts = Some((integration.repository.clone(), report.restore_conflicts));
                }
                match report.outcome {
                    IntegrationOutcome::Conflicts(paths) => {
                        conflicts = Some((integration.repository.clone(), paths));
                    }
                    IntegrationOutcome::Updated => updated.push(Updated {
                        repository,
                        range: report
                            .from
                            .zip(report.to)
                            .map(|(from, to)| format!("{from}..{to}")),
                        commits: report.commits,
                        files: report.files,
                    }),
                    IntegrationOutcome::UpToDate => {}
                    IntegrationOutcome::Paused => is_paused = true,
                    IntegrationOutcome::ReadyToCommit => {
                        ready = Some((repository, "Merge is ready to commit"))
                    }
                    IntegrationOutcome::Squashed => {
                        ready = Some((repository, "Squash merge is ready to commit"))
                    }
                }
            }
            workspace.update_in(cx, |workspace, window, cx| {
                if let Some((repository, paths)) = conflicts {
                    resolve_conflicts(repository, paths, window, cx);
                } else if let Some((repository, message)) = ready {
                    show_ready(workspace, repository, message, cx);
                } else if is_paused {
                    show_message(workspace, "Rebase paused", cx);
                } else if succeeded > 0 {
                    match &purpose {
                        Purpose::Rebase(message) => show_message(workspace, message.clone(), cx),
                        _ if !updated.is_empty() => show_updated(workspace, updated, cx),
                        _ if has_failed => {}
                        Purpose::Update | Purpose::Pull => {
                            show_message(workspace, "All files are up-to-date", cx)
                        }
                        Purpose::Merge => show_message(workspace, "All files are up to date", cx),
                    }
                }
            })
        })
        .detach_and_log_err(cx);
}

fn show_updated(workspace: &mut Workspace, updated: Vec<Updated>, cx: &mut Context<Workspace>) {
    let files = updated.iter().map(|updated| updated.files).sum();
    let commits = updated.iter().map(|updated| updated.commits).sum();
    let message = format!(
        "{} updated in {}",
        counted(files, "file"),
        counted(commits, "commit")
    );
    let log = updated
        .into_iter()
        .find_map(|updated| Some((updated.repository, updated.range?)));
    let workspace_handle = workspace.weak_handle();
    workspace.show_notification(NotificationId::unique::<IntegrationNotice>(), cx, |cx| {
        cx.new(|cx| {
            let notification = MessageNotification::new(message, cx);
            let Some((repository, range)) = log else {
                return notification;
            };
            notification
                .primary_message("View Commits")
                .primary_on_click(move |window, cx| {
                    workspace_handle
                        .update(cx, |workspace, cx| {
                            let git_store = workspace.project().read(cx).git_store().clone();
                            open_or_reuse_graph(
                                workspace,
                                repository,
                                git_store,
                                LogSource::Branch(range.clone().into()),
                                None,
                                window,
                                cx,
                            );
                        })
                        .log_err();
                    cx.emit(DismissEvent);
                })
        })
    });
}

fn show_ready(
    workspace: &mut Workspace,
    repository: RepositoryId,
    message: &'static str,
    cx: &mut Context<Workspace>,
) {
    let workspace_handle = workspace.weak_handle();
    workspace.show_notification(NotificationId::unique::<IntegrationNotice>(), cx, |cx| {
        cx.new(|cx| {
            MessageNotification::new(message, cx)
                .primary_message("Commit…")
                .primary_on_click(move |window, cx| {
                    workspace_handle
                        .update(cx, |workspace, cx| {
                            let git_store = workspace.project().read(cx).git_store().clone();
                            if let Some(repository) =
                                git_store.read(cx).repositories().get(&repository).cloned()
                            {
                                repository.update(cx, |repository, cx| {
                                    repository.set_as_active_repository(cx)
                                });
                            }
                            workspace.focus_panel::<GitPanel>(window, cx);
                        })
                        .log_err();
                    cx.emit(DismissEvent);
                })
        })
    });
}
