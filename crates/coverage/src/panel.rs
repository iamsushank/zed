use crate::model::{
    CoverageNode, LineState, SortKey, coverage_tree, line_counts, line_ranges, sort_tree,
};
use crate::{
    Clear, CoverageSuite, FileCoverage, ImportReport, KIND, ToggleFocus, ToggleHighlighting, import,
};
use collections::{HashMap, HashSet};
use editor::Editor;
use file_icons::FileIcons;
use gpui::{
    Action, App, AsyncWindowContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, Hsla, PathPromptOptions, Pixels, Subscription, Task, TaskExt as _,
    UniformListScrollHandle, WeakEntity, Window, px, uniform_list,
};
use language::Point;
use multi_buffer::MultiBufferRow;
use run_tool::show_message;
use std::ops::Range;
use std::path::{Path, PathBuf};
use ui::{IconButton, IconButtonShape, ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    OpenOptions, Workspace,
    dock::{
        DockPosition, Panel, PanelEvent, tool_window_empty_link, tool_window_empty_links,
        tool_window_empty_state, tool_window_empty_text,
    },
};

/// Suites kept to choose from.
const MAX_SUITES: usize = 5;
const PERCENT_COLUMN_WIDTH: Pixels = px(112.);

struct CoveredLines;
struct PartialLines;
struct UncoveredLines;

struct Suite {
    id: usize,
    name: String,
    /// The report an imported suite was read from.
    file: Option<PathBuf>,
    data: CoverageSuite,
    by_path: HashMap<PathBuf, usize>,
}

impl Suite {
    fn file_coverage(&self, path: &Path) -> Option<&FileCoverage> {
        self.data.files.get(*self.by_path.get(path)?)
    }
}

/// A visible row of the tree.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: PathBuf,
    name: String,
    depth: usize,
    is_directory: bool,
    lines: String,
    branches: String,
}

pub struct CoveragePanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    /// Newest first.
    suites: Vec<Suite>,
    active_suite: Option<usize>,
    next_suite_id: usize,
    highlighting: bool,
    hide_fully_covered: bool,
    sort_key: SortKey,
    sort_ascending: bool,
    root: PathBuf,
    tree: Vec<CoverageNode>,
    collapsed: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
    scroll_handle: UniformListScrollHandle,
    /// The dock shows the button of this tool window once it has been used.
    used: bool,
    _workspace_subscription: Option<Subscription>,
}

