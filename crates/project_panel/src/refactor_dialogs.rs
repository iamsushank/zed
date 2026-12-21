use std::sync::Arc;

use editor::{Editor, EditorEvent, MultiBufferOffset};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Render,
    Subscription, Window, div, prelude::*, px, rems,
};
use project::{Project, ProjectEntryId, ProjectPath, WorktreeId};
use ui::{Button, ButtonStyle, Divider, Icon, IconName, IconSize, Label, LabelSize, prelude::*};
use util::{ResultExt as _, paths::PathStyle, rel_path::RelPath};
use workspace::{ModalView, Workspace, notifications::DetachAndPromptErr};

use crate::ProjectPanel;

pub fn split_stem_extension(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(idx) if idx > 0 => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

pub fn validate_entry_name(name: &str, current: Option<&str>, siblings: &[String]) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Some("Name cannot be empty".to_string());
    }
    if trimmed == "." || trimmed == ".." {
        return Some("Invalid file name".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Some("Name cannot contain path separators".to_string());
    }
    if let Some(current) = current
        && trimmed == current
    {
        return None;
    }
    let case_insensitive = cfg!(any(target_os = "macos", target_os = "windows"));
    let conflict = siblings.iter().any(|sibling| {
        if case_insensitive {
            sibling.eq_ignore_ascii_case(trimmed)
        } else {
            sibling == trimmed
        }
    });
    if conflict {
        return Some(format!("'{trimmed}' already exists in this directory"));
    }
    None
}

pub fn resolve_target_dir(
    typed: &str,
    path_style: PathStyle,
) -> Result<Arc<RelPath>, String> {
    let trimmed = typed.trim().trim_matches(|c| c == '/' || c == '\\');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(RelPath::empty().into_arc());
    }
    RelPath::new(std::path::Path::new(trimmed), path_style)
        .map(|rel| rel.into_arc())
        .map_err(|_| "Invalid target directory".to_string())
}

pub fn validate_move_destination(
    source_path: &RelPath,
    target_dir_input: &str,
    path_style: PathStyle,
) -> Result<Arc<RelPath>, String> {
    let file_name = source_path
        .file_name()
        .ok_or_else(|| "Cannot move worktree root".to_string())?;
    let target_dir = resolve_target_dir(target_dir_input, path_style)?;
    if target_dir.as_ref() == source_path || target_dir.starts_with(source_path) {
        return Err("Cannot move a directory into itself".to_string());
    }
    let dest = if target_dir.is_empty() {
        RelPath::new(std::path::Path::new(file_name), path_style)
            .map(|rel| rel.into_arc())
            .map_err(|_| "Invalid destination path".to_string())?
    } else {
        target_dir
            .join(RelPath::new(std::path::Path::new(file_name), path_style).map_err(|_| "Invalid file name".to_string())?.as_ref())
            .into_arc()
    };
    if dest.as_ref() == source_path {
        return Err("Already in this directory".to_string());
    }
    Ok(dest)
}

