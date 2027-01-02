//! Merge…: a branch into the current branch.

use crate::{
    choice_field::{Choice, ChoiceField, ChoiceMade},
    dialog_options::{self, OptionSpec, Options, Remembered},
    integration::{self, Integration, Purpose},
    shelf_ui::{confirm_button, dialog_frame, show_problem},
};
use editor::{
    Editor,
    actions::{Backtab, Tab},
};
use git::{
    integrate::{IntegrationCommand, MergeOptions},
    repository::Branch,
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, WeakEntity, Window,
};
use project::git_store::Repository;
use ui::{prelude::*, spec_rems};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

const DIALOG: &str = "merge";

const OPTIONS: &[OptionSpec] = &[
    ("--no-ff", &["--ff-only", "--squash"]),
    ("--ff-only", &["--squash", "-m"]),
    ("--squash", &["-m"]),
    ("--no-commit", &["-m"]),
    ("-m", &[]),
    ("--no-verify", &[]),
    ("--allow-unrelated-histories", &[]),
];

pub(crate) fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.project().read(cx).is_local() {
        show_problem(
            workspace,
            "The Merge dialog is not available in remote projects yet",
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
    let remembered = dialog_options::remembered(DIALOG, workspace, cx);
    let handle = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |window, cx| {
        MergeDialog::new(handle, repositories, active, remembered, window, cx)
    });
}

/// The local branches but the current one, then those of the remotes, by their full names.
fn branch_choices(branches: &[Branch]) -> Vec<Choice> {
    let mut sorted = branches
        .iter()
        .filter(|branch| !branch.is_head && !branch.ref_name.ends_with("/HEAD"))
        .collect::<Vec<_>>();
    sorted.sort_by(|first, second| {
        (first.is_remote(), first.name()).cmp(&(second.is_remote(), second.name()))
    });
    sorted
        .iter()
        .map(|branch| {
            let choice = Choice::new(branch.ref_name.clone(), branch.name().to_string());
            let is_ambiguous = sorted
                .iter()
                .any(|other| other.ref_name != branch.ref_name && other.name() == branch.name());
            if is_ambiguous {
                choice.detail(if branch.is_remote() {
                    "Remote"
                } else {
                    "Local"
                })
            } else {
                choice
            }
        })
        .collect()
}

