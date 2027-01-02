//! The Push dialog: the outgoing commits and their files, where they go, and what happens
//! with a push that the remote rejects.

use crate::{
    git_panel::{GitPanel, RemoteOperationKind},
    remote_output::RemoteAction,
    shelf_tree::DiffPreviewer,
    shelf_ui::{
        dialog_frame, has_conflicts, report_git_failure, show_message, show_problem, text_field,
    },
};
use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use editor::{Editor, EditorEvent};
use git::{
    push::{
        FileChange, Outgoing, OutgoingCommit, PushPreview, PushQuery, PushRejection, PushRequest,
        PushTags, PushedFile, PushedRef, parse_pushed_refs, target_problem, update_arguments,
    },
    repository::{Remote, RemoteCommandOutput, RepoPath},
};
use gpui::{
    AnyElement, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window,
    uniform_list,
};
use project::git_store::Repository;
use std::{cmp::Reverse, collections::BTreeMap, ops::Range, sync::Arc, time::Duration};
use ui::{ButtonLike, Checkbox, ContextMenu, PopoverMenu, SplitButton, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

const MAX_PUSH_ATTEMPTS: usize = 3;
/// A setting for the protected branches does not exist yet; these are its default.
const PROTECTED_BRANCHES: [&str; 2] = ["master", "main"];
const MAX_SUGGESTIONS: usize = 8;
const MAX_RECENT_TARGETS: usize = 5;

const UPDATE_METHOD_KEY: &str = "push_dialog:update_method";
const GROUPING_KEY: &str = "push_dialog:group_by_directory";
const TAGS_KEY: &str = "push_dialog:tags";
const SILENCED_KEY: &str = "push_dialog:silenced_force_targets";
const RECENT_KEY: &str = "push_dialog:recent_targets";

/// What the dialog is opened for.
#[derive(Default)]
pub(crate) struct PushTarget {
    /// The only repository that is offered.
    pub repository: Option<Entity<Repository>>,
    /// The only repository that is checked at first, of all that are offered.
    pub selected: Option<Entity<Repository>>,
    pub branch: Option<String>,
    pub revision: Option<String>,
    /// Start as a force push.
    pub force: bool,
}

/// Opens the Push dialog. Remote projects cannot read what it shows, so they push at once.
pub(crate) fn open(
    workspace: &mut Workspace,
    target: PushTarget,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel::<GitPanel>(cx) else {
        return;
    };
    if !workspace.project().read(cx).is_local() {
        panel.update(cx, |panel, cx| {
            panel.push(target.force, false, window, cx);
        });
        return;
    }
    if workspace.active_modal::<PushDialog>(cx).is_some() {
        return;
    }
    let git_store = workspace.project().read(cx).git_store().clone();
    let active = target
        .selected
        .clone()
        .or_else(|| git_store.read(cx).active_repository());
    let mut repositories = match &target.repository {
        Some(repository) => vec![repository.clone()],
        None if target.branch.is_some() || target.revision.is_some() => {
            active.clone().into_iter().collect()
        }
        None => git_store
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect(),
    };
    repositories.sort_by_key(|repository| repository.read(cx).work_directory_abs_path.clone());
    if repositories.is_empty() {
        show_problem(workspace, "Push failed: No Git repository", cx);
        return;
    }
    if panel.read(cx).has_pending_remote_operation() {
        show_problem(workspace, "Another remote operation is in progress", cx);
        return;
    }
    if let [repository] = repositories.as_slice() {
        let repository = repository.read(cx);
        let reason = if target.branch.is_some() || repository.branch.is_some() {
            None
        } else if repository.operation.is_some() {
            Some("Finish or abort the rebase first")
        } else if repository.head_commit.is_none() {
            Some("The branch has no commits yet")
        } else {
            None
        };
        if let Some(reason) = reason {
            show_problem(workspace, format!("Push failed: {reason}"), cx);
            return;
        }
    }
    let project_key = workspace
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_string_lossy().into_owned())
        .unwrap_or_default();
    let project = workspace.project().clone();
    let weak_workspace = workspace.weak_handle();
    workspace.toggle_modal(window, cx, move |window, cx| {
        let previewer = cx.new(|_| DiffPreviewer::new(project, weak_workspace.clone()));
        PushDialog::new(
            weak_workspace,
            repositories,
            active,
            target,
            project_key,
            previewer,
            window,
            cx,
        )
    });
}

fn load_stored<T: serde::de::DeserializeOwned + Default>(key: &str, cx: &App) -> T {
    KeyValueStore::global(cx)
        .read_kvp(key)
        .log_err()
        .flatten()
        .and_then(|stored| serde_json::from_str(&stored).log_err())
        .unwrap_or_default()
}

fn store<T: serde::Serialize>(key: String, value: &T, cx: &App) {
    let Some(serialized) = serde_json::to_string(value).log_err() else {
        return;
    };
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move { store.write_kvp(key, serialized).await })
        .detach_and_log_err(cx);
}

fn is_protected(branch: &str) -> bool {
    PROTECTED_BRANCHES.contains(&branch)
}

