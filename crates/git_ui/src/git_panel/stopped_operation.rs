//! Continue, Skip and Abort of a merge, rebase, … that has stopped half-way.

use super::*;
use ::git::operation::{OperationControl, OperationKind, OperationOutcome};
use merge_editor::ConflictsDialog;
use shelf_ui::{resolve_conflicts, show_message, show_problem};

fn operation_name(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Merge => "Merge",
        OperationKind::Rebase => "Rebase",
        OperationKind::CherryPick => "Cherry-Pick",
        OperationKind::Revert => "Revert",
        OperationKind::ApplyPatches => "Patch Application",
    }
}

fn control_name(control: OperationControl) -> &'static str {
    match control {
        OperationControl::Continue => "Continue",
        OperationControl::Skip => "Skip",
        OperationControl::Abort => "Abort",
    }
}

fn control_label(kind: OperationKind, control: OperationControl) -> String {
    match control {
        OperationControl::Skip => "Skip Commit".to_string(),
        _ => format!("{} {}", control_name(control), operation_name(kind)),
    }
}

/// The name of the operation in the middle of a sentence, and at its beginning.
fn sentence_names(kind: OperationKind) -> (&'static str, &'static str) {
    match kind {
        OperationKind::Merge => ("merge", "Merge"),
        OperationKind::Rebase => ("rebase", "Rebase"),
        OperationKind::CherryPick => ("cherry-pick", "Cherry-pick"),
        OperationKind::Revert => ("revert", "Revert"),
        OperationKind::ApplyPatches => ("patch application", "Patch application"),
    }
}

fn success_message(kind: OperationKind, control: OperationControl) -> String {
    let (_, name) = sentence_names(kind);
    match control {
        OperationControl::Continue => format!("{name} continued"),
        OperationControl::Skip => "Commit skipped".to_string(),
        OperationControl::Abort => format!("{name} aborted"),
    }
}

fn operation_title(kind: OperationKind, branch: Option<&str>) -> String {
    let title = match kind {
        OperationKind::Merge => "Merging",
        OperationKind::Rebase => "Rebasing",
        OperationKind::CherryPick => "Cherry-picking",
        OperationKind::Revert => "Reverting",
        OperationKind::ApplyPatches if branch.is_some() => "Applying patches to",
        OperationKind::ApplyPatches => "Applying patches",
    };
    match branch {
        Some(branch) => format!("{title} {branch}"),
        None => title.to_string(),
    }
}

impl GitPanel {
    fn is_git_busy(&self) -> bool {
        self.pending_remote_operation.is_some() || self.pending_commit.is_some()
    }

