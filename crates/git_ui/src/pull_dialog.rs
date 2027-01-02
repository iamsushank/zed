//! Pull…: a branch of a remote into the current branch.

use crate::{
    choice_field::{Choice, ChoiceField, ChoiceMade},
    dialog_options::{self, OptionSpec, Options, Remembered},
    git_panel::{GitPanel, RemoteOperationKind},
    integration::{self, Integration, Purpose},
    shelf_ui::{confirm_button, dialog_frame, show_problem},
};
use anyhow::{Context as _, Result};
use editor::actions::{Backtab, Tab};
use git::{
    integrate::{IntegrationCommand, MergeOptions},
    repository::{Branch, FetchOptions, Remote},
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, WeakEntity, Window,
};
use project::git_store::Repository;
use ui::{Tooltip, prelude::*, spec_rems};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

const DIALOG: &str = "pull";

const OPTIONS: &[OptionSpec] = &[
    (
        "--rebase",
        &["--no-ff", "--ff-only", "--squash", "--no-commit"],
    ),
    ("--no-ff", &["--ff-only", "--squash"]),
    ("--ff-only", &["--squash"]),
    ("--squash", &[]),
    ("--no-commit", &[]),
    ("--no-verify", &[]),
];

pub(crate) fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.project().read(cx).is_local() {
        show_problem(
            workspace,
            "Choosing what to pull is not available in remote projects yet. Use Update Project",
            cx,
        );
        return;
    }
    let repositories = integration::repositories(workspace, cx);
    let Some(active) = workspace
        .project()
        .read(cx)
        .active_repository(cx)
        .or_else(|| repositories.first().cloned())
    else {
        show_problem(workspace, "The project has no Git repository", cx);
        return;
    };
    let options = Options::restore(
        OPTIONS,
        &dialog_options::remembered(DIALOG, workspace, cx).options,
    );
    let handle = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |window, cx| {
        PullDialog::new(handle, repositories, active, options, window, cx)
    });
}