/// The branches of `remote` that fit what was typed: recently pushed ones first, then the
/// names that start with it, then those that contain it.
pub(crate) fn suggest_targets(
    remote_branches: &[String],
    remote: &str,
    typed: &str,
    recent: &[(String, String)],
) -> Vec<(String, bool)> {
    let prefix = format!("{remote}/");
    let typed = typed.trim();
    let typed = typed.strip_prefix(&prefix).unwrap_or(typed).to_lowercase();
    let mut suggestions: Vec<(String, bool)> = Vec::new();
    for (recent_remote, name) in recent {
        if recent_remote == remote && name.to_lowercase().contains(&typed) {
            suggestions.push((name.clone(), true));
        }
    }
    let mut matches = remote_branches
        .iter()
        .filter_map(|branch| branch.strip_prefix(&prefix))
        .filter(|name| !suggestions.iter().any(|(seen, _)| seen == name))
        .filter_map(|name| {
            let position = name.to_lowercase().find(&typed)?;
            Some((position > 0, name.to_string()))
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(is_inside, _)| *is_inside);
    suggestions.extend(matches.into_iter().map(|(_, name)| (name, false)));
    suggestions.truncate(MAX_SUGGESTIONS);
    suggestions
}

/// What the notice says after a successful push.
pub(crate) fn describe_push(stderr: &str, remote: &str, commit_count: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut tags = Vec::new();
    for pushed in parse_pushed_refs(stderr) {
        match pushed {
            PushedRef::Updated(name) if commit_count == 1 => {
                lines.push(format!("Pushed 1 commit to {remote}/{name}"))
            }
            PushedRef::Updated(name) if commit_count > 1 => {
                lines.push(format!("Pushed {commit_count} commits to {remote}/{name}"))
            }
            PushedRef::Updated(name) => lines.push(format!("Pushed to {remote}/{name}")),
            PushedRef::Created(name) => lines.push(format!("Pushed to new branch {remote}/{name}")),
            PushedRef::Forced(name) => lines.push(format!("Force pushed to {remote}/{name}")),
            PushedRef::Deleted(name) => lines.push(format!("Deleted remote ref {remote}/{name}")),
            PushedRef::Tag(name) => tags.push(name),
        }
    }
    match tags.as_slice() {
        [] => {}
        [tag] => lines.push(format!("Pushed tag {tag} to {remote}")),
        _ => lines.push(format!("Pushed {} tags to {remote}", tags.len())),
    }
    if lines.is_empty() {
        lines.push("Everything is up to date".to_string());
    }
    lines
}

enum Loading {
    Pending,
    Failed(SharedString),
    Done(PushPreview),
}

struct RepositoryPush {
    repository: Entity<Repository>,
    name: SharedString,
    preview: Loading,
    remote: Option<String>,
    target_editor: Entity<Editor>,
    /// The text that the dialog itself put into the target field.
    proposed_target: String,
    outgoing: Option<Arc<Outgoing>>,
    outgoing_error: Option<SharedString>,
    /// The remote and target whose commits are shown or being read.
    requested: Option<(String, String)>,
    /// Whether the checkbox still follows what there is to push.
    settles_checked: bool,
    load: Task<()>,
    checked: bool,
    _subscription: Subscription,
}

impl RepositoryPush {
    fn preview(&self) -> Option<&PushPreview> {
        match &self.preview {
            Loading::Done(preview) => Some(preview),
            _ => None,
        }
    }

    fn target(&self, cx: &App) -> String {
        let text = self.target_editor.read(cx).text(cx);
        let text = text.trim();
        if let Some(branch) = text.strip_prefix("refs/heads/") {
            return branch.to_string();
        }
        self.remote
            .as_ref()
            .and_then(|remote| text.strip_prefix(&format!("{remote}/")))
            .unwrap_or(text)
            .to_string()
    }

    fn target_problem(&self, cx: &App) -> Option<&'static str> {
        self.remote
            .as_ref()
            .and_then(|_| target_problem(&self.target(cx)))
    }

    fn creates_branch(&self, cx: &App) -> bool {
        let target = self.target(cx);
        self.remote
            .as_ref()
            .zip(self.preview())
            .is_some_and(|(remote, preview)| {
                !target.starts_with("refs/") && !preview.has_remote_branch(remote, &target)
            })
    }

    fn is_retargeted(&self, cx: &App) -> bool {
        self.preview().is_some_and(|preview| {
            preview.upstream.as_ref().is_none_or(|(remote, branch)| {
                Some(remote) != self.remote.as_ref() || *branch != self.target(cx)
            })
        })
    }

    fn commits(&self) -> &[OutgoingCommit] {
        self.outgoing
            .as_deref()
            .map_or(&[], |outgoing| outgoing.commits.as_slice())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Repository(usize),
    Commit(usize, usize),
}

enum FileRow {
    Directory(SharedString),
    File(usize),
}

pub(crate) struct PushDialog {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    repositories: Vec<RepositoryPush>,
    project_key: String,
    requested_branch: Option<String>,
    revision: Option<String>,
    selection: Option<Row>,
    commit_scroll: UniformListScrollHandle,
    files: Vec<PushedFile>,
    files_of: (usize, Vec<String>),
    files_error: Option<SharedString>,
    files_load: Task<()>,
    selected_file: Option<usize>,
    groups_by_directory: bool,
    previewer: Entity<DiffPreviewer>,
    has_preview: bool,
    pushes_tags: bool,
    tags: PushTags,
    runs_hooks: bool,
    sets_upstream: Option<bool>,
    forces: bool,
    /// The protected question before a force push is shown instead of the commits.
    asks_to_force: Option<Vec<String>>,
    silences_target: bool,
    suggestion: Option<(usize, Option<usize>)>,
    recent_targets: Vec<(String, String)>,
}

impl PushDialog {
    #[allow(clippy::too_many_arguments)]
    fn new(
        workspace: WeakEntity<Workspace>,
        repositories: Vec<Entity<Repository>>,
        active: Option<Entity<Repository>>,
        target: PushTarget,
        project_key: String,
        previewer: Entity<DiffPreviewer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tags = load_stored::<BTreeMap<String, String>>(TAGS_KEY, cx)
            .remove(&project_key)
            .and_then(|mode| match mode.as_str() {
                "all" => Some(PushTags::All),
                "current" => Some(PushTags::CurrentBranch),
                _ => None,
            });
        let groups_by_directory = load_stored::<Option<bool>>(GROUPING_KEY, cx).unwrap_or(true);
        let selected = target.selected.clone();
        let recent_targets = load_stored::<BTreeMap<String, Vec<(String, String)>>>(RECENT_KEY, cx)
            .remove(&project_key)
            .unwrap_or_default();
        let repositories = repositories
            .into_iter()
            .enumerate()
            .map(|(index, repository)| {
                let target_editor = cx.new(|cx| Editor::single_line(window, cx));
                let subscription = cx.subscribe_in(
                    &target_editor,
                    window,
                    move |this: &mut Self, _, event: &EditorEvent, window, cx| {
                        this.target_changed(index, event, window, cx)
                    },
                );
                let name = repository.read(cx).display_name();
                let is_active = active.as_ref() == Some(&repository);
                RepositoryPush {
                    repository,
                    name,
                    preview: Loading::Pending,
                    remote: None,
                    target_editor,
                    proposed_target: String::new(),
                    outgoing: None,
                    outgoing_error: None,
                    requested: None,
                    settles_checked: false,
                    load: Task::ready(()),
                    checked: is_active,
                    _subscription: subscription,
                }
            })
            .collect::<Vec<_>>();
        let mut this = Self {
            workspace,
            focus_handle: cx.focus_handle(),
            repositories,
            project_key,
            requested_branch: target.branch,
            revision: target.revision,
            selection: None,
            commit_scroll: UniformListScrollHandle::new(),
            files: Vec::new(),
            files_of: (0, Vec::new()),
            files_error: None,
            files_load: Task::ready(()),
            selected_file: None,
            groups_by_directory,
            previewer,
            has_preview: false,
            pushes_tags: tags.is_some(),
            tags: tags.unwrap_or(PushTags::All),
            runs_hooks: true,
            sets_upstream: None,
            forces: target.force,
            asks_to_force: None,
            silences_target: false,
            suggestion: None,
            recent_targets,
        };
        for index in 0..this.repositories.len() {
            this.load_preview(index, selected.clone(), window, cx);
        }
        this
    }

    #[cfg(test)]
    pub(crate) fn is_loaded(&self) -> bool {
        self.repositories.iter().all(|entry| match entry.preview() {
            Some(preview) => {
                preview.tip.is_none() || entry.outgoing.is_some() || entry.outgoing_error.is_some()
            }
            None => matches!(entry.preview, Loading::Failed(_)),
        })
    }

    /// The title, and for each offered repository whether it is checked and its commits.
    #[cfg(test)]
    pub(crate) fn summary(&self, cx: &App) -> (String, Vec<(bool, Vec<String>)>) {
        let repositories = self
            .repositories
            .iter()
            .map(|entry| {
                let subjects = entry.commits().iter().map(|commit| commit.subject.clone());
                (entry.checked, subjects.collect())
            })
            .collect();
        (self.title(cx), repositories)
    }

    #[cfg(test)]
    pub(crate) fn file_paths(&self) -> Vec<String> {
        self.files.iter().map(|file| file.path.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn select_commit(
        &mut self,
        commit: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_row(Some(Row::Commit(0, commit)), window, cx);
    }

    #[cfg(test)]
    pub(crate) fn set_target(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_suggestion(0, name.to_string(), window, cx);
    }

    #[cfg(test)]
    pub(crate) fn can_force_push(&self, cx: &App) -> bool {
        self.can_force(cx)
    }

    fn is_multiple(&self) -> bool {
        self.repositories.len() > 1
    }

    fn load_preview(
        &mut self,
        index: usize,
        selected: Option<Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = PushQuery {
            branch: self.requested_branch.clone(),
            revision: self.revision.clone(),
        };
        let Some(entry) = self.repositories.get_mut(index) else {
            return;
        };
        let preview = entry
            .repository
            .update(cx, |repository, _| repository.push_preview(query));
        entry.load = cx.spawn_in(window, async move |this, cx| {
            let preview = preview.await;
            let preview = preview
                .map_err(anyhow::Error::from)
                .and_then(|preview| preview);
            this.update_in(cx, |this, window, cx| {
                this.preview_loaded(index, preview, selected, window, cx)
            })
            .log_err();
        });
    }

    fn preview_loaded(
        &mut self,
        index: usize,
        preview: Result<PushPreview>,
        selected: Option<Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_multiple = self.is_multiple();
        let Some(entry) = self.repositories.get_mut(index) else {
            return;
        };
        match preview {
            Ok(preview) => {
                entry.remote = preview.default_remote.clone();
                if let Some(selected) = selected {
                    entry.checked = entry.repository == selected;
                } else if is_multiple && preview.upstream.is_some() {
                    entry.checked = false;
                    entry.settles_checked = true;
                }
                entry.checked &= preview.tip.is_some();
                entry.preview = Loading::Done(preview);
                self.propose_target(index, window, cx);
                self.load_outgoing(index, window, cx);
            }
            Err(error) => {
                entry.checked = false;
                entry.preview = Loading::Failed(format!("{error:#}").into());
            }
        }
        cx.notify();
    }

    fn propose_target(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.repositories.get_mut(index) else {
            return;
        };
        let proposed = entry
            .preview()
            .zip(entry.remote.as_ref())
            .map(|(preview, remote)| preview.default_target(remote))
            .unwrap_or_default();
        entry.proposed_target = proposed.clone();
        entry
            .target_editor
            .update(cx, |editor, cx| editor.set_text(proposed, window, cx));
    }

    fn target_changed(
        &mut self,
        index: usize,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            EditorEvent::BufferEdited => {
                let Some(entry) = self.repositories.get(index) else {
                    return;
                };
                let text = entry.target_editor.read(cx).text(cx);
                if text != entry.proposed_target
                    && entry.target_editor.focus_handle(cx).is_focused(window)
                {
                    self.suggestion = Some((index, None));
                }
                self.load_outgoing(index, window, cx);
                cx.notify();
            }
            EditorEvent::Blurred => {
                self.suggestion = None;
                cx.notify();
            }
            _ => {}
        }
    }

    fn load_outgoing(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.repositories.get_mut(index) else {
            return;
        };
        let Some((tip, remote)) = entry
            .preview()
            .and_then(|preview| preview.tip.clone())
            .zip(Some(entry.remote.clone().unwrap_or_default()))
        else {
            return;
        };
        let target = entry.target(cx);
        let requested = Some((remote.clone(), target.clone()));
        if entry.requested == requested {
            return;
        }
        let is_first = entry.requested.is_none();
        entry.requested = requested;
        entry.outgoing = None;
        entry.outgoing_error = None;
        let repository = entry.repository.clone();
        entry.load = cx.spawn_in(window, async move |this, cx| {
            if !is_first {
                // Typing a branch name must not start a command for each letter.
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
            }
            let outgoing = repository.update(cx, |repository, _| {
                repository.push_outgoing(tip, remote, target)
            });
            let outgoing = outgoing.await;
            this.update_in(cx, |this, window, cx| {
                let Some(entry) = this.repositories.get_mut(index) else {
                    return;
                };
                match outgoing
                    .map_err(anyhow::Error::from)
                    .and_then(|outgoing| outgoing)
                {
                    Ok(outgoing) => {
                        let has_something = !outgoing.commits.is_empty();
                        let is_retargeted = entry.is_retargeted(cx);
                        if std::mem::take(&mut entry.settles_checked) {
                            entry.checked = has_something || is_retargeted;
                        }
                        entry.outgoing = Some(Arc::new(outgoing));
                    }
                    Err(error) => entry.outgoing_error = Some(format!("{error:#}").into()),
                }
                this.load_files(window, cx);
                cx.notify();
            })
            .log_err();
        });
    }

    /// The repository and the commits whose files are shown.
    fn shown_commits(&self) -> (usize, Vec<String>) {
        let (index, commit) = match self.selection {
            Some(Row::Repository(index)) => (index, None),
            Some(Row::Commit(index, commit)) => (index, Some(commit)),
            None if !self.is_multiple() => (0, None),
            None => return (0, Vec::new()),
        };
        let commits = self
            .repositories
            .get(index)
            .map_or(&[][..], |entry| entry.commits());
        let shown = match commit {
            Some(commit) => commits.get(commit).into_iter().collect::<Vec<_>>(),
            None => commits.iter().collect(),
        };
        (
            index,
            shown.into_iter().map(|commit| commit.sha.clone()).collect(),
        )
    }

    fn load_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_commits();
        if shown == self.files_of {
            return;
        }
        self.files_of = shown.clone();
        self.files.clear();
        self.files_error = None;
        self.selected_file = None;
        self.has_preview = false;
        self.previewer
            .update(cx, |previewer, cx| previewer.clear(cx));
        let (index, commits) = shown;
        let Some(entry) = self.repositories.get(index) else {
            return;
        };
        if commits.is_empty() {
            return;
        }
        let files = entry
            .repository
            .update(cx, |repository, _| repository.push_changed_files(commits));
        self.files_load = cx.spawn_in(window, async move |this, cx| {
            let files = files.await;
            this.update(cx, |this, cx| {
                match files.map_err(anyhow::Error::from).and_then(|files| files) {
                    Ok(files) => this.files = files,
                    Err(error) => this.files_error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
            .log_err();
        });
    }

    fn select_row(&mut self, row: Option<Row>, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = row;
        self.load_files(window, cx);
        cx.notify();
    }

    fn show_file(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(index).cloned() else {
            return;
        };
        let Some(entry) = self.repositories.get(self.files_of.0) else {
            return;
        };
        let Some(path) = RepoPath::new(&file.path).log_err() else {
            return;
        };
        let repository = entry.repository.clone();
        let mut load = |revision: String, exists: bool| {
            exists.then(|| {
                merge_editor::git_ops::load_revision_text(&repository, revision, path.clone(), cx)
            })
        };
        let old = load(
            format!("{}^", file.oldest_commit),
            file.change != FileChange::Added,
        );
        let new = load(
            file.newest_commit.clone(),
            file.change != FileChange::Deleted,
        );
        let texts = cx.background_spawn(async move {
            let old = match old {
                Some(old) => old.await?,
                None => None,
            };
            let new = match new {
                Some(new) => new.await?,
                None => None,
            };
            anyhow::Ok(Some((old.unwrap_or_default(), new.unwrap_or_default())))
        });
        self.previewer.update(cx, |previewer, cx| {
            previewer.show(
                file.path.into(),
                ("Before".into(), "After".into()),
                texts,
                window,
                cx,
            )
        });
        self.selected_file = Some(index);
        self.has_preview = true;
        cx.notify();
    }

    /// The repositories that a press of the button pushes.
    fn picked(&self) -> Vec<&RepositoryPush> {
        self.repositories
            .iter()
            .filter(|entry| !self.is_multiple() || entry.checked)
            .collect()
    }

    fn can_push(&self, cx: &App) -> bool {
        let picked = self.picked();
        !picked.is_empty()
            && picked.iter().all(|entry| {
                entry.remote.is_some()
                    && entry.preview().is_some_and(|preview| preview.tip.is_some())
                    && entry.target_problem(cx).is_none()
                    // A force push waits for the commits that it would replace.
                    && (!self.forces
                        || entry.outgoing.is_some()
                        || is_protected(&entry.target(cx)))
            })
    }

    /// A force push needs to know what it replaces, and never goes to a protected branch.
    fn can_force(&self, cx: &App) -> bool {
        self.can_push(cx)
            && self.picked().iter().all(|entry| {
                let target = entry.target(cx);
                entry.outgoing.is_some() && !target.starts_with("refs/")
            })
            && self
                .picked()
                .iter()
                .any(|entry| !is_protected(&entry.target(cx)))
    }

    fn plan(&self, forces: bool, cx: &App) -> Vec<PlannedPush> {
        let is_multiple = self.is_multiple();
        self.picked()
            .into_iter()
            .filter_map(|entry| {
                let preview = entry.preview()?;
                let remote = entry.remote.clone()?;
                let tip = preview.tip.clone()?;
                let target = entry.target(cx);
                let outgoing = entry.outgoing.as_deref();
                let lease = (forces && !is_protected(&target))
                    .then(|| {
                        outgoing.map(|outgoing| outgoing.remote_tip.clone().unwrap_or_default())
                    })
                    .flatten();
                let sends_branch = preview.branch.is_some()
                    && self.revision.is_none()
                    && !target.starts_with("refs/");
                let is_untracked = preview
                    .upstream
                    .as_ref()
                    .is_none_or(|(remote, branch)| !preview.has_remote_branch(remote, branch));
                let set_upstream = sends_branch
                    && self
                        .sets_upstream
                        .filter(|_| !is_multiple)
                        .unwrap_or(is_untracked);
                // A forced push sends exactly the commit that was reviewed, unless Git needs
                // the branch itself to set its upstream.
                let source = match &preview.branch {
                    Some(branch)
                        if self.revision.is_none() && (lease.is_none() || set_upstream) =>
                    {
                        format!("refs/heads/{branch}")
                    }
                    _ => tip,
                };
                Some(PlannedPush {
                    repository: entry.repository.clone(),
                    name: entry.name.clone(),
                    branch: preview.branch.clone().filter(|_| self.revision.is_none()),
                    upstream: preview.upstream.clone(),
                    commit_count: outgoing.map_or(0, |outgoing| outgoing.commits.len()),
                    request: PushRequest {
                        source,
                        remote,
                        target,
                        lease,
                        set_upstream,
                        tags: self.pushes_tags.then_some(self.tags),
                        skip_hooks: preview.has_pre_push_hook && !self.runs_hooks,
                    },
                })
            })
            .collect()
    }

    pub(crate) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((index, Some(active))) = self.suggestion
            && let Some((name, _)) = self.suggestions(index, cx).get(active).cloned()
        {
            self.choose_suggestion(index, name, window, cx);
            return;
        }
        self.push(window, cx);
    }

    fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let forces = self.forces && self.can_force(cx);
        if !self.can_push(cx) {
            return;
        }
        if forces && self.asks_to_force.is_none() {
            let silenced = load_stored::<Vec<(String, String, String)>>(SILENCED_KEY, cx);
            let mut targets = self
                .plan(true, cx)
                .into_iter()
                .filter(|push| push.request.lease.is_some())
                .filter(|push| {
                    !silenced.contains(&(
                        self.project_key.clone(),
                        push.request.remote.clone(),
                        push.request.target.clone(),
                    ))
                })
                .map(|push| format!("{}/{}", push.request.remote, push.request.target))
                .collect::<Vec<_>>();
            targets.sort();
            targets.dedup();
            if !targets.is_empty() {
                self.asks_to_force = Some(targets);
                self.focus_handle.focus(window, cx);
                cx.notify();
                return;
            }
        }
        let planned = self.plan(forces, cx);
        self.remember(&planned, cx);
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| run_pushes(workspace, planned, cx).await)
            .detach();
        cx.emit(DismissEvent);
    }

    fn remember(&self, planned: &[PlannedPush], cx: &App) {
        let mut tags = load_stored::<BTreeMap<String, String>>(TAGS_KEY, cx);
        match self.pushes_tags.then_some(self.tags) {
            Some(PushTags::All) => tags.insert(self.project_key.clone(), "all".into()),
            Some(PushTags::CurrentBranch) => {
                tags.insert(self.project_key.clone(), "current".into())
            }
            None => tags.remove(&self.project_key),
        };
        store(TAGS_KEY.into(), &tags, cx);

        if self.silences_target && self.asks_to_force.is_some() {
            let mut silenced = load_stored::<Vec<(String, String, String)>>(SILENCED_KEY, cx);
            silenced.extend(
                planned
                    .iter()
                    .filter(|push| push.request.lease.is_some())
                    .map(|push| {
                        (
                            self.project_key.clone(),
                            push.request.remote.clone(),
                            push.request.target.clone(),
                        )
                    }),
            );
            store(SILENCED_KEY.into(), &silenced, cx);
        }

        let mut recent = load_stored::<BTreeMap<String, Vec<(String, String)>>>(RECENT_KEY, cx);
        let targets = recent.entry(self.project_key.clone()).or_default();
        for push in planned {
            let target = (push.request.remote.clone(), push.request.target.clone());
            targets.retain(|other| *other != target);
            targets.insert(0, target);
        }
        targets.truncate(MAX_RECENT_TARGETS);
        store(RECENT_KEY.into(), &recent, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.suggestion.take().is_some() {
            cx.notify();
        } else if self.asks_to_force.take().is_some() {
            self.focus_handle.focus(window, cx);
            cx.notify();
        } else {
            cx.emit(DismissEvent);
        }
    }

    fn suggestions(&self, index: usize, cx: &App) -> Vec<(String, bool)> {
        let Some(entry) = self.repositories.get(index) else {
            return Vec::new();
        };
        let Some((preview, remote)) = entry.preview().zip(entry.remote.as_ref()) else {
            return Vec::new();
        };
        let text = entry.target_editor.read(cx).text(cx);
        // The proposed name was not typed, so it does not narrow the list.
        let typed = if text == entry.proposed_target {
            ""
        } else {
            &text
        };
        suggest_targets(
            &preview.remote_branches,
            remote,
            typed,
            &self.recent_targets,
        )
    }

    fn choose_suggestion(
        &mut self,
        index: usize,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.repositories.get(index) {
            entry
                .target_editor
                .update(cx, |editor, cx| editor.set_text(name, window, cx));
        }
        self.suggestion = None;
        cx.notify();
    }

    fn focused_target(&self, window: &Window, cx: &App) -> Option<usize> {
        self.repositories
            .iter()
            .position(|entry| entry.target_editor.focus_handle(cx).is_focused(window))
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (index, entry) in self.repositories.iter().enumerate() {
            if self.is_multiple() {
                rows.push(Row::Repository(index));
            }
            rows.extend((0..entry.commits().len()).map(|commit| Row::Commit(index, commit)));
        }
        rows
    }

    /// The arrows move in the suggestions of a focused target field, or else in the commits.
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.focused_target(window, cx) {
            let count = self.suggestions(index, cx).len();
            if count == 0 {
                return;
            }
            let active = match self.suggestion {
                Some((_, Some(active))) if forward => (active + 1) % count,
                Some((_, Some(active))) => (active + count - 1) % count,
                _ if forward => 0,
                _ => count - 1,
            };
            self.suggestion = Some((index, Some(active)));
            cx.notify();
            return;
        }
        let rows = self.rows();
        let current = self
            .selection
            .and_then(|selection| rows.iter().position(|row| *row == selection));
        let next = match current {
            Some(current) if forward => (current + 1).min(rows.len().saturating_sub(1)),
            Some(current) => current.saturating_sub(1),
            None => 0,
        };
        if let Some(row) = rows.get(next).copied() {
            self.commit_scroll
                .scroll_to_item(next, gpui::ScrollStrategy::Nearest);
            self.select_row(Some(row), window, cx);
        }
    }

    fn cycle_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut handles = vec![self.focus_handle.clone()];
        handles.extend(
            self.repositories
                .iter()
                .filter(|entry| entry.remote.is_some())
                .map(|entry| entry.target_editor.focus_handle(cx)),
        );
        let current = handles
            .iter()
            .position(|handle| handle.is_focused(window))
            .unwrap_or(0);
        let next = if forward {
            current + 1
        } else {
            current + handles.len() - 1
        } % handles.len();
        if let Some(handle) = handles.get(next) {
            handle.focus(window, cx);
        }
    }

    fn toggle_checked(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.repositories.get_mut(index)
            && entry.preview().is_some_and(|preview| preview.tip.is_some())
        {
            entry.settles_checked = false;
            entry.checked = !entry.checked;
            cx.notify();
        }
    }

    fn set_remote(
        &mut self,
        index: usize,
        remote: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.repositories.get_mut(index) {
            entry.remote = Some(remote);
            self.propose_target(index, window, cx);
            self.load_outgoing(index, window, cx);
            cx.notify();
        }
    }

    fn render_remote_picker(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.repositories.get(index) else {
            return gpui::Empty.into_any_element();
        };
        let remotes = entry
            .preview()
            .map(|preview| preview.remotes.clone())
            .unwrap_or_default();
        let Some(current) = entry.remote.clone() else {
            let label = match &entry.preview {
                Loading::Pending => "…",
                _ => "No remote",
            };
            return Label::new(label)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element();
        };
        let this = cx.weak_entity();
        PopoverMenu::new(("push-remote", index))
            .trigger(
                Button::new(("push-remote-button", index), current)
                    .size(ButtonSize::Compact)
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                let remotes = remotes.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for remote in remotes {
                        let this = this.clone();
                        menu = menu.entry(remote.clone(), None, move |window, cx| {
                            this.update(cx, |this, cx| {
                                this.set_remote(index, remote.clone(), window, cx)
                            })
                            .log_err();
                        });
                    }
                    menu
                }))
            })
            .into_any_element()
    }

    /// `branch → remote / target`, with the checkbox and name of a repository if there are
    /// several.
    fn render_target_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.repositories.get(index) else {
            return gpui::Empty.into_any_element();
        };
        let source = match entry.preview() {
            Some(preview) => match (&preview.branch, &preview.tip) {
                _ if self.revision.is_some() => {
                    let tip = preview.tip.as_deref().unwrap_or_default();
                    let short = tip.get(..8).unwrap_or(tip);
                    match &preview.branch {
                        Some(branch) => format!("{branch} up to {short}"),
                        None => short.to_string(),
                    }
                }
                (Some(branch), Some(_)) => branch.clone(),
                (None, Some(tip)) => tip.get(..8).unwrap_or(tip).to_string(),
                (_, None) => "No commit to push".to_string(),
            },
            None => String::new(),
        };
        let problem = entry.target_problem(cx);
        let creates_branch = entry.creates_branch(cx);
        let is_selected = self.selection == Some(Row::Repository(index));
        h_flex()
            .id(("push-repository", index))
            .w_full()
            .h(spec_rems(30.))
            .px_1()
            .gap_1p5()
            .when(is_selected, |row| {
                row.bg(cx.theme().colors().element_selected)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_row(Some(Row::Repository(index)), window, cx)
            }))
            .when(self.is_multiple(), |row| {
                row.child(
                    Checkbox::new(("push-checked", index), entry.checked.into()).on_click(
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_checked(index, cx)
                        }),
                    ),
                )
                .child(Label::new(entry.name.clone()).truncate())
            })
            .child(
                Label::new(source)
                    .color(if self.is_multiple() {
                        Color::Muted
                    } else {
                        Color::Default
                    })
                    .truncate(),
            )
            .child(Label::new("→").color(Color::Muted))
            .child(self.render_remote_picker(index, cx))
            .when(entry.remote.is_some(), |row| {
                row.child(Label::new("/").color(Color::Muted)).child(
                    div()
                        .flex_1()
                        .min_w(spec_rems(120.))
                        .flex()
                        .when(problem.is_some(), |field| {
                            field.border_1().border_color(cx.theme().status().error)
                        })
                        .child(text_field(&entry.target_editor, cx)),
                )
            })
            .when(creates_branch, |row| {
                row.child(
                    Label::new("New")
                        .size(LabelSize::Small)
                        .color(Color::Accent),
                )
            })
            .into_any_element()
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rows = self.rows();
        range
            .filter_map(|position| {
                let row = *rows.get(position)?;
                Some(match row {
                    Row::Repository(index) => self.render_target_row(index, cx),
                    Row::Commit(index, commit_index) => {
                        let commit = self.repositories.get(index)?.commits().get(commit_index)?;
                        let tooltip = format!(
                            "{} · {} · {}\n{}",
                            commit.short_sha, commit.author, commit.date, commit.message
                        );
                        h_flex()
                            .id(("push-commit", position))
                            .w_full()
                            .h(spec_rems(if self.is_multiple() { 30. } else { 22. }))
                            .pl(spec_rems(if self.is_multiple() { 28. } else { 8. }))
                            .pr_2()
                            .when(self.selection == Some(row), |element| {
                                element.bg(cx.theme().colors().element_selected)
                            })
                            .child(Label::new(commit.subject.clone()).truncate())
                            .tooltip(Tooltip::text(tooltip))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_handle.focus(window, cx);
                                this.select_row(Some(row), window, cx)
                            }))
                            .into_any_element()
                    }
                })
            })
            .collect()
    }

    fn file_rows(&self) -> Vec<FileRow> {
        if !self.groups_by_directory {
            return (0..self.files.len()).map(FileRow::File).collect();
        }
        let mut directories = BTreeMap::<&str, Vec<usize>>::new();
        for (index, file) in self.files.iter().enumerate() {
            let directory = file
                .path
                .rsplit_once('/')
                .map_or("", |(directory, _)| directory);
            directories.entry(directory).or_default().push(index);
        }
        let mut rows = Vec::new();
        for (directory, files) in directories {
            if !directory.is_empty() {
                rows.push(FileRow::Directory(directory.to_string().into()));
            }
            rows.extend(files.into_iter().map(FileRow::File));
        }
        rows
    }

    fn render_files(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rows = self.file_rows();
        range
            .filter_map(|position| {
                Some(match rows.get(position)? {
                    FileRow::Directory(directory) => h_flex()
                        .w_full()
                        .h(spec_rems(22.))
                        .px_2()
                        .child(
                            Label::new(directory.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                        .into_any_element(),
                    FileRow::File(index) => {
                        let index = *index;
                        let file = self.files.get(index)?;
                        let color = match file.change {
                            FileChange::Added => Color::Created,
                            FileChange::Modified => Color::Modified,
                            FileChange::Deleted => Color::Deleted,
                        };
                        let (directory, name) =
                            file.path.rsplit_once('/').unwrap_or(("", &file.path));
                        h_flex()
                            .id(("push-file", position))
                            .w_full()
                            .h(spec_rems(22.))
                            .pl(spec_rems(if self.groups_by_directory { 20. } else { 8. }))
                            .pr_2()
                            .gap_2()
                            .when(self.selected_file == Some(index), |element| {
                                element.bg(cx.theme().colors().element_selected)
                            })
                            .child(Label::new(name.to_string()).color(color))
                            .when(!self.groups_by_directory, |element| {
                                element.child(
                                    Label::new(directory.to_string())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.show_file(index, window, cx)
                            }))
                            .into_any_element()
                    }
                })
            })
            .collect()
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (index, commits) = &self.files_of;
        let summary = match (self.files.len(), commits.len()) {
            (_, 0) => String::new(),
            (1, 1) => "1 file".to_string(),
            (files, 1) => format!("{files} files"),
            (1, commits) => format!("1 file in {commits} commits"),
            (files, commits) => format!("{files} files in {commits} commits"),
        };
        let commit = match self.selection {
            Some(Row::Commit(_, commit)) => self
                .repositories
                .get(*index)
                .and_then(|entry| entry.commits().get(commit)),
            _ => None,
        };
        let row_count = self.file_rows().len();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .w_full()
                    .h(spec_rems(28.))
                    .px_2()
                    .gap_2()
                    .child(
                        Label::new(summary)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .when(commit.is_some() && !self.is_multiple(), |header| {
                        header.child(
                            Button::new("push-show-all", "Show All Commits")
                                .size(ButtonSize::Compact)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select_row(None, window, cx)
                                })),
                        )
                    })
                    .child(
                        IconButton::new("push-group-by-directory", IconName::Folder)
                            .icon_size(IconSize::Small)
                            .toggle_state(self.groups_by_directory)
                            .tooltip(Tooltip::text("Group by Directory"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.groups_by_directory = !this.groups_by_directory;
                                store(GROUPING_KEY.into(), &this.groups_by_directory, cx);
                                cx.notify();
                            })),
                    ),
            )
            .children(
                self.files_error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                uniform_list(
                    "push-files",
                    row_count,
                    cx.processor(|this, range, _, cx| this.render_files(range, cx)),
                )
                .flex_1()
                .min_h_0(),
            )
            .children(commit.map(|commit| {
                v_flex()
                    .id("push-commit-details")
                    .h(spec_rems(110.))
                    .flex_none()
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .p_2()
                    .gap_1()
                    .child(Label::new(commit.message.clone()).size(LabelSize::Small))
                    .child(
                        Label::new(format!(
                            "{} · {} · {}",
                            commit.short_sha, commit.author, commit.date
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    )
            }))
    }

    fn render_commits(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_loading = self.repositories.iter().any(|entry| {
            matches!(entry.preview, Loading::Pending)
                || (entry.preview().is_some_and(|preview| preview.tip.is_some())
                    && entry.outgoing.is_none()
                    && entry.outgoing_error.is_none())
        });
        let errors = self.repositories.iter().filter_map(|entry| {
            let problem = match &entry.preview {
                Loading::Failed(error) => Some(error.clone()),
                _ => entry
                    .target_problem(cx)
                    .map(SharedString::from)
                    .or_else(|| entry.outgoing_error.clone()),
            }?;
            Some(if self.is_multiple() {
                format!("{}: {problem}", entry.name)
            } else {
                problem.to_string()
            })
        });
        let row_count = self.rows().len();
        let empty = (row_count == 0).then_some(if is_loading {
            "Loading…"
        } else {
            "Everything is up to date"
        });
        v_flex()
            .size_full()
            .children(
                errors.map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .children(empty.map(|text| {
                h_flex()
                    .w_full()
                    .justify_center()
                    .py_2()
                    .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
            }))
            .child(
                uniform_list(
                    "push-commits",
                    row_count,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                )
                .track_scroll(&self.commit_scroll)
                .flex_1()
                .min_h_0(),
            )
    }

    fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (index, active) = self.suggestion?;
        let suggestions = self.suggestions(index, cx);
        if suggestions.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .border_1()
                .border_color(cx.theme().colors().border)
                .rounded_sm()
                .children(suggestions.into_iter().enumerate().map(
                    |(position, (name, is_recent))| {
                        h_flex()
                            .id(("push-suggestion", position))
                            .w_full()
                            .h(spec_rems(22.))
                            .px_2()
                            .gap_2()
                            .when(active == Some(position), |row| {
                                row.bg(cx.theme().colors().element_selected)
                            })
                            .child(Label::new(name.clone()).size(LabelSize::Small))
                            .when(is_recent, |row| {
                                row.child(
                                    Label::new("Recently pushed")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            })
                            // Before the field loses the focus and the list closes.
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.prevent_default();
                                    this.choose_suggestion(index, name.clone(), window, cx)
                                }),
                            )
                    },
                )),
        )
    }

    fn render_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_hook = self.repositories.iter().any(|entry| {
            entry
                .preview()
                .is_some_and(|preview| preview.has_pre_push_hook)
        });
        let upstream_choice = self
            .repositories
            .first()
            .filter(|_| !self.is_multiple() && self.revision.is_none())
            .and_then(|entry| {
                let preview = entry.preview()?;
                let remote = entry.remote.as_ref()?;
                preview.branch.as_ref()?;
                let is_untracked = preview
                    .upstream
                    .as_ref()
                    .is_none_or(|(_, branch)| !preview.has_remote_branch(remote, branch));
                Some(self.sets_upstream.unwrap_or(is_untracked))
            });
        let this = cx.weak_entity();
        let tags_label = match self.tags {
            PushTags::All => "All",
            PushTags::CurrentBranch => "Current Branch",
        };
        let remembered = load_stored::<Option<String>>(UPDATE_METHOD_KEY, cx);
        h_flex()
            .gap_3()
            .flex_wrap()
            .children(upstream_choice.map(|sets_upstream| {
                Checkbox::new("push-set-upstream", sets_upstream.into())
                    .label("Set upstream")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.sets_upstream = Some(*state == ToggleState::Selected);
                        cx.notify();
                    }))
            }))
            .when(has_hook, |options| {
                options.child(
                    Checkbox::new("push-run-hooks", self.runs_hooks.into())
                        .label("Run Git hooks")
                        .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                            this.runs_hooks = *state == ToggleState::Selected;
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Checkbox::new("push-tags", self.pushes_tags.into())
                            .label("Push tags:")
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.pushes_tags = *state == ToggleState::Selected;
                                cx.notify();
                            })),
                    )
                    .child(
                        PopoverMenu::new("push-tags-mode")
                            .trigger(
                                Button::new("push-tags-mode-button", tags_label)
                                    .size(ButtonSize::Compact)
                                    .disabled(!self.pushes_tags)
                                    .end_icon(
                                        Icon::new(IconName::ChevronDown).size(IconSize::XSmall),
                                    ),
                            )
                            .menu(move |window, cx| {
                                let this = this.clone();
                                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                                    for (label, mode) in [
                                        ("All", PushTags::All),
                                        ("Current Branch", PushTags::CurrentBranch),
                                    ] {
                                        let this = this.clone();
                                        menu = menu.entry(label, None, move |_, cx| {
                                            this.update(cx, |this, cx| {
                                                this.tags = mode;
                                                cx.notify();
                                            })
                                            .log_err();
                                        });
                                    }
                                    menu
                                }))
                            }),
                    ),
            )
            .children(remembered.map(|method| {
                Checkbox::new("push-silent-update", ToggleState::Selected)
                    .label(format!("Update silently if rejected ({method})"))
                    .on_click(cx.listener(|_, _, _, cx| {
                        store(UPDATE_METHOD_KEY.into(), &None::<String>, cx);
                        cx.notify();
                    }))
            }))
    }

    fn render_push_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_push = self.can_push(cx);
        let can_force = self.can_force(cx);
        let forces = self.forces && can_force;
        let label = if forces { "Force Push" } else { "Push" };
        let this = cx.weak_entity();
        let forced_target = self.picked().first().map(|entry| entry.target(cx));
        div()
            .debug_selector(|| "push-dialog-push".into())
            .child(SplitButton::new(
                ButtonLike::new_rounded_left("push-confirm")
                    .size(ButtonSize::Medium)
                    .disabled(!can_push)
                    .child(Label::new(label).color(if can_push {
                        Color::Accent
                    } else {
                        Color::Disabled
                    }))
                    .on_click(cx.listener(|this, _, window, cx| this.push(window, cx))),
                PopoverMenu::new("push-more")
                    .trigger(
                        IconButton::new("push-more-button", IconName::ChevronDown)
                            .icon_size(IconSize::XSmall)
                            .disabled(!can_push),
                    )
                    .menu(move |window, cx| {
                        let this = this.clone();
                        let forced_target = forced_target.clone();
                        Some(ContextMenu::build(window, cx, move |menu, _, _| {
                            if can_force {
                                let label = if forces { "Push" } else { "Force Push" };
                                menu.entry(label, None, move |window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.forces = !forces;
                                        this.push(window, cx)
                                    })
                                    .log_err();
                                })
                            } else {
                                let reason = match forced_target.as_deref() {
                                    Some(target) if is_protected(target) => format!(
                                        "Force push to protected branch '{target}' is prohibited"
                                    ),
                                    _ => "Force push is not available yet".to_string(),
                                };
                                menu.header(reason)
                            }
                        }))
                    })
                    .into_any_element(),
            ))
    }

    fn render_force_question(
        &self,
        targets: &[String],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let targets = targets.join("', '");
        ui::dialog_body()
            .child(Label::new(format!(
                "You're going to force push to '{targets}'. It may overwrite commits at the \
                 remote. Are you sure you want to proceed?"
            )))
            .child(
                Checkbox::new("push-silence-target", self.silences_target.into())
                    .label("Don't warn about this target")
                    .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                        this.silences_target = *state == ToggleState::Selected;
                        cx.notify();
                    })),
            )
    }

    fn title(&self, cx: &App) -> String {
        match self.repositories.as_slice() {
            [entry] => match &entry.remote {
                Some(remote) => format!("Push Commits to {remote}/{}", entry.target(cx)),
                None => "Push".to_string(),
            },
            _ => "Push Commits".to_string(),
        }
    }
}

