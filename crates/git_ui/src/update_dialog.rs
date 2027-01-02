//! Update Project: how the incoming changes are taken in, and what is updated.

use std::sync::Arc;

use crate::{
    git_panel::{GitPanel, RemoteOperationKind},
    git_panel_settings::GitPanelSettings,
    integration::{self, Integration, Purpose},
    shelf_ui::{confirm_button, dialog_frame, show_message, show_problem},
};
use anyhow::{Context as _, Result};
use fs::Fs;
use git::{
    integrate::IntegrationCommand,
    repository::{FetchOptions, Remote, ResetMode, UpstreamTracking},
};
use git_ui_core::notifications::show_error_toast;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel,
    WeakEntity, Window,
};
use project::git_store::Repository;
use settings::{GitUpdateMethod, Settings as _, SettingsContent, update_settings_file};
use ui::{Checkbox, ChoiceCard, prelude::*, spec_rems};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

const NO_REPOSITORY: &str = "The project has no Git repository";

pub(crate) fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let repositories = integration::repositories(workspace, cx);
    let is_alone = repositories.len() == 1;
    // Where a pull cannot be prepared, and for projects on another machine, the panel pulls as it
    // is or says what is in the way.
    let cannot_ask = !workspace.project().read(cx).is_local()
        || (is_alone
            && repositories
                .first()
                .is_some_and(|repository| repository.read(cx).branch.is_none()));
    if cannot_ask {
        if let Some(panel) = workspace.panel::<GitPanel>(cx) {
            panel.update(cx, |panel, cx| panel.pull(false, window, cx));
        }
        return;
    }
    if repositories.is_empty() {
        show_problem(workspace, NO_REPOSITORY, cx);
        return;
    }
    let settings = GitPanelSettings::get_global(cx);
    if !settings.show_update_options {
        let is_rebase = settings.update_method == GitUpdateMethod::Rebase;
        update(workspace.weak_handle(), repositories, is_rebase, window, cx);
        return;
    }
    let active = workspace
        .project()
        .read(cx)
        .active_repository(cx)
        .or_else(|| repositories.first().cloned());
    let Some(active) = active else {
        return;
    };
    let fs = workspace.app_state().fs.clone();
    let handle = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |_, cx| {
        UpdateDialog::new(handle, repositories, active, fs, cx)
    });
}

/// Updates every repository. A submodule with a detached HEAD gets what its superproject records.
pub(crate) fn update(
    workspace: WeakEntity<Workspace>,
    repositories: Vec<Entity<Repository>>,
    is_rebase: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let mut integrations = Vec::new();
    let mut detached = Vec::new();
    for repository in &repositories {
        let snapshot = repository.read(cx);
        if snapshot.branch.is_some() {
            integrations.push(Integration {
                repository: repository.clone(),
                command: IntegrationCommand::Update { rebase: is_rebase },
            });
            continue;
        }
        let parent = repositories
            .iter()
            .filter_map(|parent| {
                let path = snapshot
                    .work_directory_abs_path
                    .strip_prefix(&parent.read(cx).work_directory_abs_path)
                    .ok()?;
                let path = path.to_str()?;
                (!path.is_empty()).then(|| (parent.clone(), path.replace('\\', "/")))
            })
            .next_back();
        match parent {
            Some((parent, path)) => integrations.push(Integration {
                repository: parent,
                command: IntegrationCommand::UpdateSubmodule { path },
            }),
            None => detached.push(snapshot.display_name()),
        }
    }
    if !detached.is_empty() {
        let message = format!(
            "Not updated, HEAD is detached. Check out a branch first: {}",
            detached.join(", ")
        );
        workspace
            .update(cx, |workspace, cx| show_problem(workspace, message, cx))
            .log_err();
    }
    integration::run(workspace, integrations, Purpose::Update, window, cx);
}

/// Writes the answers of the dialog into the settings.
fn remember(content: &mut SettingsContent, method: GitUpdateMethod, hides_dialog: bool) {
    let git_panel = content.git_panel.get_or_insert_default();
    git_panel.update_method = Some(method);
    if hides_dialog {
        git_panel.show_update_options = Some(false);
    }
}

/// Drops the local commits and takes the tracked branch. Uncommitted changes stay, and if the
/// reset would overwrite one, Git refuses it.
fn reset_to_remote(
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(branch) = repository.read(cx).branch.clone() else {
        return;
    };
    let Some(upstream) = branch
        .upstream
        .clone()
        .filter(|upstream| upstream.tracking != UpstreamTracking::Gone)
    else {
        workspace
            .update(cx, |workspace, cx| {
                show_problem(workspace, "The current branch has no tracked branch", cx)
            })
            .log_err();
        return;
    };
    let tracked = upstream
        .ref_name
        .strip_prefix("refs/remotes/")
        .unwrap_or(&upstream.ref_name)
        .to_string();
    let question = format!(
        "Do you want to reset local branch {} to {tracked}? Local commits will be dropped",
        branch.name()
    );
    let answer = window.prompt(
        PromptLevel::Warning,
        "Reset to the Remote Branch",
        Some(&question),
        &["OK", "Cancel"],
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            if answer.await != Ok(0) {
                return anyhow::Ok(());
            }
            let result: Result<()> = async {
                if let Some(remote) = upstream.remote_name() {
                    let remote = Remote {
                        name: remote.to_string().into(),
                    };
                    let repository = repository.clone();
                    workspace
                        .update_in(cx, |workspace, window, cx| {
                            let panel = workspace
                                .panel::<GitPanel>(cx)
                                .context("The Commit tool window is not available")?;
                            anyhow::Ok(panel.update(cx, |panel, cx| {
                                panel.run_remote_operation(
                                    RemoteOperationKind::Fetch,
                                    format!("git fetch {}", remote.name),
                                    async move |askpass, cx| {
                                        repository
                                            .update(cx, |repository, cx| {
                                                repository.fetch(
                                                    FetchOptions::Remote(remote),
                                                    Some(askpass),
                                                    cx,
                                                )
                                            })
                                            .await??;
                                        Ok(())
                                    },
                                    window,
                                    cx,
                                )
                            }))
                        })??
                        .await?;
                }
                repository
                    .update(cx, |repository, cx| {
                        repository.reset(upstream.ref_name.to_string(), ResetMode::Keep, cx)
                    })
                    .await??;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => workspace.update(cx, |workspace, cx| {
                    show_message(workspace, format!("Reset to {tracked}"), cx)
                }),
                Err(error) => {
                    let workspace = workspace.upgrade().context("The window was closed")?;
                    cx.update(|_, cx| show_error_toast(workspace, "reset --keep", error, cx))
                }
            }
        })
        .detach_and_log_err(cx);
}

