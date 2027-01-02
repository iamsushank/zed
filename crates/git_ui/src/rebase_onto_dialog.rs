//! Rebase…: the current or another branch onto a branch, a tag or a commit.

use crate::{
    branch_operations::BranchOperations,
    choice_field::{Choice, ChoiceField, ChoiceMade},
    dialog_options::{self, OptionSpec, Options, Remembered},
    integration::{self, Integration, Purpose},
    shelf_ui::{confirm_button, dialog_frame, show_problem},
};
use editor::actions::{Backtab, Tab};
use git::{
    Oid,
    integrate::{FoundCommit, IntegrationCommand, RebaseOptions},
    operation::OperationKind,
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

const DIALOG: &str = "rebase";
const SWITCH: &str = "Switch to branch";

const OPTIONS: &[OptionSpec] = &[
    (SWITCH, &[]),
    ("--onto", &[]),
    // An interactive rebase goes through the list of commits, which takes no other option.
    (
        "--interactive",
        &[
            SWITCH,
            "--onto",
            "--rebase-merges",
            "--keep-empty",
            "--root",
            "--update-refs",
            "--autosquash",
            "--no-autosquash",
        ],
    ),
    ("--rebase-merges", &[]),
    ("--keep-empty", &[]),
    ("--root", &[]),
    ("--update-refs", &[]),
    ("--autosquash", &["--no-autosquash"]),
    ("--no-autosquash", &[]),
];

pub(crate) fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.project().read(cx).is_local() {
        show_problem(
            workspace,
            "The Rebase dialog is not available in remote projects yet",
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
        RebaseOntoDialog::new(handle, repositories, active, remembered, window, cx)
    });
}

/// What is known about the revision in a field.
#[derive(Default)]
struct Revision {
    /// `None` while Git is asked.
    found: Option<Option<FoundCommit>>,
    _check: Option<Task<()>>,
}

#[derive(Clone, Copy)]
enum Field {
    Upstream,
    Onto,
}

pub(crate) struct RebaseOntoDialog {
    workspace: WeakEntity<Workspace>,
    repositories: Vec<Entity<Repository>>,
    repository: Entity<Repository>,
    repository_field: Entity<ChoiceField>,
    pub(crate) upstream_field: Entity<ChoiceField>,
    pub(crate) onto_field: Entity<ChoiceField>,
    pub(crate) branch_field: Entity<ChoiceField>,
    pub(crate) options: Options,
    upstream: Revision,
    onto: Revision,
    branches: Vec<Branch>,
    tags: Vec<String>,
    load: Task<()>,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 4],
}

