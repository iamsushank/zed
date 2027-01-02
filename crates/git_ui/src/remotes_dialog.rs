//! Manage Remotes…: the remotes of a repository, to be added, changed and removed.

use crate::{
    choice_field::{ChoiceField, ChoiceMade},
    dialog_options, integration,
    shelf_ui::{confirm_button, dialog_frame, show_problem, text_field},
};
use editor::{
    Editor, EditorEvent,
    actions::{Backtab, Tab},
};
use git::{console::redact, integrate::RemoteEdit};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel,
    Subscription, Task, Window,
};
use project::git_store::Repository;
use ui::{Tooltip, prelude::*, spec_rems};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

pub(crate) fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.project().read(cx).is_local() {
        show_problem(
            workspace,
            "Remotes cannot be managed in remote projects yet",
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
    workspace.toggle_modal(window, cx, |window, cx| {
        RemotesDialog::new(repositories, active, window, cx)
    });
}

/// What is wrong with the name of a remote, given the names of the other remotes.
fn remote_name_problem<'a>(
    name: &str,
    mut others: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Enter a remote name".into());
    }
    let is_invalid = name.starts_with('-')
        || name.contains("..")
        || name.contains(|character: char| {
            character.is_whitespace() || "~^:?*[\\".contains(character)
        });
    if is_invalid {
        return Some("Invalid remote name".into());
    }
    others
        .any(|other| other == name)
        .then(|| format!("Remote '{name}' already exists"))
}

/// The form that adds a remote or changes one.
pub(crate) struct RemoteForm {
    /// The name of the remote that is changed.
    original: Option<String>,
    /// The address as the form first showed it, without its password.
    shown_url: String,
    pub(crate) name_editor: Entity<Editor>,
    pub(crate) url_editor: Entity<Editor>,
    is_saving: bool,
    /// What Git said about the last attempt.
    failure: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl RemoteForm {
    #[cfg(test)]
    pub(crate) fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }
}