pub(crate) struct UpdateDialog {
    workspace: WeakEntity<Workspace>,
    repositories: Vec<Entity<Repository>>,
    active: Entity<Repository>,
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) is_rebase: bool,
    pub(crate) hides_dialog: bool,
    focus_handle: FocusHandle,
}

impl UpdateDialog {
    fn new(
        workspace: WeakEntity<Workspace>,
        repositories: Vec<Entity<Repository>>,
        active: Entity<Repository>,
        fs: Arc<dyn Fs>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            workspace,
            repositories,
            active,
            fs,
            is_rebase: GitPanelSettings::get_global(cx).update_method == GitUpdateMethod::Rebase,
            hides_dialog: false,
            focus_handle: cx.focus_handle(),
        }
    }

    pub(crate) fn hint(&self, cx: &App) -> String {
        let Some(branch) = &self.active.read(cx).branch else {
            return "The current branch has no tracked branch; git pull may fail.".into();
        };
        let Some(upstream) = &branch.upstream else {
            return "The current branch has no tracked branch; git pull may fail.".into();
        };
        let tracked = upstream
            .ref_name
            .strip_prefix("refs/remotes/")
            .unwrap_or(&upstream.ref_name);
        let incoming = match &upstream.tracking {
            UpstreamTracking::Tracked(status) if status.behind > 0 => {
                format!(" ({} incoming)", status.behind)
            }
            _ => String::new(),
        };
        format!("Update {} from {tracked}{incoming}", branch.name())
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let method = if self.is_rebase {
            GitUpdateMethod::Rebase
        } else {
            GitUpdateMethod::Merge
        };
        let hides_dialog = self.hides_dialog;
        if hides_dialog || method != GitPanelSettings::get_global(cx).update_method {
            update_settings_file(self.fs.clone(), cx, move |content, _| {
                remember(content, method, hides_dialog)
            });
        }
        update(
            self.workspace.clone(),
            self.repositories.clone(),
            self.is_rebase,
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        reset_to_remote(self.workspace.clone(), self.active.clone(), window, cx);
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for UpdateDialog {}
impl ModalView for UpdateDialog {}

impl Focusable for UpdateDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UpdateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_alone = self.repositories.len() == 1;
        let choice = |id: &'static str, label: &'static str, command: &'static str, rebases| {
            div().debug_selector(move || id.to_string()).child(
                ChoiceCard::radio(id, label, self.is_rebase == rebases)
                    .description(command)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.is_rebase = rebases;
                        cx.notify();
                    })),
            )
        };
        let merge = choice(
            "update-merge",
            "Merge incoming changes into the current branch",
            "git pull --no-rebase --ff",
            false,
        );
        let rebase = choice(
            "update-rebase",
            "Rebase the current branch on top of incoming changes",
            "git pull --rebase",
            true,
        );
        dialog_frame("Update Project", false, cx)
            .w(spec_rems(if is_alone { 540. } else { 420. }))
            .track_focus(&self.focus_handle)
            .key_context("UpdateProjectDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.is_rebase = false;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| {
                this.is_rebase = true;
                cx.notify();
            }))
            .child(
                ui::dialog_body()
                    .child(Label::new(self.hint(cx)).color(Color::Muted))
                    .child(Label::new("Update type:").weight(gpui::FontWeight::SEMIBOLD))
                    .child(merge)
                    .child(rebase)
                    .child(
                        Label::new(
                            "Uncommitted changes are stashed before the update and restored \
                             afterwards.",
                        )
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .child(
                        h_flex()
                            .flex_1()
                            .flex_wrap()
                            .gap_3()
                            .when(is_alone, |this| {
                                this.child(
                                    ui::DialogButton::new("reset", "Reset to the Remote Branch")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.reset(window, cx)
                                        })),
                                )
                            })
                            .child(
                                Checkbox::new("hide-update-options", self.hides_dialog.into())
                                    .label("Don't show again")
                                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                        this.hides_dialog = *state == ToggleState::Selected;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "ok",
                        "OK",
                        true,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answers_are_remembered() {
        let mut content = SettingsContent::default();
        remember(&mut content, GitUpdateMethod::Rebase, false);
        let git_panel = content.git_panel.get_or_insert_default();
        assert_eq!(git_panel.update_method, Some(GitUpdateMethod::Rebase));
        assert_eq!(git_panel.show_update_options, None);
        remember(&mut content, GitUpdateMethod::Merge, true);
        let git_panel = content.git_panel.get_or_insert_default();
        assert_eq!(git_panel.update_method, Some(GitUpdateMethod::Merge));
        assert_eq!(git_panel.show_update_options, Some(false));
    }
}