impl RebaseOntoDialog {
    fn new(
        workspace: WeakEntity<Workspace>,
        repositories: Vec<Entity<Repository>>,
        repository: Entity<Repository>,
        remembered: Remembered,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repository_field = cx.new(|cx| ChoiceField::new("Repository", window, cx));
        let upstream_field =
            cx.new(|cx| ChoiceField::new("Select branch", window, cx).accepting_typed());
        let onto_field = cx.new(|cx| ChoiceField::new("New base", window, cx).accepting_typed());
        let branch_field = cx.new(|cx| ChoiceField::new("Branch to rebase", window, cx));
        let choices = dialog_options::repository_choices(&repositories, cx);
        let current = repository
            .read(cx)
            .work_directory_abs_path
            .display()
            .to_string();
        repository_field.update(cx, |field, cx| {
            field.set_choices(choices, Some(current.into()), window, cx)
        });
        upstream_field.update(cx, |field, cx| {
            field.set_value(remembered.revision.map(SharedString::from), window, cx)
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
                        for field in [&this.upstream_field, &this.onto_field, &this.branch_field] {
                            field.update(cx, |field, cx| {
                                field.set_choices(Vec::new(), None, window, cx)
                            });
                        }
                        this.upstream = Revision::default();
                        this.onto = Revision::default();
                        this.load(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &upstream_field,
                window,
                |this, _, _: &ChoiceMade, window, cx| this.check(Field::Upstream, window, cx),
            ),
            cx.subscribe_in(
                &onto_field,
                window,
                |this, _, _: &ChoiceMade, window, cx| this.check(Field::Onto, window, cx),
            ),
            cx.subscribe_in(
                &branch_field,
                window,
                |this, _, _: &ChoiceMade, window, cx| this.show_choices(window, cx),
            ),
        ];
        let mut this = Self {
            workspace,
            repositories,
            repository,
            repository_field,
            upstream_field,
            onto_field,
            branch_field,
            options: Options::restore(OPTIONS, &remembered.options),
            upstream: Revision::default(),
            onto: Revision::default(),
            branches: Vec::new(),
            tags: Vec::new(),
            load: Task::ready(()),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (branches, tags) = self.repository.update(cx, |repository, _| {
            (repository.branches(), repository.tags())
        });
        self.load = cx.spawn_in(window, async move |this, cx| {
            let branches = branches.await;
            let tags = tags.await;
            this.update_in(cx, |this, window, cx| {
                match branches {
                    Ok(Ok(scan)) => this.branches = scan.branches,
                    Ok(Err(error)) => this.show_error(error, cx),
                    Err(error) => this.show_error(error.into(), cx),
                }
                match tags {
                    Ok(Ok(tags)) => this.tags = tags,
                    Ok(Err(error)) => this.show_error(error, cx),
                    Err(error) => this.show_error(error.into(), cx),
                }
                this.show_choices(window, cx);
                this.check(Field::Upstream, window, cx);
            })
            .log_err();
        });
    }

    fn show_error(&self, error: anyhow::Error, cx: &mut Context<Self>) {
        let message = format!("The branches and tags could not be read: {error}");
        self.workspace
            .update(cx, |workspace, cx| show_problem(workspace, message, cx))
            .log_err();
    }

    fn current_branch(&self, cx: &App) -> Option<String> {
        let branch = self.repository.read(cx).branch.as_ref()?;
        Some(branch.name().to_string())
    }

    /// The branch that is rebased.
    fn rebased(&self, cx: &App) -> String {
        self.options
            .has(SWITCH)
            .then(|| self.branch_field.read(cx).value().map(ToString::to_string))
            .flatten()
            .or_else(|| self.current_branch(cx))
            .unwrap_or_else(|| "HEAD".into())
    }

    fn show_choices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut local = self
            .branches
            .iter()
            .filter(|branch| !branch.is_remote())
            .map(|branch| Choice::new(branch.name().to_string(), branch.name().to_string()))
            .collect::<Vec<_>>();
        local.sort_by(|first, second| first.label.cmp(&second.label));
        let current = self.current_branch(cx);
        let chosen = self
            .branch_field
            .read(cx)
            .value()
            .cloned()
            .or_else(|| current.map(SharedString::from));
        self.branch_field
            .update(cx, |field, cx| field.set_choices(local, chosen, window, cx));

        let rebased = format!("refs/heads/{}", self.rebased(cx));
        let mut bases = self
            .branches
            .iter()
            .filter(|branch| {
                branch.ref_name.as_ref() != rebased && !branch.ref_name.ends_with("/HEAD")
            })
            .collect::<Vec<_>>();
        bases.sort_by(|first, second| {
            (first.is_remote(), first.name()).cmp(&(second.is_remote(), second.name()))
        });
        let mut bases = bases
            .into_iter()
            .map(|branch| Choice::new(branch.ref_name.clone(), branch.name().to_string()))
            .collect::<Vec<_>>();
        bases.extend(
            self.tags
                .iter()
                .map(|tag| Choice::new(format!("refs/tags/{tag}"), tag.clone()).detail("tag")),
        );
        for field in [&self.upstream_field, &self.onto_field] {
            let value = field.read(cx).value().cloned();
            field.update(cx, |field, cx| {
                field.set_choices(bases.clone(), value, window, cx)
            });
        }
        cx.notify();
    }

    fn check(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let value = match field {
            Field::Upstream => self.upstream_field.read(cx).value().cloned(),
            Field::Onto => self.onto_field.read(cx).value().cloned(),
        };
        let check = value.map(|value| {
            let found = self.repository.update(cx, |repository, _| {
                repository.find_commit(value.to_string())
            });
            cx.spawn_in(window, async move |this, cx| {
                let found = match found.await {
                    Ok(Ok(found)) => found,
                    Ok(Err(error)) => {
                        log::error!("git rev-parse failed: {error:#}");
                        None
                    }
                    Err(_) => return,
                };
                this.update(cx, |this, cx| {
                    match field {
                        Field::Upstream => this.upstream.found = Some(found),
                        Field::Onto => this.onto.found = Some(found),
                    }
                    cx.notify();
                })
                .log_err();
            })
        });
        let revision = Revision {
            found: None,
            _check: check,
        };
        match field {
            Field::Upstream => self.upstream = revision,
            Field::Onto => self.onto = revision,
        }
        cx.notify();
    }

    pub(crate) fn toggle(
        &mut self,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.options.toggle(label);
        // What was the upstream is what the commits go onto, and back.
        if label == "--onto" {
            let (from, to) = if self.options.has("--onto") {
                (&self.upstream_field, &self.onto_field)
            } else {
                (&self.onto_field, &self.upstream_field)
            };
            let value = from.read(cx).value().cloned();
            let (from, to) = (from.clone(), to.clone());
            from.update(cx, |field, cx| field.set_value(None, window, cx));
            to.update(cx, |field, cx| field.set_value(value, window, cx));
            self.check(Field::Upstream, window, cx);
            self.check(Field::Onto, window, cx);
        }
        self.show_choices(window, cx);
    }

    fn operation_problem(&self, cx: &App) -> Option<&'static str> {
        match self.repository.read(cx).operation.as_ref()?.kind {
            OperationKind::Rebase => Some("Rebase in progress"),
            _ => Some("Another Git operation is in progress."),
        }
    }

