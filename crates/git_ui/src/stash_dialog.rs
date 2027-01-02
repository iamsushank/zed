//! The Stash and Unstash dialogs, and how what they start is run and reported.

use crate::{
    commit_view::{CommitView, CommitViewOptions},
    shelf_ui::{
        confirm_button, dialog_frame, resolve_conflicts, show_message, show_problem, text_field,
    },
};
use anyhow::Result;
use collections::HashSet;
use editor::{Editor, EditorEvent};
use git::{
    local_changes::{LocalChangesOutcome, LocalChangesRequest},
    operation::Refusal,
    stash::StashEntry,
};
use git_ui_core::notifications::show_error_toast;
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PromptLevel, SharedString, Subscription, WeakEntity, Window,
};
use project::{
    Project,
    git_store::{Repository, RepositoryEvent},
};
use ui::{Checkbox, ContextMenu, DropdownMenu, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// Saves the edited files of the repository, so that what Git does includes what the user sees.
pub(crate) async fn save_repository_buffers(
    project: &WeakEntity<Project>,
    repository: &Entity<Repository>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let saving = project.update(cx, |project, cx| {
        let directory = repository.read(cx).work_directory_abs_path.clone();
        let buffers: HashSet<_> = project
            .opened_buffers(cx)
            .into_iter()
            .filter(|buffer| {
                let buffer = buffer.read(cx);
                // Saving a file that changed on disk in the meantime would overwrite that change.
                buffer.is_dirty()
                    && !buffer.has_conflict()
                    && buffer
                        .file()
                        .and_then(|file| file.as_local())
                        .is_some_and(|file| file.abs_path(cx).starts_with(&directory))
            })
            .collect();
        project.save_buffers(buffers, cx)
    })?;
    saving.await
}

/// Shows why something was not done: in the words of the refusal, or with Git's output.
pub(crate) fn report_failure(
    workspace: &WeakEntity<Workspace>,
    command: impl Into<SharedString>,
    error: anyhow::Error,
    cx: &mut AsyncWindowContext,
) {
    let command = command.into();
    log::error!("git {command} failed: {error:#}");
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    match error.downcast_ref::<Refusal>() {
        Some(refusal) => {
            let reason = refusal.to_string();
            workspace.update(cx, |workspace, cx| show_problem(workspace, reason, cx));
        }
        None => {
            cx.update(|_, cx| show_error_toast(workspace, command, error, cx))
                .log_err();
        }
    }
}

/// Saves the edited files, runs the request, and reports what came of it.
fn run_request(
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    request: LocalChangesRequest,
    success: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    let success = success.into();
    let project = workspace
        .read_with(cx, |workspace, _| workspace.project().downgrade())
        .log_err();
    window
        .spawn(cx, async move |cx| {
            let command = request.command();
            let result: Result<LocalChangesOutcome> = async {
                if let Some(project) = &project {
                    save_repository_buffers(project, &repository, cx).await?;
                }
                repository
                    .update(cx, |repository, _| repository.local_changes(request))
                    .await?
            }
            .await;
            match result {
                Ok(LocalChangesOutcome::Done) => {
                    workspace
                        .update(cx, |workspace, cx| show_message(workspace, success, cx))
                        .log_err();
                }
                Ok(
                    LocalChangesOutcome::Conflicts(paths)
                    | LocalChangesOutcome::StoppedWithChangesStashed(paths),
                ) => {
                    workspace
                        .update_in(cx, |_, window, cx| {
                            resolve_conflicts(repository, paths, window, cx)
                        })
                        .log_err();
                }
                Ok(
                    LocalChangesOutcome::RestoreFailed(message)
                    | LocalChangesOutcome::CopyFailed(message),
                ) => {
                    workspace
                        .update(cx, |workspace, cx| show_problem(workspace, message, cx))
                        .log_err();
                }
                Err(error) => report_failure(&workspace, command, error, cx),
            }
        })
        .detach();
}

fn active_repository(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<Entity<Repository>> {
    let repository = workspace.project().read(cx).active_repository(cx);
    if repository.is_none() {
        show_message(workspace, "The project has no Git repository", cx);
    }
    repository
}

/// Stashes and dialogs of stashes can do less over a connection to another computer.
fn is_local(project: &Entity<Project>, cx: &App) -> bool {
    let project = project.read(cx);
    project.is_local() && project.git_store().read(cx).is_local()
}

fn repository_picker(
    project: &Entity<Project>,
    selected: &Entity<Repository>,
    on_pick: impl Fn(Entity<Repository>, &mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let mut repositories: Vec<_> = project
        .read(cx)
        .repositories(cx)
        .values()
        .map(|repository| (repository.read(cx).display_name(), repository.clone()))
        .collect();
    if repositories.len() < 2 {
        return None;
    }
    repositories.sort_by(|left, right| left.0.cmp(&right.0));
    let label = selected.read(cx).display_name();
    let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
        for (name, repository) in repositories {
            let on_pick = on_pick.clone();
            menu = menu.entry(name, None, move |window, cx| {
                on_pick(repository.clone(), window, cx)
            });
        }
        menu
    });
    Some(
        h_flex()
            .gap_2()
            .child(Label::new("Repository:").color(Color::Muted))
            .child(DropdownMenu::new("repository", label, menu))
            .into_any_element(),
    )
}

fn current_branch(repository: &Entity<Repository>, cx: &App) -> SharedString {
    repository.read(cx).branch.as_ref().map_or_else(
        || "Detached HEAD".into(),
        |branch| branch.name().to_string().into(),
    )
}

pub(crate) struct StashDialog {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    pub(crate) repository: Entity<Repository>,
    pub(crate) message_editor: Entity<Editor>,
    pub(crate) keep_index: bool,
    pub(crate) include_untracked: bool,
}

impl StashDialog {
    pub(crate) fn show(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(repository) = active_repository(workspace, cx) else {
            return;
        };
        let weak_workspace = workspace.weak_handle();
        let project = workspace.project().clone();
        workspace.toggle_modal(window, cx, |window, cx| {
            let message_editor = cx.new(|cx| {
                let mut editor = Editor::auto_height(3, 6, window, cx);
                editor.set_placeholder_text("WIP", window, cx);
                editor
            });
            Self {
                workspace: weak_workspace,
                project,
                repository,
                message_editor,
                keep_index: false,
                include_untracked: false,
            }
        });
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message_editor.read(cx).text(cx).trim().to_string();
        run_request(
            self.workspace.clone(),
            self.repository.clone(),
            LocalChangesRequest::StashPush {
                message: (!message.is_empty()).then_some(message),
                keep_index: self.keep_index,
                include_untracked: self.include_untracked,
            },
            "Changes stashed",
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for StashDialog {}
impl ModalView for StashDialog {}

impl Focusable for StashDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.message_editor.focus_handle(cx)
    }
}

impl Render for StashDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let picker = repository_picker(
            &self.project,
            &self.repository,
            move |repository, _, cx| {
                this.update(cx, |this, cx| {
                    this.repository = repository;
                    cx.notify();
                })
                .log_err();
            },
            window,
            cx,
        );
        dialog_frame("Stash", false, cx)
            .key_context("StashDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                    this.confirm(window, cx)
                }),
            )
            .child(
                ui::dialog_body()
                    .children(picker)
                    .child(Label::new(format!(
                        "Current branch: {}",
                        current_branch(&self.repository, cx)
                    )))
                    .child(Label::new("Message:"))
                    .child(text_field(&self.message_editor, cx))
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                Checkbox::new("keep-index", self.keep_index.into())
                                    .label("Keep index")
                                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                        this.keep_index = *state == ToggleState::Selected;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("include-untracked", self.include_untracked.into())
                                    .label("Include untracked files")
                                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                        this.include_untracked = *state == ToggleState::Selected;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "create-stash",
                        "Create Stash",
                        true,
                        cx.listener(|this, _, window, cx| this.confirm(window, cx)),
                    )),
            )
    }
}

