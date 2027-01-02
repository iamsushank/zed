//! The New Worktree dialog.

use crate::{
    shelf_ui::{confirm_button, dialog_frame, show_message, show_problem, text_field},
    stash_dialog::{branch_name_error, report_failure},
};
use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent};
use futures::{FutureExt as _, channel::oneshot, select_biased};
use git::{
    local_changes::{LocalChangesOutcome, LocalChangesRequest, WORKTREE_INCLUDE},
    repository::{Worktree, split_remote_branch},
};
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PathPromptOptions, SharedString, Subscription, WeakEntity, Window,
};
use project::{Project, git_store::Repository};
use std::path::{Path, PathBuf};
use ui::{Checkbox, ContextMenu, DropdownMenu, prelude::*};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, OpenOptions, Workspace};
use zed_actions::SwitchWorktree;

const WORKTREE_INCLUDE_TEMPLATE: &str =
    "# Files to copy into new worktrees, one Git ignore pattern per line.
.worktreeinclude
.env
.env.local
.env.*.local
local.properties
docker-compose.override.yml
docker-compose.override.yaml
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Local,
    Remote,
    Tag,
}

#[derive(Clone)]
struct Source {
    reference: SharedString,
    name: SharedString,
    kind: SourceKind,
}

/// A text that follows what is chosen until the user writes their own.
struct Suggested {
    editor: Entity<Editor>,
    suggestion: String,
}

impl Suggested {
    fn new(window: &mut Window, cx: &mut Context<NewWorktreeDialog>) -> Self {
        Self {
            editor: cx.new(|cx| Editor::single_line(window, cx)),
            suggestion: String::new(),
        }
    }

    fn suggest(&mut self, suggestion: String, window: &mut Window, cx: &mut App) {
        if self.editor.read(cx).text(cx) != self.suggestion || suggestion == self.suggestion {
            return;
        }
        self.suggestion = suggestion;
        let text = self.suggestion.clone();
        self.editor
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
    }

    fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx).trim().to_string()
    }
}

/// What "Create" would do.
pub(crate) struct Creation {
    pub(crate) path: PathBuf,
    source: String,
    new_branch: Option<String>,
    setup_script: Option<PathBuf>,
}