impl EventEmitter<DismissEvent> for PushDialog {}
impl ModalView for PushDialog {}

impl Focusable for PushDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PushDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = if self.is_multiple() { 1000. } else { 800. };
        let width = px(width).min(window.viewport_size().width - px(32.));
        let question = self.asks_to_force.clone();
        dialog_frame(self.title(cx), false, cx)
            .w(width)
            .key_context("PushDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, window, cx| this.step(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.step(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &editor::actions::Tab, window, cx| {
                this.cycle_focus(true, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &editor::actions::Backtab, window, cx| {
                    this.cycle_focus(false, window, cx)
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "space"
                    && this.focus_handle.is_focused(window)
                    && let Some(Row::Repository(index)) = this.selection
                {
                    this.toggle_checked(index, cx);
                }
            }))
            .map(|dialog| match &question {
                Some(targets) => dialog.child(self.render_force_question(targets, cx)),
                None => dialog.child(
                    ui::dialog_body()
                        .when(!self.is_multiple(), |body| {
                            body.child(self.render_target_row(0, cx))
                        })
                        .children(self.render_suggestions(cx))
                        .child(
                            h_flex()
                                .w_full()
                                .h(spec_rems(if self.has_preview { 220. } else { 320. }))
                                .items_start()
                                .border_1()
                                .border_color(cx.theme().colors().border)
                                .child(
                                    div()
                                        .w(relative(0.6))
                                        .h_full()
                                        .border_r_1()
                                        .border_color(cx.theme().colors().border)
                                        .child(self.render_commits(cx)),
                                )
                                .child(
                                    div()
                                        .w(relative(0.4))
                                        .h_full()
                                        .child(self.render_changes(cx)),
                                ),
                        )
                        .when(self.has_preview, |body| {
                            body.child(div().h(spec_rems(200.)).child(self.previewer.clone()))
                        })
                        .child(self.render_options(cx)),
                ),
            })
            .child(
                ui::dialog_footer()
                    .child(ui::DialogButton::new("cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.cancel(&menu::Cancel, window, cx)),
                    ))
                    .child(match question {
                        Some(_) => ui::DialogButton::new("force-push", "Force Push")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.push(window, cx)))
                            .into_any_element(),
                        None => self.render_push_button(cx).into_any_element(),
                    }),
            )
    }
}