/// The message of a stash as Git lists it.
fn full_message(entry: &StashEntry) -> String {
    match &entry.branch {
        Some(branch) => format!("On {branch}: {}", entry.message),
        None => entry.message.clone(),
    }
}

pub(crate) struct UnstashDialog {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    pub(crate) repository: Entity<Repository>,
    selected: usize,
    pub(crate) pop: bool,
    pub(crate) reinstate_index: bool,
    pub(crate) branch_editor: Entity<Editor>,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl UnstashDialog {
    pub(crate) fn show(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(repository) = active_repository(workspace, cx) else {
            return;
        };
        let weak_workspace = workspace.weak_handle();
        let project = workspace.project().clone();
        workspace.toggle_modal(window, cx, |window, cx| {
            let branch_editor = cx.new(|cx| Editor::single_line(window, cx));
            let subscriptions = [
                Self::watch(&repository, cx),
                cx.subscribe(&branch_editor, |_, _, event, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        cx.notify();
                    }
                }),
            ];
            Self {
                workspace: weak_workspace,
                project,
                repository,
                selected: 0,
                pop: false,
                reinstate_index: false,
                branch_editor,
                focus_handle: cx.focus_handle(),
                _subscriptions: subscriptions,
            }
        });
    }

    fn watch(repository: &Entity<Repository>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(repository, |_, _, event, cx| {
            if matches!(
                event,
                RepositoryEvent::StashEntriesChanged | RepositoryEvent::HeadChanged
            ) {
                cx.notify();
            }
        })
    }

    pub(crate) fn stashes(&self, cx: &App) -> Vec<StashEntry> {
        self.repository.read(cx).cached_stash().entries.to_vec()
    }

    fn chosen(&self, cx: &App) -> Option<StashEntry> {
        let stashes = self.stashes(cx);
        let last = stashes.len().checked_sub(1)?;
        stashes.into_iter().nth(self.selected.min(last))
    }

    fn move_selection(&mut self, offset: isize, cx: &mut Context<Self>) {
        let count = self.stashes(cx).len();
        if let Some(index) = self.selected.checked_add_signed(offset)
            && index < count
        {
            self.selected = index;
            cx.notify();
        }
    }

    fn new_branch(&self, cx: &App) -> String {
        self.branch_editor.read(cx).text(cx).trim().to_string()
    }

    fn branch_error(&self, cx: &App) -> Option<String> {
        let name = self.new_branch(cx);
        if name.is_empty() {
            return None;
        }
        let repository = self.repository.read(cx);
        branch_name_error(
            &name,
            repository
                .branch_list
                .iter()
                .map(|branch| (branch.name(), branch.is_remote())),
        )
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stash) = self.chosen(cx) else {
            return;
        };
        if self.branch_error(cx).is_some() {
            return;
        }
        let new_branch = self.new_branch(cx);
        let new_branch = (!new_branch.is_empty()).then_some(new_branch);
        let reference = format!("stash@{{{}}}", stash.index);
        let success = match &new_branch {
            Some(branch) => format!("Unstashed {reference} on branch {branch}"),
            None if self.pop => format!("Unstashed {reference}"),
            None => format!("Applied {reference}"),
        };
        let request = LocalChangesRequest::Unstash {
            stash: stash.oid.to_string(),
            pop: self.pop,
            reinstate_index: self.reinstate_index,
            new_branch,
        };
        if is_local(&self.project, cx) {
            run_request(
                self.workspace.clone(),
                self.repository.clone(),
                request,
                success,
                window,
                cx,
            );
        } else {
            crate::shelf_ui::unstash(
                self.workspace.clone(),
                self.repository.clone(),
                Some(stash.index),
                self.pop,
                window,
                cx,
            );
        }
        cx.emit(DismissEvent);
    }

    fn show_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stash) = self.chosen(cx) else {
            return;
        };
        CommitView::open(
            stash.oid.to_string(),
            self.repository.downgrade(),
            self.workspace.clone(),
            CommitViewOptions {
                stash: Some(stash.index),
                ..Default::default()
            },
            window,
            cx,
        );
        cx.emit(DismissEvent);
    }

    pub(crate) fn drop_stash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stash) = self.chosen(cx) else {
            return;
        };
        let reference = format!("stash@{{{}}}", stash.index);
        let question = format!(
            "Drop {reference} “{}”? This cannot be undone.",
            full_message(&stash)
        );
        if is_local(&self.project, cx) {
            self.ask_and_run(
                "Drop Stash",
                question,
                "Drop",
                LocalChangesRequest::DropStash {
                    stash: stash.oid.to_string(),
                },
                format!("Dropped {reference}"),
                window,
                cx,
            );
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Drop Stash",
            Some(&question),
            &["Drop", "Cancel"],
            cx,
        );
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                if answer.await != Ok(0) {
                    return;
                }
                let dropped = repository
                    .update(cx, |repository, cx| {
                        repository.stash_drop(Some(stash.index), cx)
                    })
                    .await;
                if let Err(error) = dropped
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result)
                {
                    report_failure(&workspace, "stash drop", error, cx);
                }
            })
            .detach();
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stashes(cx).is_empty() {
            return;
        }
        let question = format!(
            "Clear all stashes in {}? This cannot be undone.",
            self.repository.read(cx).display_name()
        );
        self.ask_and_run(
            "Clear Stashes",
            question,
            "Clear",
            LocalChangesRequest::ClearStashes,
            "Stashes cleared".to_string(),
            window,
            cx,
        );
    }

    fn ask_and_run(
        &mut self,
        title: &'static str,
        question: String,
        button: &'static str,
        request: LocalChangesRequest,
        success: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            title,
            Some(&question),
            &[button, "Cancel"],
            cx,
        );
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                if answer.await == Ok(0) {
                    cx.update(|window, cx| {
                        run_request(workspace, repository, request, success, window, cx)
                    })
                    .log_err();
                }
            })
            .detach();
    }
}