pub(crate) struct NewWorktreeDialog {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    repository: Entity<Repository>,
    sources: Vec<Source>,
    source: Option<SharedString>,
    remotes: Vec<SharedString>,
    worktrees: Vec<Worktree>,
    /// `None` until the user chooses.
    pub(crate) creates_branch: Option<bool>,
    branch: Suggested,
    name: Suggested,
    location: Suggested,
    setup_editor: Entity<Editor>,
    has_include_file: bool,
    copies_local_files: bool,
    runs_setup: bool,
    is_busy: bool,
    skip_setup: Option<oneshot::Sender<()>>,
    error: Option<SharedString>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl NewWorktreeDialog {
    /// `source` is the full name of a branch or tag; without one the current branch is taken.
    pub(crate) fn show(
        workspace: &mut Workspace,
        repository: Entity<Repository>,
        source: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let weak_workspace = workspace.weak_handle();
        let project = workspace.project().clone();
        workspace.toggle_modal(window, cx, |window, cx| {
            let branch = Suggested::new(window, cx);
            let name = Suggested::new(window, cx);
            let location = Suggested::new(window, cx);
            let setup_editor = cx.new(|cx| Editor::single_line(window, cx));
            let subscriptions = [
                &branch.editor,
                &name.editor,
                &location.editor,
                &setup_editor,
            ]
            .map(|editor| {
                cx.subscribe_in(editor, window, |this: &mut Self, _, event, window, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.error = None;
                        this.suggest(window, cx);
                    }
                })
            })
            .into_iter()
            .collect();
            let mut this = Self {
                workspace: weak_workspace,
                project,
                repository,
                sources: Vec::new(),
                source,
                remotes: Vec::new(),
                worktrees: Vec::new(),
                creates_branch: None,
                branch,
                name,
                location,
                setup_editor,
                has_include_file: false,
                copies_local_files: true,
                runs_setup: false,
                is_busy: false,
                skip_setup: None,
                error: None,
                focus_handle: cx.focus_handle(),
                _subscriptions: subscriptions,
            };
            this.load(window, cx);
            this
        });
    }

    #[cfg(all(test, unix))]
    pub(crate) fn has_failed(&self) -> bool {
        self.error.is_some() && !self.is_busy
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tags, worktrees, remotes) = self.repository.update(cx, |repository, _| {
            (
                repository.tags(),
                repository.worktrees(),
                repository.get_remotes(None, false),
            )
        });
        let fs = self.project.read(cx).fs().clone();
        let include_file = self
            .repository
            .read(cx)
            .work_directory_abs_path
            .join(WORKTREE_INCLUDE);
        cx.spawn_in(window, async move |this, cx| {
            let loaded: Result<_> =
                async { Ok((tags.await??, worktrees.await??, remotes.await??)) }.await;
            let has_include_file = fs.is_file(&include_file).await;
            this.update_in(cx, |this, window, cx| {
                this.has_include_file = has_include_file;
                match loaded {
                    Ok((tags, worktrees, remotes)) => {
                        this.remotes = remotes.into_iter().map(|remote| remote.name).collect();
                        this.worktrees = worktrees;
                        this.set_sources(tags, cx);
                    }
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                this.suggest(window, cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn set_sources(&mut self, tags: Vec<String>, cx: &App) {
        let repository = self.repository.read(cx);
        let mut branches: Vec<_> = repository
            .branch_list
            .iter()
            .filter(|branch| !branch.ref_name.ends_with("/HEAD"))
            .map(|branch| Source {
                reference: branch.ref_name.clone(),
                name: branch.name().to_string().into(),
                kind: if branch.is_remote() {
                    SourceKind::Remote
                } else {
                    SourceKind::Local
                },
            })
            .collect();
        branches.sort_by_key(|source| (source.kind == SourceKind::Remote, source.name.clone()));
        branches.extend(tags.into_iter().map(|tag| Source {
            reference: format!("refs/tags/{tag}").into(),
            name: tag.into(),
            kind: SourceKind::Tag,
        }));
        if self.source.is_none() {
            self.source = repository
                .branch
                .as_ref()
                .map(|branch| branch.ref_name.clone())
                .or_else(|| branches.first().map(|source| source.reference.clone()));
        }
        self.sources = branches;
    }

    fn chosen(&self) -> Option<&Source> {
        let reference = self.source.as_ref()?;
        self.sources
            .iter()
            .find(|source| &source.reference == reference)
    }

    /// The worktree that has the chosen branch checked out.
    fn occupant(&self) -> Option<&Worktree> {
        let source = self
            .chosen()
            .filter(|source| source.kind == SourceKind::Local)?;
        self.worktrees
            .iter()
            .find(|worktree| worktree.ref_name.as_ref() == Some(&source.reference))
    }

    fn makes_branch(&self) -> bool {
        self.creates_branch
            .unwrap_or_else(|| self.occupant().is_some())
    }

    /// The name of the chosen branch or tag, without that of its remote.
    fn short_name(&self) -> String {
        let Some(source) = self.chosen() else {
            return String::new();
        };
        if source.kind == SourceKind::Remote
            && let Some((_, branch)) = split_remote_branch(
                &source.name,
                self.remotes.iter().map(|remote| remote.as_ref()),
            )
        {
            return branch.to_string();
        }
        source.name.to_string()
    }

    fn main_directory(&self, cx: &App) -> PathBuf {
        self.worktrees
            .iter()
            .find(|worktree| worktree.is_main)
            .map_or_else(
                || {
                    self.repository
                        .read(cx)
                        .work_directory_abs_path
                        .to_path_buf()
                },
                |worktree| worktree.path.clone(),
            )
    }

    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let short_name = self.short_name();
        let branch = if self.occupant().is_some() {
            format!("{short_name}-wt")
        } else {
            short_name.clone()
        };
        self.branch.suggest(branch, window, cx);

        let main_directory = self.main_directory(cx);
        let leaf = if self.makes_branch() {
            self.branch.text(cx)
        } else {
            short_name
        };
        let leaf = leaf.rsplit('/').next().unwrap_or_default().to_string();
        if let Some(directory_name) = main_directory.file_name()
            && !leaf.is_empty()
        {
            let name = format!("{}-{leaf}", directory_name.to_string_lossy());
            self.name.suggest(name, window, cx);
        }

        let inside: Vec<_> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .chain([main_directory.clone()])
            .collect();
        let location = default_location(&main_directory, &inside);
        self.location
            .suggest(location.to_string_lossy().into_owned(), window, cx);
        cx.notify();
    }

    pub(crate) fn set_source(
        &mut self,
        reference: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.source = Some(reference);
        self.creates_branch = None;
        self.error = None;
        // A branch name that was typed belonged to the other source.
        self.branch.suggestion = self.branch.editor.read(cx).text(cx);
        self.suggest(window, cx);
    }

    /// Why nothing can be created, if nothing can.
    pub(crate) fn creation(&self, cx: &App) -> Result<Creation, String> {
        let source = self.chosen().ok_or("Choose what to check out")?;
        let makes_branch = self.makes_branch();
        if let Some(worktree) = self.occupant()
            && !makes_branch
        {
            return Err(format!(
                "Branch '{}' is already checked out in a worktree at:\n{}",
                source.name,
                worktree.path.display()
            ));
        }
        let new_branch = if makes_branch {
            Some(self.branch.text(cx))
        } else {
            (source.kind == SourceKind::Remote).then(|| self.short_name())
        };
        if let Some(branch) = &new_branch {
            if branch.is_empty() {
                return Err("Branch name must not be empty".into());
            }
            let branches = self.sources.iter().filter_map(|source| match source.kind {
                SourceKind::Local => Some((source.name.as_ref(), false)),
                SourceKind::Remote => Some((source.name.as_ref(), true)),
                SourceKind::Tag => None,
            });
            if let Some(error) = branch_name_error(branch, branches) {
                return Err(error);
            }
        }
        let name = self.name.text(cx);
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err("Enter a valid worktree name".into());
        }
        let location = PathBuf::from(self.location.text(cx));
        if !location.is_absolute() {
            return Err("Enter an absolute location".into());
        }
        let setup_script = if self.runs_setup {
            let script = PathBuf::from(self.setup_editor.read(cx).text(cx).trim());
            if !script.is_absolute() {
                return Err("Choose an absolute path to a setup script".into());
            }
            Some(script)
        } else {
            None
        };
        // Git takes a local branch by its short name; the full one would detach.
        let source = if new_branch.is_none() && source.kind == SourceKind::Local {
            source.name.to_string()
        } else {
            source.reference.to_string()
        };
        Ok(Creation {
            path: location.join(name),
            source,
            new_branch,
            setup_script,
        })
    }

    pub(crate) fn create(&mut self, opens: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let Ok(creation) = self.creation(cx) else {
            return;
        };
        self.is_busy = true;
        self.error = None;
        let (skip, skipped) = oneshot::channel();
        self.skip_setup = creation.setup_script.is_some().then_some(skip);
        cx.notify();

        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        let fs = self.project.read(cx).fs().clone();
        let copies_local_files = self.has_include_file && self.copies_local_files;
        // The task is not kept by the dialog, so that nothing stops half-way.
        cx.spawn_in(window, async move |this, cx| {
            let added: Result<LocalChangesOutcome> = async {
                if let Some(script) = &creation.setup_script {
                    anyhow::ensure!(fs.is_file(script).await, "Choose an existing setup script");
                }
                let request = LocalChangesRequest::AddWorktree {
                    path: creation.path.clone(),
                    source: creation.source,
                    new_branch: creation.new_branch,
                    copies_local_files,
                };
                repository
                    .update(cx, |repository, _| repository.local_changes(request))
                    .await?
            }
            .await;
            let outcome = match added {
                Ok(outcome) => outcome,
                Err(error) => {
                    let shown = this.update(cx, |this, cx| {
                        this.is_busy = false;
                        this.skip_setup = None;
                        this.error = Some(format!("{error:#}").into());
                        cx.notify();
                    });
                    if shown.is_err() {
                        report_failure(&workspace, "worktree add", error, cx);
                    }
                    return;
                }
            };
            let mut warnings = Vec::new();
            if let LocalChangesOutcome::CopyFailed(message) = outcome {
                warnings.push(format!(
                    "Some worktree configuration could not be copied\n{message}"
                ));
            }
            if let Some(script) = creation.setup_script
                && let Err(error) = run_setup(&script, &creation.path, skipped).await
            {
                warnings.push(format!("Worktree setup script failed\n{error:#}"));
            }
            this.update(cx, |this, cx| {
                this.is_busy = false;
                cx.emit(DismissEvent);
            })
            .log_err();
            finish(&workspace, creation.path, warnings, opens, cx);
        })
        .detach();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy {
            cx.emit(DismissEvent);
        }
    }

    fn browse(
        &mut self,
        editor: Entity<Editor>,
        directories: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = chosen.await??.and_then(|paths| paths.into_iter().next()) else {
                return anyhow::Ok(());
            };
            editor.update_in(cx, |editor, window, cx| {
                editor.set_text(path.to_string_lossy().into_owned(), window, cx)
            })?;
            Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Opens `.worktreeinclude`, which is written first if there is none.
    fn edit_include_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .repository
            .read(cx)
            .work_directory_abs_path
            .join(WORKTREE_INCLUDE);
        let fs = self.project.read(cx).fs().clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let opened: Result<()> = async {
                if !fs.is_file(&path).await {
                    fs.create_file(&path, Default::default()).await?;
                    fs.atomic_write(path.clone(), WORKTREE_INCLUDE_TEMPLATE.into())
                        .await?;
                }
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        workspace.open_abs_path(path, OpenOptions::default(), window, cx)
                    })?
                    .await
                    .context("Could not open .worktreeinclude")?;
                Ok(())
            }
            .await;
            match opened {
                Ok(()) => this.update(cx, |_, cx| cx.emit(DismissEvent)),
                Err(error) => this.update(cx, |this, cx| {
                    this.error = Some(format!("{error:#}").into());
                    cx.notify();
                }),
            }
        })
        .detach_and_log_err(cx);
    }

    fn render_source(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let label = self.chosen().map_or_else(
            || "Select branch or tag".into(),
            |source| source.name.clone(),
        );
        let sources = self.sources.clone();
        let this = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            let mut previous = None;
            for source in sources {
                if previous.is_some_and(|previous| previous != source.kind) {
                    menu = menu.separator();
                }
                previous = Some(source.kind);
                let this = this.clone();
                let reference = source.reference.clone();
                menu = menu.entry(source.name, None, move |window, cx| {
                    this.update(cx, |this, cx| {
                        this.set_source(reference.clone(), window, cx)
                    })
                    .log_err();
                });
            }
            menu
        });
        DropdownMenu::new("worktree-source", label, menu)
            .disabled(self.is_busy)
            .into_any_element()
    }
}