pub fn unique_copy_name(name: &str, siblings: &[String], is_dir: bool) -> String {
    let case_insensitive = cfg!(any(target_os = "macos", target_os = "windows"));
    let exists = |candidate: &str| {
        siblings.iter().any(|s| {
            if case_insensitive {
                s.eq_ignore_ascii_case(candidate)
            } else {
                s == candidate
            }
        })
    };
    if !exists(name) {
        return name.to_string();
    }
    let (stem, ext) = split_stem_extension(name, is_dir);
    let first = format!("{stem} copy{ext}");
    if !exists(&first) {
        return first;
    }
    for n in 2..1000 {
        let candidate = format!("{stem} copy {n}{ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    first
}

pub enum FileRefactorKind {
    Rename {
        siblings: Vec<String>,
    },
    Move {
        initial_dir: String,
    },
    Copy {
        initial_dir: String,
        initial_name: String,
        siblings: Vec<String>,
    },
    SafeDelete,
}

pub struct FileRefactorDialogModal {
    kind: FileRefactorKind,
    entry_id: ProjectEntryId,
    worktree_id: WorktreeId,
    source_path: Arc<RelPath>,
    is_dir: bool,
    path_style: PathStyle,
    name_editor: Option<Entity<Editor>>,
    dir_editor: Option<Entity<Editor>>,
    project: Entity<Project>,
    _subscriptions: Vec<Subscription>,
    focus_handle: FocusHandle,
}

impl FileRefactorDialogModal {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: FileRefactorKind,
        entry_id: ProjectEntryId,
        worktree_id: WorktreeId,
        source_path: Arc<RelPath>,
        is_dir: bool,
        path_style: PathStyle,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let current_name = source_path.file_name().unwrap_or("").to_string();
        let mut subscriptions = Vec::new();

        let (name_editor, dir_editor) = match &kind {
            FileRefactorKind::Rename { .. } => {
                let editor = cx.new(|cx| {
                    let mut input = Editor::single_line(window, cx);
                    input.set_text(current_name.clone(), window, cx);
                    let (stem, _) = split_stem_extension(&current_name, is_dir);
                    let end = if stem.is_empty() {
                        current_name.len()
                    } else {
                        stem.len()
                    };
                    input.change_selections(Default::default(), window, cx, |s| {
                        s.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(end)]);
                    });
                    input
                });
                subscriptions.push(cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        cx.notify();
                    }
                }));
                (Some(editor), None)
            }
            FileRefactorKind::Move { initial_dir } => {
                let dir = cx.new(|cx| {
                    let mut input = Editor::single_line(window, cx);
                    input.set_text(initial_dir.clone(), window, cx);
                    input.select_all(&editor::actions::SelectAll, window, cx);
                    input
                });
                subscriptions.push(cx.subscribe(&dir, |_, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        cx.notify();
                    }
                }));
                (None, Some(dir))
            }
            FileRefactorKind::Copy {
                initial_dir,
                initial_name,
                ..
            } => {
                let name = cx.new(|cx| {
                    let mut input = Editor::single_line(window, cx);
                    input.set_text(initial_name.clone(), window, cx);
                    let (stem, _) = split_stem_extension(initial_name, is_dir);
                    let end = if stem.is_empty() {
                        initial_name.len()
                    } else {
                        stem.len()
                    };
                    input.change_selections(Default::default(), window, cx, |s| {
                        s.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(end)]);
                    });
                    input
                });
                let dir = cx.new(|cx| {
                    let mut input = Editor::single_line(window, cx);
                    input.set_text(initial_dir.clone(), window, cx);
                    input
                });
                subscriptions.push(cx.subscribe(&name, |_, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        cx.notify();
                    }
                }));
                subscriptions.push(cx.subscribe(&dir, |_, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        cx.notify();
                    }
                }));
                (Some(name), Some(dir))
            }
            FileRefactorKind::SafeDelete => (None, None),
        };

        Self {
            kind,
            entry_id,
            worktree_id,
            source_path,
            is_dir,
            path_style,
            name_editor,
            dir_editor,
            project,
            _subscriptions: subscriptions,
            focus_handle: cx.focus_handle(),
        }
    }

    fn current_name(&self) -> &str {
        self.source_path.file_name().unwrap_or("")
    }

    fn validation_error(&self, cx: &App) -> Option<String> {
        match &self.kind {
            FileRefactorKind::Rename { siblings } => {
                let name = self.name_editor.as_ref()?.read(cx).text(cx);
                validate_entry_name(&name, Some(self.current_name()), siblings)
            }
            FileRefactorKind::Move { .. } => {
                let dir = self.dir_editor.as_ref()?.read(cx).text(cx);
                validate_move_destination(&self.source_path, &dir, self.path_style).err()
            }
            FileRefactorKind::Copy { siblings, .. } => {
                let name = self.name_editor.as_ref()?.read(cx).text(cx);
                let dir = self.dir_editor.as_ref()?.read(cx).text(cx);
                let target_dir = match resolve_target_dir(&dir, self.path_style) {
                    Ok(dir) => dir,
                    Err(err) => return Some(err),
                };
                if target_dir.as_ref() == self.source_path.as_ref()
                    || target_dir.starts_with(&self.source_path)
                {
                    return Some("Cannot copy a directory into itself".to_string());
                }
                let source_parent = self
                    .source_path
                    .parent()
                    .unwrap_or_else(|| RelPath::empty());
                let sibling_slice: &[String] = if target_dir.as_ref() == source_parent {
                    siblings
                } else {
                    &[]
                };
                validate_entry_name(&name, None, sibling_slice)
            }
            FileRefactorKind::SafeDelete => None,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.validation_error(cx).is_some() {
            return;
        }
        let entry_id = self.entry_id;
        let worktree_id = self.worktree_id;
        let path_style = self.path_style;

        match &self.kind {
            FileRefactorKind::Rename { .. } => {
                let Some(editor) = &self.name_editor else {
                    return;
                };
                let new_name = editor.read(cx).text(cx).trim().to_string();
                if new_name == self.current_name() {
                    cx.emit(DismissEvent);
                    return;
                }
                let Ok(name_rel) = RelPath::new(std::path::Path::new(&new_name), path_style) else {
                    return;
                };
                let new_path = match self.source_path.parent() {
                    Some(parent) if !parent.is_empty() => parent.join(name_rel.as_ref()).into_arc(),
                    _ => name_rel.into_arc(),
                };
                let destination = ProjectPath {
                    worktree_id,
                    path: new_path,
                };
                let task = self.project.update(cx, |project, cx| {
                    project.rename_entry(entry_id, destination, cx)
                });
                cx.emit(DismissEvent);
                task.detach_and_prompt_err("Failed to rename", window, cx, |_, _, _| None);
            }
            FileRefactorKind::Move { .. } => {
                let Some(dir_editor) = &self.dir_editor else {
                    return;
                };
                let dir_text = dir_editor.read(cx).text(cx);
                let Ok(dest) = validate_move_destination(&self.source_path, &dir_text, path_style)
                else {
                    return;
                };
                let destination = ProjectPath {
                    worktree_id,
                    path: dest,
                };
                let task = self.project.update(cx, |project, cx| {
                    project.rename_entry(entry_id, destination, cx)
                });
                cx.emit(DismissEvent);
                task.detach_and_prompt_err("Failed to move", window, cx, |_, _, _| None);
            }
            FileRefactorKind::Copy { .. } => {
                let (Some(name_editor), Some(dir_editor)) = (&self.name_editor, &self.dir_editor)
                else {
                    return;
                };
                let name = name_editor.read(cx).text(cx).trim().to_string();
                let dir_text = dir_editor.read(cx).text(cx);
                let Ok(target_dir) = resolve_target_dir(&dir_text, path_style) else {
                    return;
                };
                let Ok(name_rel) = RelPath::new(std::path::Path::new(&name), path_style) else {
                    return;
                };
                let dest = if target_dir.is_empty() {
                    name_rel.into_arc()
                } else {
                    target_dir.join(name_rel.as_ref()).into_arc()
                };
                let destination = ProjectPath {
                    worktree_id,
                    path: dest,
                };
                let task = self.project.update(cx, |project, cx| {
                    project.copy_entry(entry_id, destination, cx)
                });
                cx.emit(DismissEvent);
                task.detach_and_prompt_err("Failed to copy", window, cx, |_, _, _| None);
            }
            FileRefactorKind::SafeDelete => {
                let task = self
                    .project
                    .update(cx, |project, cx| project.trash_entry(entry_id, cx));
                cx.emit(DismissEvent);
                if let Some(task) = task {
                    task.detach_and_prompt_err("Failed to delete", window, cx, |_, _, _| None);
                }
            }
        }
    }
}