pub(crate) struct RemotesDialog {
    repositories: Vec<Entity<Repository>>,
    repository: Entity<Repository>,
    repository_field: Entity<ChoiceField>,
    /// Names and addresses, in the order of the names.
    remotes: Vec<(String, String)>,
    selected: usize,
    pub(crate) form: Option<RemoteForm>,
    failure: Option<String>,
    load: Task<()>,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl RemotesDialog {
    fn new(
        repositories: Vec<Entity<Repository>>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repository_field = cx.new(|cx| ChoiceField::new("Repository", window, cx));
        let choices = dialog_options::repository_choices(&repositories, cx);
        let current = repository
            .read(cx)
            .work_directory_abs_path
            .display()
            .to_string();
        repository_field.update(cx, |field, cx| {
            field.set_choices(choices, Some(current.into()), window, cx)
        });
        let subscription = cx.subscribe_in(
            &repository_field,
            window,
            |this, field, _: &ChoiceMade, window, cx| {
                if let Some(repository) =
                    dialog_options::chosen_repository(field, &this.repositories, cx)
                {
                    this.repository = repository;
                    this.remotes.clear();
                    this.selected = 0;
                    this.failure = None;
                    this.load(window, cx);
                }
            },
        );
        let mut this = Self {
            repositories,
            repository,
            repository_field,
            remotes: Vec::new(),
            selected: 0,
            form: None,
            failure: None,
            load: Task::ready(()),
            focus_handle: cx.focus_handle(),
            _subscription: subscription,
        };
        this.load(window, cx);
        this
    }

    pub(crate) fn shown_remotes(&self) -> Vec<(String, String)> {
        self.remotes
            .iter()
            .map(|(name, url)| (name.clone(), redact(url).into_owned()))
            .collect()
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let remotes = self
            .repository
            .update(cx, |repository, _| repository.remote_urls());
        self.load = cx.spawn_in(window, async move |this, cx| {
            let result = remotes.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(remotes)) => {
                        let selected = this.selected_remote().map(|(name, _)| name.clone());
                        this.remotes = remotes.into_iter().collect();
                        this.remotes.sort();
                        this.selected = this
                            .remotes
                            .iter()
                            .position(|(name, _)| Some(name) == selected.as_ref())
                            .unwrap_or(0);
                    }
                    Ok(Err(error)) => this.failure = Some(redact(&error.to_string()).into()),
                    Err(error) => this.failure = Some(error.to_string()),
                }
                cx.notify();
            })
            .log_err();
        });
    }

    fn selected_remote(&self) -> Option<&(String, String)> {
        self.remotes.get(self.selected)
    }

    pub(crate) fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index.min(self.remotes.len().saturating_sub(1));
        cx.notify();
    }

    pub(crate) fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_form(None, window, cx);
    }

    pub(crate) fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let remote = self.selected_remote().cloned();
        if remote.is_some() {
            self.open_form(remote, window, cx);
        }
    }

    fn open_form(
        &mut self,
        remote: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = match &remote {
            Some((name, _)) => name.clone(),
            None if self.remotes.iter().any(|(name, _)| name == "origin") => String::new(),
            None => "origin".into(),
        };
        let shown_url = remote
            .as_ref()
            .map_or_else(String::new, |(_, url)| redact(url).into_owned());
        let field = |text: String, window: &mut Window, cx: &mut Context<Self>| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(text, window, cx);
                editor
            });
            let subscription = cx.subscribe(&editor, |this, _, event, cx| {
                if matches!(event, EditorEvent::BufferEdited)
                    && let Some(form) = &mut this.form
                {
                    form.failure = None;
                    cx.notify();
                }
            });
            (editor, subscription)
        };
        let (name_editor, name_subscription) = field(name, window, cx);
        let (url_editor, url_subscription) = field(shown_url.clone(), window, cx);
        window.focus(&name_editor.focus_handle(cx), cx);
        self.form = Some(RemoteForm {
            original: remote.map(|(name, _)| name),
            shown_url,
            name_editor,
            url_editor,
            is_saving: false,
            failure: None,
            _subscriptions: [name_subscription, url_subscription],
        });
        cx.notify();
    }

    /// Why the form cannot be saved.
    pub(crate) fn form_problem(&self, cx: &App) -> Option<String> {
        let form = self.form.as_ref()?;
        let others = self
            .remotes
            .iter()
            .map(|(name, _)| name.as_str())
            .filter(|name| Some(*name) != form.original.as_deref());
        remote_name_problem(&form.name_editor.read(cx).text(cx), others).or_else(|| {
            form.url_editor
                .read(cx)
                .text(cx)
                .trim()
                .is_empty()
                .then(|| "Enter the remote URL".into())
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form_problem(cx).is_some() {
            return;
        }
        let Some(form) = &mut self.form else {
            return;
        };
        if form.is_saving {
            return;
        }
        let name = form.name_editor.read(cx).text(cx).trim().to_string();
        let url = form.url_editor.read(cx).text(cx).trim().to_string();
        let edit = match &form.original {
            Some(original) => RemoteEdit::Change {
                name: original.clone(),
                new_name: name,
                // The shown address may lack the password that the stored one has.
                url: (url != form.shown_url).then_some(url),
            },
            None => RemoteEdit::Add { name, url },
        };
        form.is_saving = true;
        form.failure = None;
        self.apply(edit, window, cx);
    }

    fn apply(&mut self, edit: RemoteEdit, window: &mut Window, cx: &mut Context<Self>) {
        let result = self
            .repository
            .update(cx, |repository, _| repository.edit_remote(edit));
        self.failure = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = match result.await {
                Ok(result) => result,
                Err(error) => Err(error.into()),
            };
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.close_form(window, cx),
                    Err(error) => {
                        let message = redact(&error.to_string()).into_owned();
                        match &mut this.form {
                            Some(form) => {
                                form.is_saving = false;
                                form.failure = Some(message);
                            }
                            None => this.failure = Some(message),
                        }
                    }
                }
                this.load(window, cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, _)) = self.selected_remote().cloned() else {
            return;
        };
        let question = format!("Remove remote '{name}'? Its remote-tracking branches are deleted.");
        let answer = window.prompt(
            PromptLevel::Warning,
            "Remove Remote",
            Some(&question),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| {
                    this.apply(RemoteEdit::Remove { name }, window, cx)
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Escape leaves the form first.
    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        match &self.form {
            Some(form) if form.is_saving => {}
            Some(_) => self.close_form(window, cx),
            None => cx.emit(DismissEvent),
        }
    }

    pub(crate) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.form.is_some() {
            self.save(window, cx);
        } else if self.selected_remote().is_some() {
            self.edit(window, cx);
        } else {
            cx.emit(DismissEvent);
        }
    }

    fn move_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.form {
            let fields = [
                form.name_editor.focus_handle(cx),
                form.url_editor.focus_handle(cx),
            ];
            dialog_options::focus_sibling(&fields, false, window, cx);
        }
    }

    fn render_form(&self, form: &RemoteForm, cx: &mut Context<Self>) -> gpui::Div {
        let problem = self.form_problem(cx);
        let is_untouched = form.name_editor.read(cx).text(cx).is_empty()
            && form.url_editor.read(cx).text(cx).is_empty();
        let shown_problem = problem
            .clone()
            .or_else(|| form.failure.clone())
            .filter(|_| !is_untouched);
        let row = |label: &'static str, editor: &Entity<Editor>, cx: &App| {
            h_flex()
                .gap_2()
                .child(div().w(spec_rems(48.)).child(Label::new(label)))
                .child(text_field(editor, cx))
        };
        let title = if form.original.is_some() {
            "Edit Remote"
        } else {
            "Define Remote"
        };
        dialog_frame(title, false, cx)
            .w(spec_rems(460.))
            .child(
                ui::dialog_body()
                    .child(row("Name:", &form.name_editor, cx))
                    .child(row("URL:", &form.url_editor, cx))
                    .children(shown_problem.map(|problem| Label::new(problem).color(Color::Error))),
            )
            .child(
                ui::dialog_footer()
                    .child(
                        ui::DialogButton::new("cancel", "Cancel")
                            .disabled(form.is_saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel(&menu::Cancel, window, cx)
                            })),
                    )
                    .child(confirm_button(
                        "ok",
                        "OK",
                        problem.is_none() && !form.is_saving,
                        cx.listener(|this, _, window, cx| this.save(window, cx)),
                    )),
            )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let colors = cx.theme().colors().clone();
        let has_selection = self.selected_remote().is_some();
        let cells = |name: String, url: String| {
            h_flex()
                .w_full()
                .h(spec_rems(24.))
                .child(
                    div()
                        .w(gpui::relative(0.3))
                        .px(spec_rems(8.))
                        .child(Label::new(name).truncate()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(spec_rems(8.))
                        .child(Label::new(url).truncate()),
                )
        };
        let rows = self
            .shown_remotes()
            .into_iter()
            .enumerate()
            .map(|(index, (name, url))| {
                cells(name, url)
                    .id(("remote", index))
                    .when(index == self.selected, |this| {
                        this.bg(colors.element_selected)
                    })
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.select(index, cx);
                            if event.click_count() > 1 {
                                this.edit(window, cx);
                            }
                        }),
                    )
            })
            .collect::<Vec<_>>();
        let button = |id: &'static str, icon, label: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(label))
        };
        dialog_frame("Git Remotes", false, cx)
            .w(spec_rems(600.))
            .child(
                ui::dialog_body()
                    .when(self.repositories.len() > 1, |this| {
                        this.child(self.repository_field.clone())
                    })
                    .child(
                        v_flex()
                            .w_full()
                            .min_h(spec_rems(200.))
                            .border_1()
                            .border_color(colors.border)
                            .rounded(px(4.))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .px_1()
                                    .border_b_1()
                                    .border_color(colors.border)
                                    .child(
                                        button("add-remote", IconName::Plus, "Add Remote…")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add(window, cx)
                                            })),
                                    )
                                    .child(
                                        button("remove-remote", IconName::Dash, "Remove Remote")
                                            .disabled(!has_selection)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.remove(window, cx)
                                            })),
                                    )
                                    .child(
                                        button("edit-remote", IconName::Pencil, "Edit Remote…")
                                            .disabled(!has_selection)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.edit(window, cx)
                                            })),
                                    ),
                            )
                            .child(cells("Name".into(), "URL".into()).text_color(colors.text_muted))
                            .child(
                                v_flex()
                                    .id("remotes")
                                    .max_h(spec_rems(240.))
                                    .overflow_y_scroll()
                                    .when(rows.is_empty(), |this| {
                                        this.child(
                                            div().px(spec_rems(8.)).child(
                                                Label::new("No remotes").color(Color::Muted),
                                            ),
                                        )
                                    })
                                    .children(rows),
                            ),
                    )
                    .children(
                        self.failure
                            .clone()
                            .map(|failure| Label::new(failure).color(Color::Error)),
                    ),
            )
            .child(ui::dialog_footer().child(confirm_button(
                "ok",
                "OK",
                true,
                cx.listener(|_, _, _, cx| cx.emit(DismissEvent)),
            )))
    }
}

