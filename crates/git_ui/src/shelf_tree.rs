//! The parts that the Shelf tab and the dialogs for shelving have in common.

use anyhow::{Context as _, Result};
use collections::{BTreeMap, BTreeSet, HashSet};
use file_icons::FileIcons;
use git_ui_core::file_diff_view::{FileDiffView, build_buffer_diff};
use gpui::{
    AnyElement, App, AppContext as _, AsyncWindowContext, ClickEvent, Context, Entity,
    EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render, ScrollStrategy,
    SharedString, Task, UniformListScrollHandle, WeakEntity, Window, uniform_list,
};
use language::{Buffer, Capability};
use project::Project;
use shelf::ChangeKind;
use std::{ops::Range, path::Path};
use ui::{Checkbox, Disclosure, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

const INDENT: f32 = 14.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeFile {
    pub path: SharedString,
    pub kind: ChangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TreeRow {
    Folder {
        /// The full path, which is empty for the root.
        path: SharedString,
        label: SharedString,
        depth: usize,
        files: Vec<usize>,
    },
    File {
        index: usize,
        depth: usize,
    },
}

#[derive(Default)]
struct Folder<'a> {
    folders: BTreeMap<&'a str, Folder<'a>>,
    files: Vec<usize>,
}

impl<'a> Folder<'a> {
    fn insert(&mut self, path: &'a str, index: usize) {
        match path.split_once('/') {
            Some((folder, rest)) => self.folders.entry(folder).or_default().insert(rest, index),
            None => self.files.push(index),
        }
    }

    fn all_files(&self) -> Vec<usize> {
        self.folders
            .values()
            .flat_map(Folder::all_files)
            .chain(self.files.iter().copied())
            .collect()
    }

    fn add_rows(
        &self,
        parent: &str,
        depth: usize,
        is_collapsed: &dyn Fn(&str) -> bool,
        rows: &mut Vec<TreeRow>,
    ) {
        for (name, mut folder) in &self.folders {
            let mut label = name.to_string();
            while folder.files.is_empty()
                && folder.folders.len() == 1
                && let Some((name, only)) = folder.folders.first_key_value()
            {
                label = format!("{label}/{name}");
                folder = only;
            }
            let path = if parent.is_empty() {
                label.clone()
            } else {
                format!("{parent}/{label}")
            };
            rows.push(TreeRow::Folder {
                path: path.clone().into(),
                label: label.into(),
                depth,
                files: folder.all_files(),
            });
            if !is_collapsed(&path) {
                folder.add_rows(&path, depth + 1, is_collapsed, rows);
            }
        }
        rows.extend(self.files.iter().map(|index| TreeRow::File {
            index: *index,
            depth,
        }));
    }
}

/// The visible rows of files that are sorted by path.
pub(crate) fn tree_rows(
    files: &[TreeFile],
    is_grouped: bool,
    depth: usize,
    is_collapsed: impl Fn(&str) -> bool,
) -> Vec<TreeRow> {
    if !is_grouped {
        return (0..files.len())
            .map(|index| TreeRow::File { index, depth })
            .collect();
    }
    let mut root = Folder::default();
    for (index, file) in files.iter().enumerate() {
        root.insert(&file.path, index);
    }
    let mut rows = Vec::new();
    root.add_rows("", depth, &is_collapsed, &mut rows);
    rows
}

pub(crate) fn kind_color(kind: ChangeKind) -> Color {
    match kind {
        ChangeKind::Added => Color::Created,
        ChangeKind::Modified => Color::Modified,
        ChangeKind::Deleted => Color::Deleted,
    }
}

pub(crate) fn count_of_files(count: usize) -> String {
    if count == 1 {
        "1 file".into()
    } else {
        format!("{count} files")
    }
}

pub(crate) fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

pub(crate) fn indent(depth: usize) -> Pixels {
    px(INDENT * depth as f32 + 6.)
}

/// The icon and the name of a file, and its folder unless the rows are in a tree.
pub(crate) fn file_label(file: &TreeFile, has_folder: bool, cx: &App) -> AnyElement {
    let (folder, name) = split_path(&file.path);
    h_flex()
        .min_w_0()
        .gap_1p5()
        .children(FileIcons::get_icon(Path::new(name), cx).map(|icon| {
            Icon::from_path(icon)
                .size(IconSize::Small)
                .color(Color::Muted)
        }))
        .child(
            Label::new(name.to_string())
                .size(LabelSize::Small)
                .color(kind_color(file.kind))
                .when(file.kind == ChangeKind::Deleted, |label| {
                    label.strikethrough()
                })
                .single_line(),
        )
        .when(has_folder && !folder.is_empty(), |row| {
            row.child(
                Label::new(folder.to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate(),
            )
        })
        .into_any_element()
}

pub(crate) enum FileChecklistEvent {
    CheckedChanged,
    ShowDiff(usize),
}

/// A tree of files with check boxes.
pub(crate) struct FileChecklist {
    root_label: SharedString,
    files: Vec<TreeFile>,
    has_kinds: bool,
    checked: BTreeSet<usize>,
    collapsed: HashSet<SharedString>,
    rows: Vec<TreeRow>,
    selected: usize,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
}

impl EventEmitter<FileChecklistEvent> for FileChecklist {}

impl Focusable for FileChecklist {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FileChecklist {
    /// `has_kinds` writes behind every file whether it was added, modified or deleted.
    pub fn new(
        root_label: SharedString,
        files: Vec<TreeFile>,
        checked: BTreeSet<usize>,
        has_kinds: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            root_label,
            files,
            has_kinds,
            checked,
            collapsed: HashSet::default(),
            rows: Vec::new(),
            selected: 0,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
        };
        this.update_rows();
        this
    }

    pub fn files(&self) -> &[TreeFile] {
        &self.files
    }

    pub fn checked_files(&self) -> impl Iterator<Item = &TreeFile> {
        self.checked
            .iter()
            .filter_map(|index| self.files.get(*index))
    }

    pub fn checked_paths(&self) -> Vec<SharedString> {
        self.checked_files().map(|file| file.path.clone()).collect()
    }

    fn update_rows(&mut self) {
        let mut rows = vec![TreeRow::Folder {
            path: SharedString::default(),
            label: self.root_label.clone(),
            depth: 0,
            files: (0..self.files.len()).collect(),
        }];
        if !self.collapsed.contains("") {
            rows.extend(tree_rows(&self.files, true, 1, |path| {
                self.collapsed.contains(path)
            }));
        }
        self.rows = rows;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    fn row_files(row: &TreeRow) -> Vec<usize> {
        match row {
            TreeRow::Folder { files, .. } => files.clone(),
            TreeRow::File { index, .. } => vec![*index],
        }
    }

    fn row_state(&self, row: &TreeRow) -> ToggleState {
        let files = Self::row_files(row);
        let checked = files
            .iter()
            .filter(|index| self.checked.contains(index))
            .count();
        if checked == 0 {
            ToggleState::Unselected
        } else if checked == files.len() {
            ToggleState::Selected
        } else {
            ToggleState::Indeterminate
        }
    }

    pub fn toggle_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(row) else {
            return;
        };
        let is_checked = self.row_state(row) == ToggleState::Selected;
        for index in Self::row_files(row) {
            if is_checked {
                self.checked.remove(&index);
            } else {
                self.checked.insert(index);
            }
        }
        cx.emit(FileChecklistEvent::CheckedChanged);
        cx.notify();
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = row.min(self.rows.len().saturating_sub(1));
        self.scroll_handle
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn set_collapsed(&mut self, row: usize, is_collapsed: bool, cx: &mut Context<Self>) {
        if let Some(TreeRow::Folder { path, .. }) = self.rows.get(row) {
            if is_collapsed {
                self.collapsed.insert(path.clone());
            } else {
                self.collapsed.remove(path);
            }
            self.update_rows();
            cx.notify();
        }
    }

    pub fn show_diff(&mut self, cx: &mut Context<Self>) {
        if let Some(TreeRow::File { index, .. }) = self.rows.get(self.selected) {
            cx.emit(FileChecklistEvent::ShowDiff(*index));
        }
    }

    fn render_rows(
        &self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let is_focused = self.focus_handle.is_focused(window);
        range
            .filter_map(|row| Some((row, self.rows.get(row)?)))
            .map(|(row, content)| {
                let depth = match content {
                    TreeRow::Folder { depth, .. } | TreeRow::File { depth, .. } => *depth,
                };
                h_flex()
                    .id(("shelf-checklist-row", row))
                    .h_6()
                    .w_full()
                    .gap_1()
                    .pl(indent(depth))
                    .pr_2()
                    .when(row == self.selected, |this| {
                        this.bg(if is_focused {
                            cx.theme().colors().element_selected
                        } else {
                            cx.theme().colors().element_hover
                        })
                    })
                    .map(|this| match content {
                        TreeRow::Folder { path, .. } => {
                            let is_collapsed = self.collapsed.contains(path);
                            this.child(
                                Disclosure::new(("shelf-checklist-toggle", row), !is_collapsed)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.set_collapsed(row, !is_collapsed, cx)
                                    })),
                            )
                        }
                        TreeRow::File { .. } => this.child(div().w(px(INDENT)).flex_none()),
                    })
                    .child(
                        div()
                            .id(("shelf-checklist-box", row))
                            .debug_selector(move || format!("shelf-checkbox-{row}"))
                            .child(
                                Checkbox::new(
                                    ("shelf-checklist-checkbox", row),
                                    self.row_state(content),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_row(row, cx)
                                    },
                                )),
                            ),
                    )
                    .map(|this| match content {
                        TreeRow::Folder {
                            label, files, path, ..
                        } => this
                            .child(
                                Label::new(label.clone())
                                    .size(LabelSize::Small)
                                    .single_line(),
                            )
                            .when(path.is_empty(), |this| {
                                this.child(
                                    Label::new(count_of_files(files.len()))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            }),
                        TreeRow::File { index, .. } => {
                            let Some(file) = self.files.get(*index) else {
                                return this;
                            };
                            this.child(file_label(file, false, cx))
                                .when(self.has_kinds, |this| {
                                    this.child(
                                        Label::new(match file.kind {
                                            ChangeKind::Added => "Added",
                                            ChangeKind::Modified => "Modified",
                                            ChangeKind::Deleted => "Deleted",
                                        })
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                    )
                                })
                        }
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.focus_handle.focus(window, cx);
                        this.select(row, cx);
                        if event.click_count() == 2 {
                            match this.rows.get(row) {
                                Some(TreeRow::Folder { path, .. }) => {
                                    let is_collapsed = this.collapsed.contains(path);
                                    this.set_collapsed(row, !is_collapsed, cx);
                                }
                                _ => this.show_diff(cx),
                            }
                        }
                    }))
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for FileChecklist {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ShelfFiles menu")
            .track_focus(&self.focus_handle)
            .size_full()
            .border_1()
            .border_color(cx.theme().colors().border)
            .rounded_sm()
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(this.selected + 1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.select(this.selected.saturating_sub(1), cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, _, cx| this.select(0, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectLast, _, cx| this.select(this.rows.len(), cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectChild, _, cx| {
                this.set_collapsed(this.selected, false, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectParent, _, cx| {
                this.set_collapsed(this.selected, true, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.show_diff(cx)))
            .on_action(
                cx.listener(|this, _: &zed_actions::shelf::ShowDiff, _, cx| this.show_diff(cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "space" && !event.keystroke.modifiers.modified() {
                    this.toggle_row(this.selected, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                uniform_list(
                    "shelf-checklist",
                    self.rows.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        this.render_rows(range, window, cx)
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll_handle),
            )
    }
}

/// Both sides of a change. `None` if one of them is not text.
pub(crate) type DiffTexts = Option<(String, String)>;

/// `None` stands for a file that does not exist, which is shown as an empty one.
pub(crate) fn diff_texts(left: Option<Vec<u8>>, right: Option<Vec<u8>>) -> DiffTexts {
    let text = |bytes: Option<Vec<u8>>| {
        let text = String::from_utf8(bytes.unwrap_or_default()).ok()?;
        (!text.contains('\0')).then_some(text)
    };
    Some((text(left)?, text(right)?))
}

pub(crate) enum DiffPreview {
    Message(SharedString),
    Diff {
        left: SharedString,
        right: SharedString,
        view: Entity<FileDiffView>,
    },
}

/// Shows the changes of one file, which are only loaded when it is selected.
pub(crate) struct DiffPreviewer {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    pub content: DiffPreview,
    load: Task<()>,
}

impl DiffPreviewer {
    pub fn new(project: Entity<Project>, workspace: WeakEntity<Workspace>) -> Self {
        Self {
            project,
            workspace,
            content: DiffPreview::Message("Select a file to preview its changes".into()),
            load: Task::ready(()),
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.load = Task::ready(());
        self.content = DiffPreview::Message("Select a file to preview its changes".into());
        cx.notify();
    }

    pub fn show(
        &mut self,
        path: SharedString,
        labels: (SharedString, SharedString),
        texts: Task<Result<DiffTexts>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.content = DiffPreview::Message("Loading…".into());
        self.load = cx.spawn_in(window, async move |this, cx| {
            let content = match texts.await {
                Ok(Some(texts)) => Self::load_diff(&this, &path, labels, texts, cx).await,
                Ok(None) => Ok(DiffPreview::Message(
                    "No diff available for this file".into(),
                )),
                Err(error) => Err(error),
            };
            this.update(cx, |this, cx| {
                this.content = content
                    .unwrap_or_else(|error| DiffPreview::Message(format!("{error:#}").into()));
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    async fn load_diff(
        this: &WeakEntity<Self>,
        path: &str,
        (left, right): (SharedString, SharedString),
        (old_text, new_text): (String, String),
        cx: &mut AsyncWindowContext,
    ) -> Result<DiffPreview> {
        let (project, workspace) =
            this.read_with(cx, |this, _| (this.project.clone(), this.workspace.clone()))?;
        let languages = project.read_with(cx, |project, _| project.languages().clone());
        // Files of an unknown type are shown as plain text.
        let language = languages
            .load_language_for_file_path(Path::new(path))
            .await
            .ok();
        let buffer = |text: String, cx: &mut AsyncWindowContext| {
            cx.new(|cx| {
                let mut buffer = Buffer::local(text, cx);
                buffer.set_language_registry(languages.clone());
                buffer.set_language(language.clone(), cx);
                buffer.set_capability(Capability::ReadOnly, cx);
                buffer
            })
        };
        let old_buffer = buffer(old_text, cx);
        let new_buffer = buffer(new_text, cx);
        let diff = build_buffer_diff(&old_buffer, &new_buffer, cx).await?;
        let workspace = workspace.upgrade().context("the window was closed")?;
        let view = cx.new_window_entity(|window, cx| {
            FileDiffView::new(old_buffer, new_buffer, diff, project, workspace, window, cx)
        })?;
        Ok(DiffPreview::Diff { left, right, view })
    }
}

impl Render for DiffPreviewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.content {
            DiffPreview::Message(message) => {
                return v_flex().size_full().items_center().justify_center().child(
                    Label::new(message.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                );
            }
            DiffPreview::Diff { left, right, view } => (left.clone(), right.clone(), view.clone()),
        };
        let (left, right, view) = content;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .gap_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .children([left, right].map(|label| {
                        Label::new(label)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate()
                    })),
            )
            .child(div().flex_1().min_h_0().child(view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Vec<TreeFile> {
        paths
            .iter()
            .map(|path| TreeFile {
                path: path.to_string().into(),
                kind: ChangeKind::Modified,
            })
            .collect()
    }

    fn text(rows: &[TreeRow], files: &[TreeFile]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                TreeRow::Folder { label, depth, .. } => format!("{}{label}/", "  ".repeat(*depth)),
                TreeRow::File { index, depth } => {
                    format!("{}{}", "  ".repeat(*depth), files[*index].path)
                }
            })
            .collect()
    }

    #[test]
    fn folders_with_a_single_folder_are_merged() {
        let files = files(&["a/b/c/one", "a/b/c/two", "a/x/y/three", "root"]);
        let rows = tree_rows(&files, true, 0, |_| false);
        assert_eq!(
            text(&rows, &files),
            [
                "a/",
                "  b/c/",
                "    a/b/c/one",
                "    a/b/c/two",
                "  x/y/",
                "    a/x/y/three",
                "root"
            ]
        );
        let rows = tree_rows(&files, true, 0, |path| path == "a/b/c");
        assert_eq!(
            text(&rows, &files),
            ["a/", "  b/c/", "  x/y/", "    a/x/y/three", "root"]
        );
        assert!(
            matches!(&rows[1], TreeRow::Folder { path, files, .. } if path == "a/b/c" && files == &[0, 1])
        );
        assert_eq!(tree_rows(&files, false, 1, |_| true).len(), 4);
    }

    #[test]
    fn only_text_has_a_diff() {
        assert_eq!(
            diff_texts(None, Some(b"new".to_vec())),
            Some((String::new(), "new".into()))
        );
        assert_eq!(diff_texts(Some(b"\0".to_vec()), None), None);
        assert_eq!(diff_texts(Some(b"\xff".to_vec()), None), None);
    }
}