/// Why a branch of this name cannot be made, if it cannot. Git checks the rest.
pub(crate) fn branch_name_error<'a>(
    name: &str,
    branches: impl Iterator<Item = (&'a str, bool)>,
) -> Option<String> {
    if name.eq_ignore_ascii_case("head") {
        return Some("HEAD is a reserved keyword".into());
    }
    if name.contains(|character: char| {
        character.is_whitespace() || character.is_control() || "~^:?*[\\".contains(character)
    }) {
        return Some("Branch name contains invalid characters".into());
    }
    if name.starts_with(['-', '/'])
        || name.ends_with(['/', '.'])
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name == "@"
        || name
            .split('/')
            .any(|part| part.starts_with('.') || part.ends_with(".lock"))
    {
        return Some("Invalid branch name".into());
    }
    for (branch, is_remote) in branches {
        if branch == name {
            return Some(if is_remote {
                format!("Branch name '{name}' conflicts with a remote branch")
            } else {
                format!("Branch '{name}' already exists")
            });
        }
        let is_inside = |outer: &str, inner: &str| {
            inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
        };
        if !is_remote && (is_inside(name, branch) || is_inside(branch, name)) {
            return Some(format!("Branch name '{name}' conflicts with '{branch}'"));
        }
    }
    None
}