impl CoveragePanel {
    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            workspace.update_in(cx, |workspace, _, cx| {
                let weak_workspace = workspace.weak_handle();
                let workspace = cx.entity();
                cx.new(|cx| Self::new(weak_workspace, workspace, cx))
            })
        })
    }

    fn new(
        weak_workspace: WeakEntity<Workspace>,
        workspace: Entity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&workspace, |this, _, event, cx| {
            if let workspace::Event::ItemAdded { item } = event
                && this.highlighting
                && let Some(editor) = item.act_as::<Editor>(cx)
            {
                this.highlight_editor(&editor, cx);
            }
        });
        Self {
            workspace: weak_workspace,
            focus_handle: cx.focus_handle(),
            suites: Vec::new(),
            active_suite: None,
            next_suite_id: 0,
            highlighting: false,
            hide_fully_covered: false,
            sort_key: SortKey::Name,
            sort_ascending: true,
            root: PathBuf::new(),
            tree: Vec::new(),
            collapsed: HashSet::default(),
            rows: Vec::new(),
            selected: None,
            scroll_handle: UniformListScrollHandle::new(),
            used: false,
            _workspace_subscription: Some(subscription),
        }
    }

    fn active_suite(&self) -> Option<&Suite> {
        let id = self.active_suite?;
        self.suites.iter().find(|suite| suite.id == id)
    }

    /// Adds the data of a run, or of an imported `file`, and shows it.
    pub fn add_suite(
        &mut self,
        name: String,
        data: CoverageSuite,
        file: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_suite_id;
        self.next_suite_id += 1;
        // A report that is imported again replaces its earlier suite.
        self.suites
            .retain(|suite| file.is_none() || suite.file != file);
        let by_path = data
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| (file.path.clone(), index))
            .collect();
        self.suites.insert(
            0,
            Suite {
                id,
                name,
                file,
                data,
                by_path,
            },
        );
        self.suites.truncate(MAX_SUITES);
        self.used = true;
        self.select_suite(id, cx);
    }

    fn select_suite(&mut self, id: usize, cx: &mut Context<Self>) {
        self.active_suite = Some(id);
        self.highlighting = true;
        self.collapsed.clear();
        self.selected = None;
        self.suite_changed(cx);
    }

    fn close_suite(&mut self, id: usize, cx: &mut Context<Self>) {
        self.suites.retain(|suite| suite.id != id);
        if self.active_suite == Some(id) {
            self.active_suite = self.suites.first().map(|suite| suite.id);
        }
        self.highlighting &= self.active_suite.is_some();
        self.suite_changed(cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.suites.clear();
        self.active_suite = None;
        self.highlighting = false;
        self.suite_changed(cx);
    }

    pub fn toggle_highlighting(&mut self, cx: &mut Context<Self>) {
        self.highlighting = !self.highlighting && self.active_suite.is_some();
        self.update_editors(cx);
        cx.notify();
    }

    fn suite_changed(&mut self, cx: &mut Context<Self>) {
        self.rebuild_tree(cx);
        self.update_editors(cx);
        cx.notify();
    }

    /// Reads the workspace later, as it may be the one that is adding the suite.
    fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| {
                if let Some(root) = this
                    .workspace
                    .upgrade()
                    .and_then(|workspace| run_tool::project_root(workspace.read(cx), None, cx))
                {
                    this.root = root;
                }
                let hide_fully_covered = this.hide_fully_covered;
                this.tree = this.active_suite().map_or_else(Vec::new, |suite| {
                    coverage_tree(&suite.data, &this.root, hide_fully_covered)
                });
                this.sort(cx);
            })
            .log_err();
        });
    }

    fn sort(&mut self, cx: &mut Context<Self>) {
        sort_tree(&mut self.tree, self.sort_key, self.sort_ascending);
        self.update_rows(cx);
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        fn visit(
            nodes: &[CoverageNode],
            depth: usize,
            collapsed: &HashSet<PathBuf>,
            rows: &mut Vec<Row>,
        ) {
            for node in nodes {
                rows.push(Row {
                    path: node.path.clone(),
                    name: node.name.clone(),
                    depth,
                    is_directory: node.is_directory,
                    lines: node.lines.text(),
                    branches: node.branches.text(),
                });
                if node.is_directory && !collapsed.contains(&node.path) {
                    visit(&node.children, depth + 1, collapsed, rows);
                }
            }
        }
        self.rows.clear();
        visit(&self.tree, 0, &self.collapsed, &mut self.rows);
        cx.notify();
    }

    fn sort_by(&mut self, key: SortKey, cx: &mut Context<Self>) {
        if self.sort_key == key {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_key = key;
            self.sort_ascending = key == SortKey::Name;
        }
        self.sort(cx);
    }

    fn toggle_hide_fully_covered(&mut self, cx: &mut Context<Self>) {
        self.hide_fully_covered = !self.hide_fully_covered;
        self.rebuild_tree(cx);
        cx.notify();
    }

    fn update_editors(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| {
                let Some(workspace) = this.workspace.upgrade() else {
                    return;
                };
                let editors = workspace
                    .read(cx)
                    .items_of_type::<Editor>(cx)
                    .collect::<Vec<_>>();
                for editor in editors {
                    this.highlight_editor(&editor, cx);
                }
            })
            .log_err();
        });
    }

    /// Colours the lines of an editor. The ranges follow edits, and the editor looks up only
    /// those on screen.
    fn highlight_editor(&self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let coverage = self
            .active_suite()
            .filter(|_| self.highlighting)
            .and_then(|suite| {
                let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
                let path = project::File::from_dyn(buffer.read(cx).file())?
                    .worktree
                    .read(cx)
                    .is_local()
                    .then(|| {
                        buffer
                            .read(cx)
                            .file()
                            .and_then(|file| file.as_local())
                            .map(|file| file.abs_path(cx))
                    })??;
                suite.file_coverage(&path)
            });
        editor.update(cx, |editor, cx| {
            set_highlights::<CoveredLines>(
                editor,
                coverage,
                LineState::Covered,
                |cx| cx.theme().status().success,
                cx,
            );
            set_highlights::<PartialLines>(
                editor,
                coverage,
                LineState::Partial,
                |cx| cx.theme().status().warning,
                cx,
            );
            set_highlights::<UncoveredLines>(
                editor,
                coverage,
                LineState::Uncovered,
                |cx| cx.theme().status().error,
                cx,
            );
        });
    }

    pub fn choose_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Coverage Report".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = paths.await??.and_then(|paths| paths.into_iter().next()) else {
                return anyhow::Ok(());
            };
            this.update_in(cx, |this, window, cx| this.import_report(path, window, cx))?;
            Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn import_report(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().read(cx);
        let root = run_tool::project_root(workspace.read(cx), None, cx);
        let (true, Some(root)) = (project.is_local(), root) else {
            workspace.update(cx, |workspace, cx| {
                let message = "Coverage reports can be imported into local projects only.";
                show_message(workspace, KIND, message.to_string(), cx);
            });
            return;
        };
        let name = path.file_name().map_or_else(
            || path.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let suite = cx.background_spawn({
            let path = path.clone();
            let root = root.clone();
            async move { import(&path, &root) }
        });
        let workspace = workspace.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let message = match suite.await {
                Ok(suite) => {
                    let message = import_message(&suite, &root);
                    this.update(cx, |this, cx| this.add_suite(name, suite, Some(path), cx))?;
                    workspace.update_in(cx, |workspace, window, cx| {
                        workspace.open_panel::<Self>(window, cx);
                    })?;
                    message
                }
                Err(error) => Some(format!("Cannot import {name}: {error:#}")),
            };
            if let Some(message) = message {
                workspace.update(cx, |workspace, cx| {
                    show_message(workspace, KIND, message, cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn activate_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.selected = Some(row.path.clone());
        if row.is_directory {
            if !self.collapsed.remove(&row.path) {
                self.collapsed.insert(row.path);
            }
            self.update_rows(cx);
            return;
        }
        cx.notify();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace
                    .open_abs_path(row.path, OpenOptions::default(), window, cx)
                    .detach_and_log_err(cx);
            })
            .log_err();
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("coverage-suites")
            .flex_1()
            .min_w_0()
            .gap_1()
            .overflow_x_scroll()
            .children(self.suites.iter().map(|suite| {
                let id = suite.id;
                let is_active = self.active_suite == Some(id);
                let details = suite.file.as_ref().map_or_else(
                    || suite.data.runner.clone(),
                    |file| file.to_string_lossy().into_owned(),
                );
                h_flex()
                    .id(("coverage-suite", id))
                    .flex_none()
                    .px_1p5()
                    .gap_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(is_active, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .tooltip(Tooltip::text(details))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_suite(id, cx);
                    }))
                    .child(Label::new(suite.name.clone()).size(LabelSize::Small))
                    .child(
                        IconButton::new(("close-coverage-suite", id), IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .shape(IconButtonShape::Square)
                            .aria_label("Close")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.close_suite(id, cx);
                            })),
                    )
            }))
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_suite = self.active_suite.is_some();
        h_flex()
            .flex_none()
            .w_full()
            .h(spec_rems(41.))
            .px_1()
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(self.render_tabs(cx))
            .child(
                IconButton::new("import-coverage", IconName::FolderOpen)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Import a Coverage Report…"))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ImportReport), cx)),
            )
            .child(
                IconButton::new(
                    "highlight-coverage",
                    if self.highlighting {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    },
                )
                .icon_size(IconSize::Small)
                .disabled(!has_suite)
                .tooltip(Tooltip::text(if self.highlighting {
                    "Hide Coverage in Editors"
                } else {
                    "Show Coverage in Editors"
                }))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleHighlighting), cx)),
            )
            .child(
                IconButton::new("hide-fully-covered", IconName::Filter)
                    .icon_size(IconSize::Small)
                    .disabled(!has_suite)
                    .toggle_state(self.hide_fully_covered)
                    .tooltip(Tooltip::text("Hide Fully Covered Files"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_hide_fully_covered(cx);
                    })),
            )
            .child(
                IconButton::new("clear-coverage", IconName::Trash)
                    .icon_size(IconSize::Small)
                    .disabled(!has_suite)
                    .tooltip(Tooltip::text("Clear Coverage"))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(Clear), cx)),
            )
    }

    fn render_column(
        &self,
        id: &'static str,
        label: &'static str,
        key: SortKey,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .id(id)
            .gap_0p5()
            .cursor_pointer()
            .map(|this| match key {
                SortKey::Name => this.flex_1().min_w_0(),
                SortKey::Lines | SortKey::Branches => {
                    this.flex_none().w(PERCENT_COLUMN_WIDTH).justify_end()
                }
            })
            .child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .when(self.sort_key == key, |this| {
                this.child(
                    Icon::new(if self.sort_ascending {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
                )
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.sort_by(key, cx)))
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<ListItem> {
        let has_branches = self
            .active_suite()
            .is_some_and(|suite| suite.data.has_branches);
        let percent = |text: &str| {
            h_flex()
                .flex_none()
                .w(PERCENT_COLUMN_WIDTH)
                .justify_end()
                .child(Label::new(text.to_string()).size(LabelSize::Small))
        };
        range
            .filter_map(|index| {
                let row = self.rows.get(index)?;
                let is_expanded = row.is_directory && !self.collapsed.contains(&row.path);
                let icon = if row.is_directory {
                    FileIcons::get_folder_icon(is_expanded, &row.path, cx)
                } else {
                    FileIcons::get_icon(&row.path, cx)
                };
                let item = ListItem::new(index)
                    .spacing(ListItemSpacing::Dense)
                    .indent_level(row.depth)
                    .indent_step_size(px(12.))
                    .toggle_state(self.selected.as_ref() == Some(&row.path))
                    .when(row.is_directory, |this| this.toggle(is_expanded))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.activate_row(index, window, cx);
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .children(icon.map(|icon| {
                                Icon::from_path(icon)
                                    .size(IconSize::Small)
                                    .color(Color::Muted)
                            }))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(row.name.clone())
                                        .size(LabelSize::Small)
                                        .truncate(),
                                ),
                            )
                            .child(percent(&row.lines))
                            .when(has_branches, |this| this.child(percent(&row.branches))),
                    );
                Some(item)
            })
            .collect()
    }

    fn render_empty(&self, cx: &App) -> impl IntoElement + use<> {
        let (title, hint) = match self.active_suite() {
            Some(suite) if !suite.data.files.is_empty() => ("All files are fully covered", None),
            Some(_) => ("The report covers no files", None),
            None => (
                "No coverage data",
                Some(
                    "Choose Run with Coverage in the gutter or in the More Actions menu of the \
                     toolbar to see which lines a run executes.",
                ),
            ),
        };
        tool_window_empty_state(title)
            .children(hint.map(tool_window_empty_text))
            .when(self.active_suite.is_none(), |this| {
                this.child(
                    tool_window_empty_links().child(
                        tool_window_empty_link(
                            "import-coverage-link",
                            "Import a coverage report…",
                            Some(&ImportReport),
                            cx,
                        )
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ImportReport), cx)
                        }),
                    ),
                )
            })
    }
}