/// Next to the repository, or higher up while that is still inside the project.
fn default_location(main_directory: &Path, inside: &[PathBuf]) -> PathBuf {
    let next_to = main_directory.parent().unwrap_or(main_directory);
    next_to
        .ancestors()
        .find(|directory| !inside.iter().any(|root| directory.starts_with(root)))
        .unwrap_or(next_to)
        .to_path_buf()
}

/// Runs the script in the new worktree until it ends or the user skips it.
async fn run_setup(script: &Path, directory: &Path, skipped: oneshot::Receiver<()>) -> Result<()> {
    let mut command = util::command::new_command(script);
    command.current_dir(directory).kill_on_drop(true);
    let mut output = std::pin::pin!(command.output().fuse());
    let mut skipped = skipped.fuse();
    select_biased! {
        output = output => {
            let output = output?;
            anyhow::ensure!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(())
        }
        skip = skipped => match skip {
            Ok(()) => anyhow::bail!("It was skipped"),
            // The dialog is gone, which only happens with the window.
            Err(_) => anyhow::bail!("It was stopped"),
        },
    }
}

fn finish(
    workspace: &WeakEntity<Workspace>,
    path: PathBuf,
    warnings: Vec<String>,
    opens: bool,
    cx: &mut AsyncWindowContext,
) {
    workspace
        .update_in(cx, |workspace, window, cx| {
            if warnings.is_empty() {
                let message = format!("Created worktree at {}", path.display());
                show_message(workspace, message, cx);
            } else {
                show_problem(workspace, warnings.join("\n\n"), cx);
            }
            if opens {
                let display_name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                git_ui_core::worktree_service::handle_switch_worktree(
                    workspace,
                    &SwitchWorktree { path, display_name },
                    window,
                    None,
                    cx,
                );
            }
        })
        .log_err();
}