impl EventEmitter<DismissEvent> for FileRefactorDialogModal {}
impl ModalView for FileRefactorDialogModal {}

impl Focusable for FileRefactorDialogModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some(editor) = &self.name_editor {
            editor.focus_handle(cx)
        } else if let Some(editor) = &self.dir_editor {
            editor.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl Render for FileRefactorDialogModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let error = self.validation_error(cx);
        let item_kind = if self.is_dir { "directory" } else { "file" };
        let current_name = self.current_name().to_string();

        let (title, icon, confirm_label, description, note) = match &self.kind {
            FileRefactorKind::Rename { .. } => (
                "Rename",
                IconName::Pencil,
                "Refactor",
                format!("Rename {item_kind} '{current_name}' and its usages to:"),
                Some("Updates references via LSP workspace/willRenameFiles when supported."),
            ),
            FileRefactorKind::Move { .. } => (
                "Move",
                IconName::ArrowRight,
                "Refactor",
                format!("Move {item_kind} '{current_name}'"),
                Some("Updates references via LSP workspace/willRenameFiles when supported."),
            ),
            FileRefactorKind::Copy { .. } => (
                "Copy",
                IconName::Copy,
                "OK",
                format!("Copy {item_kind} '{current_name}'"),
                None,
            ),
            FileRefactorKind::SafeDelete => (
                "Safe Delete",
                IconName::Trash,
                "OK",
                format!("Move {item_kind} '{current_name}' to Trash?"),
                Some("Reference usage search before delete is not yet supported."),
            ),
        };

        let can_submit = error.is_none();

        v_flex()
            .key_context("FileRefactorDialogModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(30.))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(32.))
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Icon::new(icon)
                            .size(IconSize::Small)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .child(Label::new(description).size(LabelSize::Small))
                    .when_some(self.name_editor.clone(), |this, editor| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .when(matches!(self.kind, FileRefactorKind::Copy { .. }), |this| {
                                    this.child(
                                        Label::new("New name:")
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                })
                                .child(
                                    div()
                                        .w_full()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if error.is_some() {
                                            cx.theme().status().error
                                        } else {
                                            colors.border_focused
                                        })
                                        .bg(colors.editor_background)
                                        .child(editor),
                                ),
                        )
                    })
                    .when_some(self.dir_editor.clone(), |this, editor| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    Label::new("To directory (relative to project root):")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(if error.is_some() {
                                            cx.theme().status().error
                                        } else {
                                            colors.border_focused
                                        })
                                        .bg(colors.editor_background)
                                        .child(editor),
                                ),
                        )
                    })
                    .when_some(error, |this, err| {
                        this.child(
                            div()
                                .text_size(rems(0.75))
                                .text_color(cx.theme().status().error)
                                .child(err),
                        )
                    })
                    .when_some(note, |this, note| {
                        this.child(
                            div()
                                .text_size(rems(0.75))
                                .text_color(colors.text_muted)
                                .child(note),
                        )
                    }),
            )
            .child(Divider::horizontal())
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("file-refactor-cancel", "Cancel")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(DismissEvent);
                            })),
                    )
                    .child(
                        Button::new("file-refactor-submit", confirm_label)
                            .style(ButtonStyle::Filled)
                            .disabled(!can_submit)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
    }
}