/// Tells about files the import could not find in the project.
fn import_message(suite: &CoverageSuite, root: &Path) -> Option<String> {
    if suite.files.is_empty() {
        return Some("The report covers no files.".to_string());
    }
    let outside = suite
        .files
        .iter()
        .filter(|file| !file.path.starts_with(root))
        .count();
    match outside {
        0 => None,
        1 => Some("1 file of the report is not in this project.".to_string()),
        outside => Some(format!(
            "{outside} files of the report are not in this project."
        )),
    }
}

fn set_highlights<Kind: 'static>(
    editor: &mut Editor,
    coverage: Option<&FileCoverage>,
    state: LineState,
    color: fn(&App) -> Hsla,
    cx: &mut Context<Editor>,
) {
    editor.clear_gutter_highlights::<Kind>(cx);
    let Some(coverage) = coverage else {
        return;
    };
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let last_row = snapshot.max_point().row;
    for (first, last) in line_ranges(&coverage.lines, state) {
        if first > last_row {
            break;
        }
        let last = last.min(last_row);
        let end = Point::new(last, snapshot.line_len(MultiBufferRow(last)));
        let range = snapshot.anchor_before(Point::new(first, 0))..snapshot.anchor_after(end);
        editor.insert_gutter_highlight::<Kind>(range, color, cx);
    }
}