/// The branches of `remote` without its name. A remote's name can contain a slash, so a branch
/// belongs to the longest name it starts with.
fn remote_branches(branches: &[Branch], remote: &str, remotes: &[(String, String)]) -> Vec<String> {
    let mut names = branches
        .iter()
        .filter_map(|branch| {
            let name = branch.ref_name.strip_prefix("refs/remotes/")?;
            let owner = remotes
                .iter()
                .map(|(remote, _)| remote.as_str())
                .filter(|remote| {
                    name.strip_prefix(remote)
                        .is_some_and(|rest| rest.starts_with('/'))
                })
                .max_by_key(|remote| remote.len())?;
            let short = name.get(owner.len() + 1..)?;
            (owner == remote && short != "HEAD").then(|| short.to_string())
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

pub(crate) struct PullDialog {
    workspace: WeakEntity<Workspace>,
    repositories: Vec<Entity<Repository>>,
    repository: Entity<Repository>,
    repository_field: Entity<ChoiceField>,
    pub(crate) remote_field: Entity<ChoiceField>,
    pub(crate) branch_field: Entity<ChoiceField>,
    pub(crate) options: Options,
    /// Names and addresses, once they are read.
    remotes: Option<Vec<(String, String)>>,
    branches: Vec<Branch>,
    is_fetching: bool,
    load: Task<()>,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 3],
}

impl PullDialog {
    fn new(
        workspace: WeakEntity<Workspace>,
        repositories: Vec<Entity<Repository>>,
        repository: Entity<Repository>,
        options: Options,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repository_field = cx.new(|cx| ChoiceField::new("Repository", window, cx));
        let remote_field = cx.new(|cx| ChoiceField::new("Remote", window, cx));
        let branch_field = cx.new(|cx| ChoiceField::new("Branch", window, cx));
        let choices = dialog_options::repository_choices(&repositories, cx);
        let current = repository
            .read(cx)
            .work_directory_abs_path
            .display()
            .to_string();
        repository_field.update(cx, |field, cx| {
            field.set_choices(choices, Some(current.into()), window, cx)
        });
        let subscriptions = [
            cx.subscribe_in(
                &repository_field,
                window,
                |this, field, _: &ChoiceMade, window, cx| {
                    if let Some(repository) =
                        dialog_options::chosen_repository(field, &this.repositories, cx)
                    {
                        this.repository = repository;
                        this.remotes = None;
                        this.branches.clear();
                        for field in [&this.remote_field, &this.branch_field] {
                            field.update(cx, |field, cx| {
                                field.set_choices(Vec::new(), None, window, cx)
                            });
                        }
                        this.load(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &remote_field,
                window,
                |this, _, _: &ChoiceMade, window, cx| this.show_choices(window, cx),
            ),
            cx.subscribe(&branch_field, |_, _, _: &ChoiceMade, cx| cx.notify()),
        ];
        let mut this = Self {
            workspace,
            repositories,
            repository,
            repository_field,
            remote_field,
            branch_field,
            options,
            remotes: None,
            branches: Vec::new(),
            is_fetching: false,
            load: Task::ready(()),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (remotes, branches) = self.repository.update(cx, |repository, _| {
            (repository.remote_urls(), repository.branches())
        });
        self.load = cx.spawn_in(window, async move |this, cx| {
            let result: Result<_> = async {
                let remotes = remotes.await??;
                let branches = branches.await??;
                Ok((remotes, branches))
            }
            .await;
            this.update_in(cx, |this, window, cx| match result {
                Ok((remotes, branches)) => {
                    let mut remotes = remotes.into_iter().collect::<Vec<_>>();
                    remotes.sort();
                    this.remotes = Some(remotes);
                    this.branches = branches.branches;
                    this.show_choices(window, cx);
                }
                Err(error) => {
                    this.remotes = Some(Vec::new());
                    this.show_error(format!("The remotes could not be read: {error}"), cx);
                }
            })
            .log_err();
        });
    }

    fn show_error(&self, message: String, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| show_problem(workspace, message, cx))
            .log_err();
    }

    /// The remote and the branch that were chosen, or else those that the current branch tracks.
    fn show_choices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remotes) = &self.remotes else {
            return;
        };
        let current = self.repository.read(cx).branch.clone();
        let upstream = current.as_ref().and_then(|branch| branch.upstream.as_ref());
        let exists = |name: &str| remotes.iter().any(|(remote, _)| remote == name);
        let chosen_remote = self.remote_field.read(cx).value().cloned();
        let remote: Option<SharedString> = chosen_remote
            .filter(|name| exists(name))
            .or_else(|| {
                upstream
                    .and_then(|upstream| upstream.remote_name())
                    .filter(|name| exists(name))
                    .map(|name| name.to_string().into())
            })
            .or_else(|| exists("origin").then(|| "origin".into()))
            .or_else(|| remotes.first().map(|(name, _)| name.clone().into()));
        let names = remote.as_ref().map_or_else(Vec::new, |remote| {
            remote_branches(&self.branches, remote, remotes)
        });
        let has = |name: &str| names.iter().any(|branch| branch == name);
        let chosen_branch = self.branch_field.read(cx).value().cloned();
        let branch: Option<SharedString> = chosen_branch
            .filter(|name| has(name))
            .or_else(|| {
                upstream
                    .and_then(|upstream| upstream.branch_name())
                    .filter(|name| has(name))
                    .map(|name| name.to_string().into())
            })
            .or_else(|| {
                current
                    .as_ref()
                    .map(|branch| branch.name())
                    .filter(|name| has(name))
                    .map(|name| name.to_string().into())
            });
        let remote_choices = remotes
            .iter()
            .map(|(name, url)| {
                Choice::new(name.clone(), name.clone())
                    .detail(git::console::redact(url).into_owned())
            })
            .collect();
        self.remote_field.update(cx, |field, cx| {
            field.set_choices(remote_choices, remote, window, cx)
        });
        let branch_choices = names
            .into_iter()
            .map(|name| Choice::new(name.clone(), name))
            .collect();
        self.branch_field.update(cx, |field, cx| {
            field.set_choices(branch_choices, branch, window, cx)
        });
        cx.notify();
    }

    fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = self.remote_field.read(cx).value().cloned() else {
            return;
        };
        if self.is_fetching {
            return;
        }
        self.is_fetching = true;
        let repository = self.repository.clone();
        let fetch = self
            .workspace
            .update(cx, |workspace, cx| {
                let panel = workspace
                    .panel::<GitPanel>(cx)
                    .context("The Commit tool window is not available")?;
                anyhow::Ok(panel.update(cx, |panel, cx| {
                    panel.run_remote_operation(
                        RemoteOperationKind::Fetch,
                        format!("git fetch {remote}"),
                        async move |askpass, cx| {
                            repository
                                .update(cx, |repository, cx| {
                                    repository.fetch(
                                        FetchOptions::Remote(Remote { name: remote }),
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
            })
            .and_then(|task| task);
        cx.spawn_in(window, async move |this, cx| {
            let result = match fetch {
                Ok(task) => task.await,
                Err(error) => Err(error),
            };
            this.update_in(cx, |this, window, cx| {
                this.is_fetching = false;
                match result {
                    Ok(()) => this.load(window, cx),
                    Err(error) => this.show_error(format!("git fetch failed: {error}"), cx),
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    pub(crate) fn command(&self, cx: &App) -> Option<IntegrationCommand> {
        Some(IntegrationCommand::Pull {
            remote: self.remote_field.read(cx).value()?.to_string(),
            branch: self.branch_field.read(cx).value()?.to_string(),
            rebase: self.options.has("--rebase"),
            options: MergeOptions {
                no_ff: self.options.has("--no-ff"),
                ff_only: self.options.has("--ff-only"),
                squash: self.options.has("--squash"),
                no_commit: self.options.has("--no-commit"),
                no_verify: self.options.has("--no-verify"),
                ..Default::default()
            },
        })
    }

    pub(crate) fn toggle(&mut self, label: &'static str, _: &mut Window, cx: &mut Context<Self>) {
        self.options.toggle(label);
        cx.notify();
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
        let Some(command) = self.command(cx) else {
            return;
        };
        let remembered = Remembered {
            revision: None,
            options: self
                .options
                .labels()
                .into_iter()
                .map(String::from)
                .collect(),
        };
        dialog_options::remember(DIALOG, remembered, &self.workspace, cx);
        integration::run(
            self.workspace.clone(),
            vec![Integration {
                repository: self.repository.clone(),
                command,
            }],
            Purpose::Pull,
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }

    fn move_focus(&mut self, is_backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut fields = Vec::new();
        if self.repositories.len() > 1 {
            fields.push(self.repository_field.focus_handle(cx));
        }
        fields.push(self.remote_field.focus_handle(cx));
        fields.push(self.branch_field.focus_handle(cx));
        dialog_options::focus_sibling(&fields, is_backwards, window, cx);
    }
}

impl EventEmitter<DismissEvent> for PullDialog {}
impl ModalView for PullDialog {}

impl Focusable for PullDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PullDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let head = self
            .repository
            .read(cx)
            .branch
            .as_ref()
            .map_or_else(|| "HEAD".to_string(), |branch| branch.name().to_string());
        let has_no_remotes = self.remotes.as_ref().is_some_and(Vec::is_empty);
        let can_pull = self.command(cx).is_some();
        dialog_frame(format!("Pull to {head}"), false, cx)
            .w(spec_rems(640.))
            .track_focus(&self.focus_handle)
            .key_context("PullDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(|this, _: &Tab, window, cx| {
                cx.stop_propagation();
                this.move_focus(false, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &Backtab, window, cx| {
                cx.stop_propagation();
                this.move_focus(true, window, cx)
            }))
            .child(
                ui::dialog_body()
                    .when(self.repositories.len() > 1, |this| {
                        this.child(self.repository_field.clone())
                    })
                    .map(|this| {
                        if has_no_remotes {
                            return this.child(Label::new(
                                "No remotes are configured. Add one with Git › Manage Remotes….",
                            ));
                        }
                        this.child(
                            h_flex()
                                .gap_2()
                                .child(Label::new("git pull").buffer_font(cx))
                                .child(div().w(spec_rems(130.)).child(self.remote_field.clone()))
                                .child(div().flex_1().child(self.branch_field.clone()))
                                .child(
                                    IconButton::new("fetch-branches", IconName::RotateCw)
                                        .icon_size(IconSize::Small)
                                        .disabled(
                                            self.is_fetching
                                                || self.remote_field.read(cx).value().is_none(),
                                        )
                                        .tooltip(Tooltip::text("Fetch remote branches"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.fetch(window, cx)
                                        })),
                                ),
                        )
                    })
                    .children(self.options.chips(cx))
                    .child(
                        Label::new(
                            "Uncommitted changes are stashed before the pull and restored \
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
                            .child(self.options.menu(cx.weak_entity(), Self::toggle)),
                    )
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "pull",
                        "Pull",
                        can_pull,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_belongs_to_the_longest_remote_name() {
        let branches = [
            "refs/remotes/team/fork/main",
            "refs/remotes/team/topic",
            "refs/remotes/team/HEAD",
            "refs/heads/team/local",
        ]
        .map(|ref_name| Branch {
            ref_name: ref_name.into(),
            is_head: false,
            upstream: None,
            most_recent_commit: None,
        });
        let remotes = ["team", "team/fork"].map(|name| (name.to_string(), String::new()));
        assert_eq!(remote_branches(&branches, "team", &remotes), ["topic"]);
        assert_eq!(remote_branches(&branches, "team/fork", &remotes), ["main"]);
    }
}