pub(crate) fn open_file_refactor_dialog(
    panel: &mut ProjectPanel,
    kind: FileRefactorKind,
    window: &mut Window,
    cx: &mut Context<ProjectPanel>,
) {
    let Some((worktree, entry)) = panel.selected_entry_handle(cx) else {
        return;
    };
    let entry_id = entry.id;
    let source_path = entry.path.clone();
    let is_dir = entry.is_dir();
    let worktree_id = worktree.read(cx).id();
    let path_style = panel.project.read(cx).path_style(cx);
    let project = panel.project.clone();
    let workspace = panel.workspace.clone();

    workspace
        .update(cx, |workspace: &mut Workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                FileRefactorDialogModal::new(
                    kind,
                    entry_id,
                    worktree_id,
                    source_path,
                    is_dir,
                    path_style,
                    project,
                    window,
                    cx,
                )
            });
        })
        .log_err();
}

pub(crate) fn sibling_names(
    panel: &ProjectPanel,
    cx: &App,
) -> Option<(Arc<RelPath>, Vec<String>)> {
    let (worktree, entry) = panel.selected_entry_handle(cx)?;
    let entry_path = entry.path.clone();
    let worktree = worktree.read(cx);
    let parent_path = entry_path.parent().unwrap_or(RelPath::empty());
    let siblings = worktree
        .child_entries(parent_path)
        .filter_map(|child| child.path.file_name().map(str::to_string))
        .collect();
    Some((entry_path, siblings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use project::{FakeFs, Fs, Project};
    use std::path::Path;

    #[test]
    fn test_split_stem_extension() {
        assert_eq!(split_stem_extension("main.rs", false), ("main", ".rs"));
        assert_eq!(split_stem_extension("archive.tar.gz", false), ("archive.tar", ".gz"));
        assert_eq!(split_stem_extension(".gitignore", false), (".gitignore", ""));
        assert_eq!(split_stem_extension("Makefile", false), ("Makefile", ""));
        assert_eq!(split_stem_extension("my.dir", true), ("my.dir", ""));
    }

    #[test]
    fn test_validate_entry_name() {
        let siblings = vec!["foo.rs".to_string(), "bar.rs".to_string()];
        assert!(validate_entry_name("", Some("foo.rs"), &siblings).is_some());
        assert!(validate_entry_name(".", Some("foo.rs"), &siblings).is_some());
        assert!(validate_entry_name("a/b.rs", Some("foo.rs"), &siblings).is_some());
        assert_eq!(validate_entry_name("foo.rs", Some("foo.rs"), &siblings), None);
        assert!(validate_entry_name("bar.rs", Some("foo.rs"), &siblings).is_some());
        assert_eq!(validate_entry_name("baz.rs", Some("foo.rs"), &siblings), None);
    }

    #[test]
    fn test_validate_move_destination() {
        let src = RelPath::new(std::path::Path::new("src/sub"), PathStyle::Unix).unwrap();
        assert!(validate_move_destination(&src, "src/sub", PathStyle::Unix).is_err());
        assert!(validate_move_destination(&src, "src/sub/child", PathStyle::Unix).is_err());
        assert!(validate_move_destination(&src, "src", PathStyle::Unix).is_err());
        let moved = validate_move_destination(&src, "other/dir", PathStyle::Unix).unwrap();
        assert_eq!(moved.as_unix_str(), "other/dir/sub");
    }

    #[test]
    fn test_unique_copy_name() {
        let siblings = vec!["foo.rs".to_string(), "foo copy.rs".to_string()];
        assert_eq!(unique_copy_name("bar.rs", &siblings, false), "bar.rs");
        assert_eq!(unique_copy_name("foo.rs", &siblings, false), "foo copy 2.rs");
    }

    #[gpui::test]
    async fn test_project_file_refactors_with_fake_fs(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/project",
            serde_json::json!({
                "src": {
                    "foo.rs": "fn foo() {}",
                },
                "dst": {},
            }),
        )
        .await;

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        let worktree_id = project.read_with(cx, |project, cx| {
            project.visible_worktrees(cx).next().unwrap().read(cx).id()
        });
        let foo_rel = RelPath::new(Path::new("src/foo.rs"), PathStyle::Unix)
            .unwrap()
            .into_arc();
        let foo_entry_id = project
            .read_with(cx, |project, cx| {
                project
                    .entry_for_path(
                        &ProjectPath {
                            worktree_id,
                            path: foo_rel.clone(),
                        },
                        cx,
                    )
                    .unwrap()
                    .id
            });

        // Copy src/foo.rs -> dst/foo_copy.rs
        let copy_dest = ProjectPath {
            worktree_id,
            path: RelPath::new(Path::new("dst/foo_copy.rs"), PathStyle::Unix)
                .unwrap()
                .into_arc(),
        };
        let copied = project
            .update(cx, |project, cx| project.copy_entry(foo_entry_id, copy_dest, cx))
            .await
            .expect("copy_entry failed")
            .expect("expected copied entry");
        assert_eq!(copied.path.as_unix_str(), "dst/foo_copy.rs");

        // Move (rename_entry) src/foo.rs -> dst/bar.rs
        let move_dest = ProjectPath {
            worktree_id,
            path: RelPath::new(Path::new("dst/bar.rs"), PathStyle::Unix)
                .unwrap()
                .into_arc(),
        };
        project
            .update(cx, |project, cx| {
                project.rename_entry(foo_entry_id, move_dest, cx)
            })
            .await
            .expect("rename_entry failed");
        assert!(fs.is_file(Path::new("/project/dst/bar.rs")).await);
        assert!(!fs.is_file(Path::new("/project/src/foo.rs")).await);
    }
}