impl EventEmitter<PanelEvent> for CoveragePanel {}

impl Focusable for CoveragePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CoveragePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let totals = self
            .active_suite()
            .map(|suite| format!("{} lines covered", line_counts(&suite.data).text()));
        let has_branches = self
            .active_suite()
            .is_some_and(|suite| suite.data.has_branches);
        v_flex()
            .key_context("CoveragePanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .children(totals.map(|totals| {
                div()
                    .px_2()
                    .py_1()
                    .child(Label::new(totals).size(LabelSize::Small))
            }))
            .map(|this| {
                if self.rows.is_empty() {
                    return this.child(self.render_empty(cx));
                }
                this.child(
                    h_flex()
                        .flex_none()
                        .w_full()
                        .px_2()
                        .gap_1()
                        .border_b_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(self.render_column("sort-name", "Element", SortKey::Name, cx))
                        .child(self.render_column("sort-lines", "Line, %", SortKey::Lines, cx))
                        .when(has_branches, |this| {
                            this.child(self.render_column(
                                "sort-branches",
                                "Branch, %",
                                SortKey::Branches,
                                cx,
                            ))
                        }),
                )
                .child(
                    uniform_list(
                        "coverage-tree",
                        self.rows.len(),
                        cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                    )
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&self.scroll_handle),
                )
            })
    }
}