impl EventEmitter<DismissEvent> for NewWorktreeDialog {}

impl ModalView for NewWorktreeDialog {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(!self.is_busy)
    }
}

impl Focusable for NewWorktreeDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NewWorktreeDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let creation = self.creation(cx);
        let can_create = creation.is_ok() && !self.is_busy;
        let makes_branch = self.makes_branch();
        let error = self.error.clone().or_else(|| {
            creation
                .as_ref()
                .err()
                .filter(|_| !self.sources.is_empty())
                .map(|error| error.clone().into())
        });
        let target = creation
            .ok()
            .map(|creation| format!("Worktree location: {}", creation.path.display()));
        let status = self.is_busy.then(|| {
            if self.skip_setup.is_some() {
                "Creating worktree and running setup…"
            } else {
                "Creating worktree…"
            }
        });
        let source = self.render_source(window, cx);
        dialog_frame("New Worktree", false, cx)
            .track_focus(&self.focus_handle)
            .key_context("NewWorktreeDialog menu")
            .on_action(cx.listener(Self::cancel))
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.create(true, window, cx)),
            )
            .child(
                ui::dialog_body()
                    .child(Label::new("Check out:"))
                    .child(source)
                    .child(
                        Checkbox::new("create-branch", makes_branch.into())
                            .label("Create a new branch")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, state: &ToggleState, window, cx| {
                                this.creates_branch = Some(*state == ToggleState::Selected);
                                this.error = None;
                                this.suggest(window, cx);
                            })),
                    )
                    .when(makes_branch, |body| {
                        body.child(text_field(&self.branch.editor, cx))
                    })
                    .child(Label::new("Name:"))
                    .child(text_field(&self.name.editor, cx))
                    .child(Label::new("Location:"))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(text_field(&self.location.editor, cx))
                            .child(
                                IconButton::new("browse-location", IconName::FolderOpen)
                                    .disabled(self.is_busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let editor = this.location.editor.clone();
                                        this.browse(editor, true, window, cx)
                                    })),
                            ),
                    )
                    .children(target.map(|target| Label::new(target).color(Color::Muted)))
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_between()
                            .child(
                                Checkbox::new(
                                    "copy-local-files",
                                    (self.has_include_file && self.copies_local_files).into(),
                                )
                                .label("Copy local files listed in .worktreeinclude")
                                .disabled(self.is_busy || !self.has_include_file)
                                .on_click(cx.listener(
                                    |this, state: &ToggleState, _, cx| {
                                        this.copies_local_files = *state == ToggleState::Selected;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                ui::DialogButton::new(
                                    "edit-include-file",
                                    if self.has_include_file {
                                        "Edit .worktreeinclude…"
                                    } else {
                                        "Create .worktreeinclude…"
                                    },
                                )
                                .disabled(self.is_busy)
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.edit_include_file(window, cx),
                                )),
                            ),
                    )
                    .child(
                        Checkbox::new("run-setup", self.runs_setup.into())
                            .label("Run setup script")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.runs_setup = *state == ToggleState::Selected;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .when(self.runs_setup, |body| {
                        body.child(Label::new("Setup script:")).child(
                            h_flex()
                                .gap_1()
                                .child(text_field(&self.setup_editor, cx))
                                .child(
                                    IconButton::new("browse-setup", IconName::FolderOpen)
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let editor = this.setup_editor.clone();
                                            this.browse(editor, false, window, cx)
                                        })),
                                ),
                        )
                    })
                    .children(status.map(|status| Label::new(status).color(Color::Muted)))
                    .children(error.map(|error| Label::new(error).color(Color::Error))),
            )
            .child(
                ui::dialog_footer()
                    .child(if self.skip_setup.is_some() {
                        ui::DialogButton::new("skip-setup", "Skip Setup").on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(skip) = this.skip_setup.take()
                                    && skip.send(()).is_err()
                                {
                                    log::warn!("the setup script has ended already");
                                }
                                cx.notify();
                            },
                        ))
                    } else {
                        ui::DialogButton::new("cancel", "Cancel")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel(&menu::Cancel, window, cx)
                            }))
                    })
                    .child(
                        ui::DialogButton::new("create", "Create")
                            .disabled(!can_create)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.create(false, window, cx)),
                            ),
                    )
                    .child(confirm_button(
                        "create-and-open",
                        "Create and Open",
                        can_create,
                        cx.listener(|this, _, window, cx| this.create(true, window, cx)),
                    )),
            )
    }
}