    pub(super) fn show_notice(&self, message: impl Into<SharedString>, cx: &mut App) {
        let message = message.into();
        let workspace = self.workspace.clone();
        // The workspace is still being updated when one of its actions leads here.
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| show_message(workspace, message, cx))
                .log_err();
        });
    }

    fn show_conflicts(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |this, window, cx| {
            this.workspace
                .update(cx, |workspace, cx| {
                    ConflictsDialog::show(workspace, window, cx)
                })
                .log_err();
        });
    }

    pub(crate) fn operation_banner_text(&self, cx: &App) -> Option<String> {
        let repository = self.active_repository.as_ref()?.read(cx);
        let conflicts = repository.status_summary().conflict;
        let suffix = match conflicts {
            0 => String::new(),
            1 => " · 1 conflict".to_string(),
            _ => format!(" · {conflicts} conflicts"),
        };
        let Some(operation) = &repository.operation else {
            return (conflicts > 0).then(|| format!("Unresolved merge conflicts{suffix}"));
        };
        let branch = operation
            .rebased_branch
            .as_deref()
            .or_else(|| repository.branch.as_ref().map(|branch| branch.name()));
        let title = operation_title(operation.kind, branch);
        if conflicts == 0 && operation.kind == OperationKind::Merge {
            return Some(format!("{title} · commit to conclude"));
        }
        Some(format!("{title}{suffix}"))
    }

    pub(super) fn render_operation_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.operation_banner_text(cx)?;
        let repository = self.active_repository.as_ref()?.read(cx);
        let has_conflicts = repository.status_summary().conflict > 0;
        let controls = repository
            .operation
            .as_ref()
            .map_or(&[][..], |operation| operation.kind.controls());
        let is_busy = self.is_git_busy();
        let can_control = self.has_write_access(cx);
        let link = |id: &'static str, label: &'static str, is_disabled: bool| {
            let colors = cx.theme().colors();
            div()
                .id(id)
                .debug_selector(move || id.into())
                .text_color(if is_disabled {
                    colors.text_disabled
                } else {
                    colors.text_accent
                })
                .when(!is_disabled, |this| {
                    this.cursor_pointer().hover(|style| style.underline())
                })
                .child(label)
        };

        Some(
            h_flex()
                .id("git-operation-banner")
                .debug_selector(|| "git-operation-banner".into())
                .flex_none()
                .flex_wrap()
                .w_full()
                .min_h(px(28.))
                .px(px(10.))
                .py(px(4.))
                .gap_x(px(10.))
                .gap_y(px(2.))
                .border_b_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().status().warning.opacity(0.12))
                .text_ui_sm(cx)
                .child(
                    Icon::new(if has_conflicts {
                        IconName::Warning
                    } else {
                        IconName::GitBranch
                    })
                    .size(IconSize::Small)
                    .color(if has_conflicts {
                        Color::Warning
                    } else {
                        Color::Default
                    }),
                )
                .child(
                    div()
                        .debug_selector(|| text.clone())
                        .flex_grow_1()
                        .max_w_full()
                        .truncate()
                        .child(text),
                )
                .when(has_conflicts, |this| {
                    this.child(link("git-operation-resolve", "Resolve…", false).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.show_conflicts(window, cx);
                        }),
                    ))
                })
                .when(can_control, |this| {
                    this.children(controls.iter().map(|&control| {
                        let id = match control {
                            OperationControl::Continue => "git-operation-continue",
                            OperationControl::Skip => "git-operation-skip",
                            OperationControl::Abort => "git-operation-abort",
                        };
                        let is_disabled =
                            is_busy || (control == OperationControl::Continue && has_conflicts);
                        link(id, control_name(control), is_disabled).when(!is_disabled, |this| {
                            this.on_click(cx.listener(move |this, _, window, cx| {
                                this.control_operation(control, window, cx);
                            }))
                        })
                    }))
                })
                .into_any_element(),
        )
    }

    pub(crate) fn control_operation(
        &mut self,
        control: OperationControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((repository, kind)) = self.active_repository.clone().and_then(|repository| {
            let kind = repository.read(cx).operation.as_ref()?.kind;
            Some((repository, kind))
        }) else {
            self.show_notice("No merge, rebase, cherry-pick or revert in progress", cx);
            return;
        };
        if control == OperationControl::Continue
            && repository.read(cx).status_summary().conflict > 0
        {
            self.show_notice("Resolve all conflicts before continuing", cx);
            self.show_conflicts(window, cx);
            return;
        }
        if self.is_git_busy()
            || !self.start_remote_operation(RemoteOperationKind::StoppedOperation, cx)
        {
            self.show_notice("Another Git operation is in progress", cx);
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let _clear_pending_operation = cx.on_drop(&this, |this, cx| {
                this.clear_remote_operation(cx);
            });
            let result = Self::run_control(&this, &repository, kind, control, cx).await;
            repository.update(cx, |repository, cx| repository.refresh(cx));
            let workspace = this.read_with(cx, |this, _| this.workspace.clone())?;
            workspace.update_in(cx, |workspace, window, cx| match result {
                Ok(None) => {}
                Ok(Some(OperationOutcome::Finished { skipped })) => {
                    let message = success_message(kind, control);
                    let message = match skipped {
                        0 => message,
                        1 => format!("{message}. Skipped one empty commit"),
                        _ => format!("{message}. Skipped {skipped} empty commits"),
                    };
                    show_message(workspace, message, cx);
                }
                Ok(Some(OperationOutcome::Paused)) => {
                    let (_, name) = sentence_names(kind);
                    show_message(workspace, format!("{name} stopped for editing"), cx);
                }
                Ok(Some(OperationOutcome::Conflicts(paths))) => {
                    resolve_conflicts(repository, paths, window, cx);
                }
                Err(error) => {
                    log::error!("{}: {error:?}", control_label(kind, control));
                    show_problem(
                        workspace,
                        format!(
                            "{} failed: {}",
                            control_label(kind, control),
                            format!("{error:#}").trim()
                        ),
                        cx,
                    );
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Returns nothing if the user decided against it.
    async fn run_control(
        this: &WeakEntity<Self>,
        repository: &Entity<Repository>,
        kind: OperationKind,
        control: OperationControl,
        cx: &mut AsyncWindowContext,
    ) -> anyhow::Result<Option<OperationOutcome>> {
        if control == OperationControl::Continue {
            this.update(cx, |this, cx| this.save_repository_buffers(repository, cx))?
                .await?;
        } else {
            let mut lost = repository
                .update(cx, |repository, _| repository.changes_lost_by_reset(kind))
                .await??
                .iter()
                .map(|path| RepoPath::new(path))
                .collect::<anyhow::Result<Vec<_>>>()?;
            repository.read_with(cx, |repository, _| {
                let resolved = repository
                    .cached_status()
                    .filter(|entry| {
                        !entry.status.is_conflicted()
                            && repository.had_conflict_on_last_merge_head_change(&entry.repo_path)
                    })
                    .map(|entry| entry.repo_path);
                lost.extend(resolved);
            });
            lost.sort();
            lost.dedup();
            let always_asks = kind == OperationKind::Rebase && control == OperationControl::Abort;
            if always_asks || !lost.is_empty() {
                let (name, path_style) = repository.read_with(cx, |repository, _| {
                    (repository.display_name(), repository.path_style)
                });
                let question = match control {
                    OperationControl::Skip => format!("Skip the commit in {name}?"),
                    _ => format!("Abort {} in {name}?", sentence_names(kind).0),
                };
                let detail = (!lost.is_empty()).then(|| {
                    format!(
                        "Your changes of these files will be lost:\n{}",
                        file_list_detail(lost.iter(), path_style)
                    )
                });
                let answer = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        &question,
                        detail.as_deref(),
                        &[control_name(control), "Cancel"],
                        cx,
                    )
                })?;
                if answer.await != Ok(0) {
                    return Ok(None);
                }
            }
        }
        let outcome = repository
            .update(cx, |repository, _| {
                repository.control_operation(kind, control)
            })
            .await??;
        Ok(Some(outcome))
    }

    fn save_repository_buffers(
        &self,
        repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        let project = self.project.read(cx);
        let git_store = project.git_store().read(cx);
        let mut unsaved = collections::HashSet::default();
        for buffer in project.opened_buffers(cx) {
            let is_dirty = buffer.read(cx).is_dirty();
            let buffer_id = buffer.read(cx).remote_id();
            if !is_dirty {
                continue;
            }
            let Some((_, path)) = git_store
                .repository_and_path_for_buffer_id(buffer_id, cx)
                .filter(|(owner, _)| owner == repository)
            else {
                continue;
            };
            if buffer.read(cx).has_conflict() {
                return Task::ready(Err(anyhow::anyhow!(
                    "{} has unsaved changes and was also changed on disk",
                    path.as_unix_str()
                )));
            }
            unsaved.insert(buffer);
        }
        if unsaved.is_empty() {
            return Task::ready(Ok(()));
        }
        self.project
            .update(cx, |project, cx| project.save_buffers(unsaved, cx))
    }
}