impl Panel for CoveragePanel {
    fn persistent_name() -> &'static str {
        "CoveragePanel"
    }

    fn panel_key() -> &'static str {
        "coverage_panel"
    }

    fn tool_window() -> workspace::dock::ToolWindow {
        workspace::dock::ToolWindow::new("Coverage", IconName::Coverage, 30.).on_use()
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Right
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Right
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(380.)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active && !self.used {
            self.used = true;
            cx.notify();
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        self.used.then_some(IconName::Coverage)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Coverage")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LineCoverage;
    use gpui::{TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use util::path;
    use workspace::MultiWorkspace;

    async fn panel(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<CoveragePanel>,
        &mut VisualTestContext,
    ) {
        cx.update(|cx| {
            let app_state = workspace::AppState::test(cx);
            workspace::init(app_state, cx);
            editor::init(cx);
            crate::init(cx);
        });
        let file_system = FakeFs::new(cx.executor());
        file_system
            .insert_tree(
                path!("/project"),
                serde_json::json!({
                    "src": {"a.rs": "one\ntwo\nthree\nfour", "full.rs": "one"},
                    "report.info": "",
                }),
            )
            .await;
        let project = Project::test(file_system, [path!("/project").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = workspace.weak_handle();
            let handle = cx.entity();
            let panel = cx.new(|cx| CoveragePanel::new(weak_workspace, handle, cx));
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        (workspace, panel, cx)
    }

    fn suite() -> CoverageSuite {
        let line = |line, hits, branches_covered, branches_total| LineCoverage {
            line,
            hits,
            branches_covered,
            branches_total,
        };
        CoverageSuite {
            runner: "go test".into(),
            has_branches: true,
            files: vec![
                FileCoverage {
                    path: path!("/project/src/a.rs").into(),
                    lines: vec![line(0, 1, 0, 0), line(1, 1, 1, 2), line(2, 0, 0, 0)],
                    lines_covered: 2,
                    lines_total: 3,
                    branches_covered: 1,
                    branches_total: 2,
                },
                FileCoverage {
                    path: path!("/project/src/full.rs").into(),
                    lines: vec![line(0, 4, 0, 0)],
                    lines_covered: 1,
                    lines_total: 1,
                    branches_covered: 0,
                    branches_total: 0,
                },
            ],
        }
    }

    fn rows(panel: &Entity<CoveragePanel>, cx: &mut VisualTestContext) -> Vec<String> {
        panel.read_with(cx, |panel, _| {
            panel
                .rows
                .iter()
                .map(|row| format!("{}{} {}", "  ".repeat(row.depth), row.name, row.lines))
                .collect()
        })
    }

    fn highlighted_rows(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<(u32, u32)> {
        editor.update_in(cx, |editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let buffer = snapshot.buffer_snapshot();
            let everything =
                buffer.anchor_before(Point::zero())..buffer.anchor_after(buffer.max_point());
            let mut rows = editor
                .gutter_highlights_in_range(everything, &snapshot.display_snapshot, cx)
                .into_iter()
                .map(|(range, _)| (range.start.row().0, range.end.row().0))
                .collect::<Vec<_>>();
            rows.sort();
            rows
        })
    }

    async fn open_a(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Editor> {
        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(
                    path!("/project/src/a.rs").into(),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        // Actions reach the workspace through the focused element.
        cx.focus(&editor);
        cx.run_until_parked();
        editor
    }

    #[gpui::test]
    async fn the_tree_filters_sorts_and_collapses(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = panel(cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            crate::show_suite(workspace, "tests".into(), suite(), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            rows(&panel, cx),
            ["src 75% (3/4)", "  a.rs 66% (2/3)", "  full.rs 100% (1/1)"]
        );
        panel.update(cx, |panel, cx| panel.sort_by(SortKey::Lines, cx));
        assert_eq!(rows(&panel, cx)[1], "  full.rs 100% (1/1)");
        panel.update(cx, |panel, cx| panel.toggle_hide_fully_covered(cx));
        cx.run_until_parked();
        assert_eq!(rows(&panel, cx), ["src 75% (3/4)", "  a.rs 66% (2/3)"]);
        panel.update_in(cx, |panel, window, cx| panel.activate_row(0, window, cx));
        assert_eq!(rows(&panel, cx), ["src 75% (3/4)"]);
        panel.update_in(cx, |panel, window, cx| panel.activate_row(0, window, cx));
        panel.update_in(cx, |panel, window, cx| panel.activate_row(1, window, cx));
        cx.run_until_parked();
        let title = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .map(|item| item.tab_content_text(0, cx).to_string())
        });
        assert_eq!(title.as_deref(), Some("a.rs"));
        panel.update(cx, |panel, cx| panel.clear(cx));
        cx.run_until_parked();
        assert!(rows(&panel, cx).is_empty());
    }

    #[gpui::test]
    async fn editors_are_coloured_while_highlighting_is_on(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = panel(cx).await;
        let editor = open_a(&workspace, cx).await;
        assert!(highlighted_rows(&editor, cx).is_empty());
        panel.update(cx, |panel, cx| {
            panel.add_suite("tests".into(), suite(), None, cx)
        });
        cx.run_until_parked();
        assert_eq!(highlighted_rows(&editor, cx), [(0, 0), (1, 1), (2, 2)]);

        // The colours stay with their lines.
        editor.update_in(cx, |editor, window, cx| {
            editor.edit([(Point::zero()..Point::zero(), "new\n")], cx);
            editor.snapshot(window, cx);
        });
        assert_eq!(highlighted_rows(&editor, cx).last(), Some(&(3, 3)));

        cx.dispatch_action(ToggleHighlighting);
        cx.run_until_parked();
        assert!(highlighted_rows(&editor, cx).is_empty());
    }

    #[gpui::test]
    async fn editors_opened_later_are_coloured_too(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = panel(cx).await;
        panel.update(cx, |panel, cx| {
            panel.add_suite("tests".into(), suite(), None, cx)
        });
        cx.run_until_parked();
        let editor = open_a(&workspace, cx).await;
        cx.run_until_parked();
        assert_eq!(highlighted_rows(&editor, cx).len(), 3);
        cx.dispatch_action(Clear);
        cx.run_until_parked();
        assert!(highlighted_rows(&editor, cx).is_empty());
    }

    #[gpui::test]
    async fn a_few_suites_are_kept_and_an_import_replaces_itself(cx: &mut TestAppContext) {
        let (_, panel, cx) = panel(cx).await;
        panel.update(cx, |panel, cx| {
            for _ in 0..2 {
                let file = Some(PathBuf::from("/tmp/lcov.info"));
                panel.add_suite("lcov.info".into(), suite(), file, cx);
            }
            assert_eq!(panel.suites.len(), 1);
            for index in 0..MAX_SUITES {
                panel.add_suite(format!("run {index}"), suite(), None, cx);
            }
            assert_eq!(panel.suites.len(), MAX_SUITES);
            assert_eq!(panel.suites[0].name, "run 4");
            let newest = panel.suites[0].id;
            panel.close_suite(newest, cx);
            assert_eq!(
                panel.active_suite().map(|suite| suite.name.as_str()),
                Some("run 3")
            );
        });
        cx.run_until_parked();
    }

    #[test]
    fn files_outside_the_project_are_counted() {
        let root = Path::new(path!("/project"));
        assert_eq!(import_message(&suite(), root), None);
        assert_eq!(
            import_message(&suite(), Path::new("/other")).as_deref(),
            Some("2 files of the report are not in this project.")
        );
    }
}