impl EventEmitter<DismissEvent> for RemotesDialog {}
impl ModalView for RemotesDialog {}

impl Focusable for RemotesDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RemotesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.form {
            Some(form) => self.render_form(form, cx),
            None => self.render_list(cx),
        };
        content
            .track_focus(&self.focus_handle)
            .key_context("GitRemotesDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.select(this.selected.saturating_sub(1), cx)
            }))
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(this.selected + 1, cx)),
            )
            .capture_action(cx.listener(|this, _: &Tab, window, cx| {
                cx.stop_propagation();
                this.move_focus(window, cx)
            }))
            .capture_action(cx.listener(|this, _: &Backtab, window, cx| {
                cx.stop_propagation();
                this.move_focus(window, cx)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_names_are_said_to_be_bad() {
        let problem = |name| remote_name_problem(name, ["origin"].into_iter());
        assert_eq!(problem(" ").as_deref(), Some("Enter a remote name"));
        for name in ["a b", "-x", "a..b", "a:b", "a*"] {
            assert_eq!(
                problem(name).as_deref(),
                Some("Invalid remote name"),
                "{name}"
            );
        }
        assert_eq!(
            problem("origin").as_deref(),
            Some("Remote 'origin' already exists")
        );
        assert_eq!(problem("upstream"), None);
    }
}