    /// Why a revision cannot be used.
    pub(crate) fn problem(&self, cx: &App) -> Option<String> {
        let not_found = |revision: &Revision, field: &Entity<ChoiceField>| {
            let value = field.read(cx).value()?;
            matches!(revision.found, Some(None)).then(|| format!("Commit '{value}' was not found."))
        };
        let upstream = (!self.options.has("--root"))
            .then(|| not_found(&self.upstream, &self.upstream_field))
            .flatten();
        let onto = self
            .options
            .has("--onto")
            .then(|| not_found(&self.onto, &self.onto_field))
            .flatten();
        let interactive = (self.options.has("--interactive")
            && matches!(&self.upstream.found, Some(Some(found)) if found.first_after.is_none()))
        .then(|| {
            "--interactive changes the commits the current branch has on top of an older one. \
             Choose a commit that the branch is built on."
                .to_string()
        });
        upstream.or(onto).or(interactive)
    }

    pub(crate) fn command(&self, cx: &App) -> Option<IntegrationCommand> {
        if self.operation_problem(cx).is_some() || self.problem(cx).is_some() {
            return None;
        }
        let has_root = self.options.has("--root");
        let upstream = if has_root {
            None
        } else {
            matches!(self.upstream.found, Some(Some(_))).then_some(())?;
            Some(self.upstream_field.read(cx).value()?.to_string())
        };
        let mut onto = None;
        if self.options.has("--onto") {
            match self.onto_field.read(cx).value() {
                Some(value) => {
                    matches!(self.onto.found, Some(Some(_))).then_some(())?;
                    onto = Some(value.to_string());
                }
                None if has_root => {}
                None => return None,
            }
        }
        let branch = if self.options.has(SWITCH) {
            Some(self.branch_field.read(cx).value()?.to_string())
        } else {
            None
        };
        Some(IntegrationCommand::Rebase {
            upstream,
            options: RebaseOptions {
                onto,
                branch,
                rebase_merges: self.options.has("--rebase-merges"),
                keep_empty: self.options.has("--keep-empty"),
                update_refs: self.options.has("--update-refs"),
                autosquash: if self.options.has("--autosquash") {
                    Some(true)
                } else {
                    self.options.has("--no-autosquash").then_some(false)
                },
            },
        })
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
        let Some(IntegrationCommand::Rebase { upstream, options }) = self.command(cx) else {
            return;
        };
        let remembered = Remembered {
            revision: options.onto.clone().or_else(|| upstream.clone()),
            options: self
                .options
                .labels()
                .into_iter()
                .filter(|label| *label != SWITCH && *label != "--onto")
                .map(String::from)
                .collect(),
        };
        dialog_options::remember(DIALOG, remembered, &self.workspace, cx);
        if self.options.has("--interactive") {
            let first = match &self.upstream.found {
                Some(Some(found)) => found
                    .first_after
                    .as_ref()
                    .and_then(|sha| sha.parse::<Oid>().log_err()),
                _ => None,
            };
            if let Some(first) = first {
                let operations = BranchOperations {
                    workspace: self.workspace.clone(),
                    repository: self.repository.clone(),
                };
                cx.emit(DismissEvent);
                window.defer(cx, move |window, cx| {
                    operations.show_rebase_dialog(first, window, cx)
                });
            }
            return;
        }
        let rebased = self.rebased(cx);
        let target = options
            .onto
            .clone()
            .or_else(|| upstream.clone())
            .map(|target| {
                let short = ["refs/heads/", "refs/remotes/", "refs/tags/"]
                    .iter()
                    .find_map(|prefix| target.strip_prefix(prefix));
                short.map_or_else(|| target.clone(), str::to_string)
            });
        let message = match target {
            Some(target) => format!("Rebased {rebased} onto {target}"),
            None => format!("Rebased {rebased} from the root"),
        };
        integration::run(
            self.workspace.clone(),
            vec![Integration {
                repository: self.repository.clone(),
                command: IntegrationCommand::Rebase { upstream, options },
            }],
            Purpose::Rebase(message.into()),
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
        if self.options.has("--onto") {
            fields.push(self.onto_field.focus_handle(cx));
        }
        if !self.options.has("--root") {
            fields.push(self.upstream_field.focus_handle(cx));
        }
        if self.options.has(SWITCH) {
            fields.push(self.branch_field.focus_handle(cx));
        }
        dialog_options::focus_sibling(&fields, is_backwards, window, cx);
    }
}

impl EventEmitter<DismissEvent> for RebaseOntoDialog {}
impl ModalView for RebaseOntoDialog {}

impl Focusable for RebaseOntoDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RebaseOntoDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .current_branch(cx)
            .map_or_else(|| "Rebase".to_string(), |head| format!("Rebase {head}"));
        let has_onto = self.options.has("--onto");
        let has_root = self.options.has("--root");
        let can_rebase = self.command(cx).is_some();
        let row = |label: &'static str, field: &Entity<ChoiceField>, cx: &App| {
            h_flex()
                .gap_2()
                .child(Label::new(label).buffer_font(cx))
                .child(div().flex_1().child(field.clone()))
        };
        dialog_frame(title, false, cx)
            .w(spec_rems(640.))
            .track_focus(&self.focus_handle)
            .key_context("RebaseDialog menu")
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
                        if has_onto {
                            this.child(row("git rebase --onto", &self.onto_field, cx))
                        } else if has_root {
                            this.child(Label::new("git rebase").buffer_font(cx))
                        } else {
                            this.child(row("git rebase", &self.upstream_field, cx))
                        }
                    })
                    .when(self.options.has(SWITCH), |this| {
                        this.child(row("Branch to rebase", &self.branch_field, cx))
                    })
                    .when(has_onto && !has_root, |this| {
                        this.child(row("Old base", &self.upstream_field, cx))
                    })
                    .children(
                        self.problem(cx)
                            .map(|problem| Label::new(problem).color(Color::Error)),
                    )
                    .children(self.options.chips(cx))
                    .children(
                        self.operation_problem(cx)
                            .map(|problem| Label::new(problem).color(Color::Error)),
                    )
                    .child(
                        Label::new(
                            "Uncommitted changes are stashed before the rebase and restored \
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
                        "rebase",
                        "Rebase",
                        can_rebase,
                        cx.listener(|this, _, window, cx| this.confirm(&menu::Confirm, window, cx)),
                    )),
            )
    }
}