pub(crate) struct MergeDialog {
    workspace: WeakEntity<Workspace>,
    repositories: Vec<Entity<Repository>>,
    repository: Entity<Repository>,
    repository_field: Entity<ChoiceField>,
    pub(crate) branch_field: Entity<ChoiceField>,
    pub(crate) message_editor: Entity<Editor>,
    pub(crate) options: Options,
    remembered_branch: Option<SharedString>,
    /// Whether HEAD has the chosen branch already, once that is known.
    pub(crate) is_merged: Option<bool>,
    load: Task<()>,
    check: Task<()>,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl MergeDialog {
    fn new(
        workspace: WeakEntity<Workspace>,
        repositories: Vec<Entity<Repository>>,
        repository: Entity<Repository>,
        remembered: Remembered,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repository_field = cx.new(|cx| ChoiceField::new("Repository", window, cx));
        let branch_field = cx.new(|cx| ChoiceField::new("Select branch", window, cx));
        let message_editor = cx.new(|cx| Editor::auto_height(4, 8, window, cx));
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
                        this.branch_field.update(cx, |field, cx| {
                            field.set_choices(Vec::new(), None, window, cx)
                        });
                        this.is_merged = None;
                        this.load(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &branch_field,
                window,
                |this, _, _: &ChoiceMade, window, cx| this.check(window, cx),
            ),
        ];
        let mut this = Self {
            workspace,
            repositories,
            repository,
            repository_field,
            branch_field,
            message_editor,
            options: Options::restore(OPTIONS, &remembered.options),
            remembered_branch: remembered.revision.map(SharedString::from),
            is_merged: None,
            load: Task::ready(()),
            check: Task::ready(()),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let branches = self
            .repository
            .update(cx, |repository, _| repository.branches());
        self.load = cx.spawn_in(window, async move |this, cx| {
            let result = branches.await;
            this.update_in(cx, |this, window, cx| {
                let branches = match result {
                    Ok(Ok(scan)) => scan.branches,
                    Ok(Err(error)) => return this.show_error(error, cx),
                    Err(error) => return this.show_error(error.into(), cx),
                };
                let choices = branch_choices(&branches);
                let exists =
                    |name: &SharedString| choices.iter().any(|choice| &choice.value == name);
                let upstream = this
                    .repository
                    .read(cx)
                    .branch
                    .as_ref()
                    .and_then(|branch| branch.upstream.as_ref())
                    .map(|upstream| upstream.ref_name.clone());
                let chosen = this
                    .remembered_branch
                    .clone()
                    .filter(&exists)
                    .or_else(|| upstream.filter(&exists))
                    .or_else(|| choices.first().map(|choice| choice.value.clone()));
                this.branch_field.update(cx, |field, cx| {
                    field.set_choices(choices, chosen, window, cx)
                });
                this.check(window, cx);
            })
            .log_err();
        });
    }

    fn show_error(&self, error: anyhow::Error, cx: &mut Context<Self>) {
        let message = format!("The branches could not be read: {error}");
        self.workspace
            .update(cx, |workspace, cx| show_problem(workspace, message, cx))
            .log_err();
    }

    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_merged = None;
        cx.notify();
        let head = self
            .repository
            .read(cx)
            .branch
            .as_ref()
            .map_or_else(|| "HEAD".to_string(), |branch| branch.name().to_string());
        let placeholder = format!(
            "Merge branch '{}' into {head}",
            self.branch_field.read(cx).label().unwrap_or_default(),
        );
        self.message_editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder, window, cx)
        });
        let Some(branch) = self.branch_field.read(cx).value().cloned() else {
            return;
        };
        let found = self.repository.update(cx, |repository, _| {
            repository.find_commit(branch.to_string())
        });
        self.check = cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            this.update(cx, |this, cx| {
                // Git says what is wrong if the check could not be made.
                this.is_merged = Some(matches!(
                    found,
                    Ok(Ok(Some(ref found))) if found.is_merged
                ));
                cx.notify();
            })
            .log_err();
        });
    }

    pub(crate) fn command(&self, cx: &App) -> Option<IntegrationCommand> {
        if self.is_merged != Some(false) {
            return None;
        }
        let message = self
            .options
            .has("-m")
            .then(|| self.message_editor.read(cx).text(cx));
        Some(IntegrationCommand::Merge {
            branch: self.branch_field.read(cx).value()?.to_string(),
            options: MergeOptions {
                no_ff: self.options.has("--no-ff"),
                ff_only: self.options.has("--ff-only"),
                squash: self.options.has("--squash"),
                no_commit: self.options.has("--no-commit"),
                no_verify: self.options.has("--no-verify"),
                allow_unrelated_histories: self.options.has("--allow-unrelated-histories"),
                message,
            },
        })
    }

    pub(crate) fn toggle(
        &mut self,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.options.toggle(label);
        if !self.options.has("-m") {
            self.message_editor
                .update(cx, |editor, cx| editor.clear(window, cx));
        }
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
            revision: self.branch_field.read(cx).value().map(ToString::to_string),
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
            Purpose::Merge,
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
        fields.push(self.branch_field.focus_handle(cx));
        if self.options.has("-m") {
            fields.push(self.message_editor.focus_handle(cx));
        }
        dialog_options::focus_sibling(&fields, is_backwards, window, cx);
    }
}

impl EventEmitter<DismissEvent> for MergeDialog {}
impl ModalView for MergeDialog {}

impl Focusable for MergeDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MergeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let head = self
            .repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string());
        let title = head
            .as_ref()
            .map_or_else(|| "Merge".to_string(), |head| format!("Merge into {head}"));
        let branch = self.branch_field.read(cx).label();
        let can_merge = self.command(cx).is_some();
        dialog_frame(title, false, cx)
            .w(spec_rems(640.))
            .track_focus(&self.focus_handle)
            .key_context("MergeDialog menu")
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
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new("git merge").buffer_font(cx))
                            .child(div().flex_1().child(self.branch_field.clone())),
                    )
                    .children(
                        branch
                            .filter(|_| self.is_merged == Some(true))
                            .map(|branch| {
                                Label::new(format!("Branch '{branch}' is already merged."))
                                    .color(Color::Error)
                            }),
                    )
                    .children(self.options.chips(cx))
                    .when(self.options.has("-m"), |this| {
                        this.child(Label::new("Commit message")).child(
                            h_flex().child(ui::dialog_field(cx).child(self.message_editor.clone())),
                        )
                    }),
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
                        "merge",
                        "Merge",
                        can_merge,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}