#[derive(Clone)]
struct PlannedPush {
    repository: Entity<Repository>,
    name: SharedString,
    /// The branch that is pushed as a whole.
    branch: Option<String>,
    upstream: Option<(String, String)>,
    commit_count: usize,
    request: PushRequest,
}

struct FailedPush {
    push: PlannedPush,
    error: anyhow::Error,
}

impl FailedPush {
    /// The refusal of a plain push of the checked-out branch to what it pulls from, which an
    /// update of the branch can help with.
    fn recoverable(&self, cx: &AsyncWindowContext) -> Option<PushRejection> {
        let rejection = PushRejection::of(&self.error.to_string())?;
        let push = &self.push;
        let branch = push.branch.as_ref()?;
        let (remote, upstream_branch) = push.upstream.as_ref()?;
        let is_checked_out = push.repository.read_with(cx, |repository, _| {
            repository
                .branch
                .as_ref()
                .is_some_and(|current| current.name() == branch)
        });
        (push.request.lease.is_none()
            && rejection != PushRejection::StaleLease
            && *remote == push.request.remote
            && *upstream_branch == push.request.target
            && is_checked_out)
            .then_some(rejection)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    Merge,
    Rebase,
    ForcePush,
}

async fn run_command(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    kind: RemoteOperationKind,
    arguments: Vec<String>,
    cx: &mut AsyncWindowContext,
) -> Result<RemoteCommandOutput> {
    let repository = repository.clone();
    let command = format!("git {}", arguments.first().map_or("", String::as_str));
    workspace
        .update_in(cx, |workspace, window, cx| {
            let panel = workspace
                .panel::<GitPanel>(cx)
                .context("The Commit tool window is not available")?;
            anyhow::Ok(panel.update(cx, |panel, cx| {
                panel.run_remote_operation(
                    kind,
                    command,
                    async move |askpass, cx| {
                        repository
                            .update(cx, |repository, cx| {
                                repository.run_push_command(arguments, askpass, cx)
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

struct Pushed {
    lines: Vec<String>,
    output: RemoteCommandOutput,
    push: PlannedPush,
}

async fn push_one(
    workspace: &WeakEntity<Workspace>,
    push: PlannedPush,
    cx: &mut AsyncWindowContext,
) -> Result<Pushed, Box<FailedPush>> {
    let result = match push.request.arguments() {
        Ok(arguments) => {
            run_command(
                workspace,
                &push.repository,
                RemoteOperationKind::Push,
                arguments,
                cx,
            )
            .await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(output) => Ok(Pushed {
            lines: describe_push(&output.stderr, &push.request.remote, push.commit_count),
            output,
            push,
        }),
        Err(error) => Err(Box::new(FailedPush { push, error })),
    }
}

fn notify_pushed(
    workspace: &WeakEntity<Workspace>,
    pushed: &[Pushed],
    is_multiple: bool,
    cx: &mut AsyncWindowContext,
) {
    if pushed.is_empty() {
        return;
    }
    let lines = pushed
        .iter()
        .flat_map(|pushed| {
            pushed.lines.iter().map(move |line| {
                if is_multiple {
                    format!("{}: {line}", pushed.push.name)
                } else {
                    line.clone()
                }
            })
        })
        .collect::<Vec<_>>()
        .join("\n");
    workspace
        .update(cx, |workspace, cx| {
            // A server can answer with the address to open a pull request, which the notice of
            // the Commit tool window offers.
            let offers_link = matches!(pushed, [only] if {
                let output = only.output.stderr.to_lowercase();
                output.contains("pull request") || output.contains("merge request")
            });
            match (pushed.first(), workspace.panel::<GitPanel>(cx)) {
                (Some(only), Some(panel)) if offers_link => {
                    let action = RemoteAction::Push(
                        only.push.branch.clone().unwrap_or_default().into(),
                        Remote {
                            name: only.push.request.remote.clone().into(),
                        },
                    );
                    let output = only.output.clone();
                    cx.defer(move |cx| {
                        panel.update(cx, |panel, cx| panel.show_remote_output(action, output, cx))
                    });
                }
                _ => show_message(workspace, lines, cx),
            }
        })
        .log_err();
}

async fn report_failures(
    workspace: &WeakEntity<Workspace>,
    failures: Vec<FailedPush>,
    is_multiple: bool,
    cx: &mut AsyncWindowContext,
) {
    for FailedPush { push, error } in failures {
        let moved = push.request.lease.is_some()
            && PushRejection::of(&error.to_string()) == Some(PushRejection::StaleLease);
        let error = if moved {
            anyhow::anyhow!(
                "“{}/{}” changed. Fetch and review its latest commits before pushing again.\n\n\
                 {error}",
                push.request.remote,
                push.request.target
            )
        } else {
            error
        };
        let command = if is_multiple {
            format!("push ({})", push.name)
        } else {
            "push".to_string()
        };
        let had_conflicts = push
            .repository
            .read_with(cx, |repository, _| has_conflicts(repository));
        report_git_failure(
            workspace,
            &push.repository,
            had_conflicts,
            command,
            error,
            cx,
        )
        .await;
    }
}

async fn run_pushes(
    workspace: WeakEntity<Workspace>,
    mut pending: Vec<PlannedPush>,
    cx: &mut AsyncWindowContext,
) {
    telemetry::event!("Git Pushed");
    let is_multiple = pending.len() > 1;
    // A submodule must reach its remote before the repository around it publishes its pointer.
    pending.sort_by_key(|push| {
        Reverse(push.repository.read_with(cx, |repository, _| {
            repository.work_directory_abs_path.components().count()
        }))
    });
    let mut pushed = Vec::new();
    let mut method = None;
    for attempt in 1.. {
        let mut failures = Vec::new();
        for push in pending {
            match push_one(&workspace, push, cx).await {
                Ok(result) => pushed.push(result),
                Err(failure) => failures.push(*failure),
            }
        }
        if failures.is_empty() {
            break;
        }
        let rejections = failures
            .iter()
            .filter_map(|failure| failure.recoverable(cx))
            .collect::<Vec<_>>();
        if rejections.len() != failures.len() || attempt >= MAX_PUSH_ATTEMPTS {
            notify_pushed(&workspace, &pushed, is_multiple, cx);
            report_failures(&workspace, failures, is_multiple, cx).await;
            return;
        }
        let choice = match method {
            Some(method) => Some((method, Vec::new())),
            None => choose_recovery(&workspace, &failures, &rejections, cx).await,
        };
        match choice {
            None => {
                notify_pushed(&workspace, &pushed, is_multiple, cx);
                report_failures(&workspace, failures, is_multiple, cx).await;
                return;
            }
            Some((Recovery::ForcePush, tips)) => {
                let mut tips = tips.into_iter();
                for FailedPush { mut push, error } in failures {
                    // Without knowing what would be replaced nothing is forced.
                    let Some(expected) = tips.next().flatten() else {
                        let failure = FailedPush { push, error };
                        report_failures(&workspace, vec![failure], is_multiple, cx).await;
                        continue;
                    };
                    push.request.lease = Some(expected);
                    match push_one(&workspace, push, cx).await {
                        Ok(result) => pushed.push(result),
                        Err(failure) => {
                            report_failures(&workspace, vec![*failure], is_multiple, cx).await
                        }
                    }
                }
                break;
            }
            Some((recovery, _)) => {
                method = Some(recovery);
                pending = Vec::new();
                for FailedPush { push, .. } in failures {
                    if update(&workspace, &push, recovery == Recovery::Rebase, cx).await {
                        pending.push(push);
                    }
                }
            }
        }
    }
    notify_pushed(&workspace, &pushed, is_multiple, cx);
}

/// Brings the commits of the remote into the branch. Returns whether the push can be retried.
async fn update(
    workspace: &WeakEntity<Workspace>,
    push: &PlannedPush,
    rebase: bool,
    cx: &mut AsyncWindowContext,
) -> bool {
    let had_conflicts = push
        .repository
        .read_with(cx, |repository, _| has_conflicts(repository));
    // The branch may have been switched while the question was open.
    let is_checked_out = push.repository.read_with(cx, |repository, _| {
        repository
            .branch
            .as_ref()
            .is_some_and(|current| Some(current.name()) == push.branch.as_deref())
    });
    if !is_checked_out {
        let error = anyhow::anyhow!("The rejected branch is no longer checked out");
        report_git_failure(
            workspace,
            &push.repository,
            had_conflicts,
            "pull",
            error,
            cx,
        )
        .await;
        return false;
    }
    let result = match update_arguments(&push.request.remote, &push.request.target, rebase) {
        Ok(arguments) => {
            run_command(
                workspace,
                &push.repository,
                RemoteOperationKind::Pull,
                arguments,
                cx,
            )
            .await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(_) => true,
        Err(error) => {
            report_git_failure(
                workspace,
                &push.repository,
                had_conflicts,
                "pull",
                error,
                cx,
            )
            .await;
            false
        }
    }
}

/// The remembered way of updating, or else what the user picks in the Push Rejected dialog.
async fn choose_recovery(
    workspace: &WeakEntity<Workspace>,
    failures: &[FailedPush],
    rejections: &[PushRejection],
    cx: &mut AsyncWindowContext,
) -> Option<(Recovery, Vec<Option<String>>)> {
    let remembered = cx
        .update(|_, cx| load_stored::<Option<String>>(UPDATE_METHOD_KEY, cx))
        .log_err()?;
    match remembered.as_deref() {
        Some("merge") => return Some((Recovery::Merge, Vec::new())),
        Some("rebase") => return Some((Recovery::Rebase, Vec::new())),
        _ => {}
    }
    let mut has_merges = false;
    // Read before the question: a force push must not cover commits that arrive while it is open.
    let mut tips = Vec::new();
    for FailedPush { push, .. } in failures {
        let outgoing = push.repository.update(cx, |repository, _| {
            repository.push_outgoing(
                push.request.source.clone(),
                push.request.remote.clone(),
                push.request.target.clone(),
            )
        });
        let outgoing = outgoing.await.log_err().and_then(|result| result.log_err());
        if let Some(outgoing) = &outgoing {
            has_merges |= outgoing.commits.iter().any(|commit| commit.is_merge);
        }
        tips.push(outgoing.and_then(|outgoing| outgoing.remote_tip));
    }
    let mut message = match failures {
        [only] => format!(
            "Push of the current branch \"{}\" was rejected.",
            only.push.branch.as_deref().unwrap_or_default()
        ),
        _ => {
            let names = failures
                .iter()
                .map(|failure| failure.push.name.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            format!("Push was rejected in these repositories.\n{names}")
        }
    };
    let protected = failures
        .iter()
        .find(|failure| is_protected(&failure.push.request.target));
    // Without the commits of the remote nothing says what a force push would destroy.
    let offers_force = matches!(
        (failures, rejections),
        ([_], [PushRejection::NonFastForward])
    ) && protected.is_none();
    message.push_str("\n\n");
    message.push_str(if has_merges {
        "Remote changes need to be merged before pushing.\n\nIn this case merge is highly \
         recommended, because there are non-pushed merge commits. Rebasing them can lead to \
         problems."
    } else if offers_force {
        "Merge or rebase to keep the remote changes, or force push to replace them."
    } else {
        "Remote changes need to be merged before pushing."
    });
    if let Some(failure) = protected {
        message.push_str(&format!(
            "\n\nForce pushing to \"{}/{}\" is prohibited.",
            failure.push.request.remote, failure.push.request.target
        ));
    }
    let (answer, choice) = futures::channel::oneshot::channel();
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |_, cx| {
                PushRejectedDialog::new(message, has_merges, offers_force, answer, cx)
            });
        })
        .log_err()?;
    // A dismissed dialog drops the sender.
    choice.await.ok().map(|recovery| (recovery, tips))
}

pub(crate) struct PushRejectedDialog {
    message: SharedString,
    has_merges: bool,
    offers_force: bool,
    remembers: bool,
    answer: Option<futures::channel::oneshot::Sender<Recovery>>,
    focus_handle: FocusHandle,
}

impl PushRejectedDialog {
    fn new(
        message: String,
        has_merges: bool,
        offers_force: bool,
        answer: futures::channel::oneshot::Sender<Recovery>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            message: message.into(),
            has_merges,
            offers_force,
            remembers: false,
            answer: Some(answer),
            focus_handle: cx.focus_handle(),
        }
    }

    pub(crate) fn choose(&mut self, recovery: Recovery, cx: &mut Context<Self>) {
        if recovery == Recovery::ForcePush && !self.offers_force {
            return;
        }
        if self.remembers {
            let method = match recovery {
                Recovery::Merge => Some("merge"),
                Recovery::Rebase => Some("rebase"),
                Recovery::ForcePush => None,
            };
            store(UPDATE_METHOD_KEY.into(), &method, cx);
        }
        if let Some(answer) = self.answer.take()
            && answer.send(recovery).is_err()
        {
            log::warn!("The push that was rejected is no longer waiting for an answer");
        }
        cx.emit(DismissEvent);
    }

    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        recovery: Recovery,
        cx: &mut Context<Self>,
    ) -> ui::DialogButton {
        let button = ui::DialogButton::new(id, label)
            .on_click(cx.listener(move |this, _, _, cx| this.choose(recovery, cx)));
        if recovery == Recovery::Merge {
            button.primary()
        } else {
            button
        }
    }
}

impl EventEmitter<DismissEvent> for PushRejectedDialog {}
impl ModalView for PushRejectedDialog {
    fn on_before_dismiss(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> workspace::DismissDecision {
        // Dropping the sender tells the waiting push that nothing was chosen.
        self.answer.take();
        workspace::DismissDecision::Dismiss(true)
    }
}

impl Focusable for PushRejectedDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PushRejectedDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rebase_label = if self.has_merges {
            "Rebase Anyway"
        } else {
            "Rebase"
        };
        dialog_frame("Push Rejected", false, cx)
            .key_context("PushRejectedDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(
                cx.listener(|this, _: &menu::Confirm, _, cx| this.choose(Recovery::Merge, cx)),
            )
            .child(
                ui::dialog_body()
                    .children(
                        self.message
                            .split('\n')
                            .map(|line| Label::new(line.to_string())),
                    )
                    .child(
                        Checkbox::new("push-remember-update", self.remembers.into())
                            .label("Remember the update method and update silently in the future")
                            .on_click(cx.listener(|this, state: &ToggleState, _, cx| {
                                this.remembers = *state == ToggleState::Selected;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                ui::dialog_footer()
                    .child(
                        ui::DialogButton::new("cancel", "Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .when(self.offers_force, |footer| {
                        footer.child(self.button("force", "Force Push", Recovery::ForcePush, cx))
                    })
                    .child(self.button("rebase", rebase_label, Recovery::Rebase, cx))
                    .child(self.button("merge", "Merge", Recovery::Merge, cx)),
            )
    }
}