impl EventEmitter<DismissEvent> for UnstashDialog {}
impl ModalView for UnstashDialog {}

impl Focusable for UnstashDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UnstashDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let picker = repository_picker(
            &self.project,
            &self.repository,
            move |repository, _, cx| {
                this.update(cx, |this, cx| {
                    this._subscriptions[0] = Self::watch(&repository, cx);
                    this.repository = repository;
                    this.selected = 0;
                    cx.notify();
                })
                .log_err();
            },
            window,
            cx,
        );
        let stashes = self.stashes(cx);
        let selected = self.selected.min(stashes.len().saturating_sub(1));
        let colors = cx.theme().colors();
        let (selected_background, hover_background, border) =
            (colors.element_selected, colors.element_hover, colors.border);
        let is_local = is_local(&self.project, cx);
        let branch_error = self.branch_error(cx);
        let makes_branch = is_local && !self.new_branch(cx).is_empty();
        let ready = !stashes.is_empty();
        let confirm_label = if makes_branch {
            "Create Branch"
        } else if self.pop {
            "Pop Stash"
        } else {
            "Apply Stash"
        };
        let side_button = |id: &'static str, label: &'static str| {
            ui::DialogButton::new(id, label).disabled(!ready)
        };
        let list = v_flex()
            .id("stashes")
            .flex_1()
            .min_w_0()
            .min_h(spec_rems(112.))
            .max_h(spec_rems(224.))
            .overflow_y_scroll()
            .p_1()
            .border_1()
            .border_color(border)
            .rounded_sm()
            .when(!ready, |list| {
                list.child(Label::new("No stashes").color(Color::Muted))
            })
            .children(stashes.iter().enumerate().map(|(row, stash)| {
                div()
                    .id(("stash", row))
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(row == selected, |this| this.bg(selected_background))
                    .hover(|this| this.bg(hover_background))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = row;
                        cx.notify();
                    }))
                    .child(
                        Label::new(format!(
                            "stash@{{{}}}: {}",
                            stash.index,
                            full_message(stash)
                        ))
                        .truncate(),
                    )
            }));
        dialog_frame("Unstash Changes", false, cx)
            .track_focus(&self.focus_handle)
            .key_context("UnstashDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_selection(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_selection(1, cx)))
            .child(
                ui::dialog_body()
                    .children(picker)
                    .child(Label::new(format!(
                        "Current branch: {}",
                        current_branch(&self.repository, cx)
                    )))
                    .child(Label::new("Stashes:"))
                    .child(
                        h_flex().items_start().gap_2().child(list).child(
                            v_flex()
                                .gap_2()
                                .child(side_button("show-changes", "Show Changes").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.show_changes(window, cx)
                                    }),
                                ))
                                .child(side_button("drop-stash", "Drop Stash").on_click(
                                    cx.listener(|this, _, window, cx| this.drop_stash(window, cx)),
                                ))
                                .when(is_local, |buttons| {
                                    buttons.child(
                                        side_button("clear-stashes", "Clear Stashes…").on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.clear(window, cx)
                                            }),
                                        ),
                                    )
                                }),
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                Checkbox::new("pop-stash", (self.pop || makes_branch).into())
                                    .label("Pop stash")
                                    .disabled(makes_branch)
                                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                        this.pop = *state == ToggleState::Selected;
                                        cx.notify();
                                    })),
                            )
                            .when(is_local, |options| {
                                options.child(
                                    Checkbox::new(
                                        "reinstate-index",
                                        (self.reinstate_index || makes_branch).into(),
                                    )
                                    .label("Reinstate index")
                                    .disabled(makes_branch)
                                    .on_click(cx.listener(
                                        |this, state: &ToggleState, _, cx| {
                                            this.reinstate_index = *state == ToggleState::Selected;
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    )
                    .when(is_local, |body| {
                        body.child(Label::new("As new branch:"))
                            .child(text_field(&self.branch_editor, cx))
                    })
                    .children(
                        branch_error
                            .clone()
                            .map(|error| Label::new(error).color(Color::Error)),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(confirm_button(
                        "unstash",
                        confirm_label,
                        ready && branch_error.is_none(),
                        cx.listener(|this, _, window, cx| this.confirm(window, cx)),
                    )),
            )
    }
}
