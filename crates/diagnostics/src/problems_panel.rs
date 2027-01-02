use std::collections::BTreeMap;

use editor::Editor;
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Pixels,
    ScrollHandle, Subscription, Task, TaskExt, WeakEntity, Window, actions, px,
};
use language::{Buffer, DiagnosticSeverity, Point};
use project::{DiagnosticSummary, Project, ProjectPath};
use ui::{Icon, IconName, Label, LabelCommon, LabelSize, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent, tool_window_title},
};

actions!(
    diagnostics,
    [
        /// Toggles focus on the Problems tool window.
        ToggleFocus,
    ]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProblemsTab {
    File,
    Project,
}

#[derive(Clone, Debug)]
struct ProblemRow {
    project_path: ProjectPath,
    message: String,
    severity: DiagnosticSeverity,
    row: u32,
    column: u32,
}

#[derive(Clone, Debug)]
struct ProblemFileGroup {
    project_path: ProjectPath,
    file_name: String,
    error_count: usize,
    warning_count: usize,
    rows: Vec<ProblemRow>,
}

pub struct ProblemsPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    tab: ProblemsTab,
    groups: Vec<ProblemFileGroup>,
    current_path: Option<ProjectPath>,
    is_visible: bool,
    height: Pixels,
    scroll_handle: ScrollHandle,
    load_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ProblemsPanel {
    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            workspace.update_in(cx, |workspace, window, cx| {
                let project = workspace.project().clone();
                let workspace_handle = workspace.weak_handle();
                cx.new(|cx| Self::new(workspace_handle, project, window, cx))
            })
        })
    }

    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let project_subscription = cx.subscribe(&project, |this, _, event, cx| match event {
            project::Event::DiagnosticsUpdated { .. }
            | project::Event::DiskBasedDiagnosticsFinished { .. }
            | project::Event::LanguageServerRemoved(_) => {
                this.refresh_later(cx);
            }
            _ => {}
        });
        let workspace_subscription = workspace
            .upgrade()
            .map(|workspace| {
                cx.subscribe(&workspace, |this, _, event, cx| {
                    if matches!(event, workspace::Event::ActiveItemChanged) {
                        this.refresh_later(cx);
                    }
                })
            })
            .into_iter()
            .collect::<Vec<_>>();

        let this = Self {
            focus_handle,
            workspace,
            project,
            tab: ProblemsTab::Project,
            groups: Vec::new(),
            current_path: None,
            is_visible: false,
            height: px(240.),
            scroll_handle: ScrollHandle::new(),
            load_task: None,
            _subscriptions: {
                let mut subscriptions = vec![project_subscription];
                subscriptions.extend(workspace_subscription);
                subscriptions
            },
        };
        this
    }

    fn refresh_later(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.refresh(cx)).log_err();
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.current_path = self.workspace.upgrade().and_then(|workspace| {
            workspace
                .read(cx)
                .active_item(cx)
                .and_then(|item| item.project_path(cx))
        });

        if !self.is_visible {
            cx.notify();
            return;
        }

        let paths = paths_with_diagnostics(&self.project, cx);
        let mut groups = Vec::new();
        let mut missing_buffers = Vec::new();
        for (project_path, summary) in paths {
            if self.tab == ProblemsTab::File && self.current_path.as_ref() != Some(&project_path) {
                continue;
            }
            if let Some(buffer) = self.project.read(cx).get_open_buffer(&project_path, cx) {
                groups.push(group_from_buffer(project_path, summary, &buffer, cx));
            } else {
                missing_buffers.push((project_path, summary));
            }
        }
        groups.sort_by(|left, right| left.file_name.cmp(&right.file_name));
        self.groups = groups;
        cx.notify();

        if missing_buffers.is_empty() {
            self.load_task = None;
            return;
        }

        let project = self.project.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let mut loaded = Vec::new();
            for (project_path, summary) in missing_buffers {
                let buffer = project
                    .update(cx, |project, cx| {
                        project.open_buffer(project_path.clone(), cx)
                    })
                    .await;
                if let Ok(buffer) = buffer {
                    loaded.push((project_path, summary, buffer));
                }
            }
            this.update(cx, |this, cx| {
                for (project_path, summary, buffer) in loaded {
                    if this.tab == ProblemsTab::File
                        && this.current_path.as_ref() != Some(&project_path)
                    {
                        continue;
                    }
                    if this
                        .groups
                        .iter()
                        .any(|group| group.project_path == project_path)
                    {
                        continue;
                    }
                    this.groups
                        .push(group_from_buffer(project_path, summary, &buffer, cx));
                }
                this.groups
                    .sort_by(|left, right| left.file_name.cmp(&right.file_name));
                cx.notify();
            })
            .log_err();
        }));
    }

    fn set_tab(&mut self, tab: ProblemsTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.refresh_later(cx);
        }
    }

    fn open_problem(&mut self, row: ProblemRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let point = Point::new(row.row, row.column);
        let open_task = workspace.update(cx, |workspace, cx| {
            workspace.open_path(row.project_path, None, true, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let item = open_task.await?;
            if let Some(editor) = item.downcast::<Editor>() {
                editor
                    .downgrade()
                    .update_in(cx, |editor, window, cx| {
                        editor.go_to_singleton_buffer_point(point, window, cx);
                    })
                    .log_err();
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.tab;
        h_flex()
            .h(spec_rems(41.))
            .px(spec_rems(8.))
            .gap(spec_rems(4.))
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(tool_window_title("Problems"))
            .child(self.render_tab("problems-tab-file", "File", ProblemsTab::File, tab, cx))
            .child(self.render_tab(
                "problems-tab-project",
                "Project",
                ProblemsTab::Project,
                tab,
                cx,
            ))
    }

    fn render_tab(
        &self,
        id: &'static str,
        label: &'static str,
        tab: ProblemsTab,
        active_tab: ProblemsTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = tab == active_tab;
        h_flex()
            .id(id)
            .cursor_pointer()
            .px_2()
            .py_0p5()
            .rounded_md()
            .when(active, |this| this.bg(cx.theme().colors().element_selected))
            .when(!active, |this| {
                this.hover(|style| style.bg(cx.theme().colors().element_hover))
            })
            .child(Label::new(label).color(if active { Color::Default } else { Color::Muted }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_tab(tab, cx);
            }))
    }
}

impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ProblemsPanel {}

impl Render for ProblemsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty_label = match self.tab {
            ProblemsTab::File => "No problems in the current file",
            ProblemsTab::Project => "No problems in the project",
        };
        let mut children = Vec::new();
        for (group_index, group) in self.groups.iter().enumerate() {
            children.push(
                ListItem::new(("problems-file", group_index))
                    .inset(true)
                    .spacing(ListItemSpacing::Dense)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(group.file_name.clone()))
                            .child(
                                Label::new(severity_counts(group.error_count, group.warning_count))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                    .into_any_element(),
            );
            for (row_index, row) in group.rows.iter().enumerate() {
                let problem = row.clone();
                children.push(
                    ListItem::new(("problems-row", group_index * 1000 + row_index))
                        .inset(true)
                        .spacing(ListItemSpacing::Dense)
                        .indent_level(1)
                        .start_slot(severity_icon(row.severity).into_any_element())
                        .child(
                            h_flex()
                                .gap_2()
                                .overflow_hidden()
                                .child(Label::new(row.message.clone()).truncate())
                                .child(
                                    Label::new(format!("{}:{}", row.row + 1, row.column + 1))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_problem(problem.clone(), window, cx);
                        }))
                        .into_any_element(),
                );
            }
        }

        v_flex()
            .id("problems-panel")
            .key_context("ProblemsPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_tabs(cx))
            .child(
                v_flex()
                    .id("problems-panel-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .when(self.groups.is_empty(), |this| {
                        this.child(
                            div().px_3().py_2().child(
                                Label::new(empty_label)
                                    .color(Color::Muted)
                                    .size(LabelSize::Small),
                            ),
                        )
                    })
                    .children(children),
            )
    }
}

impl Panel for ProblemsPanel {
    fn persistent_name() -> &'static str {
        "ProblemsPanel"
    }

    fn panel_key() -> &'static str {
        "problems_panel"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        self.height
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.is_visible = active;
        if active {
            self.refresh_later(cx);
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Warning)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Problems")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn activation_priority(&self) -> u32 {
        11
    }
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<ProblemsPanel>(window, cx);
    });
}

fn paths_with_diagnostics(
    project: &Entity<Project>,
    cx: &App,
) -> Vec<(ProjectPath, DiagnosticSummary)> {
    let mut by_path: BTreeMap<(u64, String), (ProjectPath, DiagnosticSummary)> = BTreeMap::new();
    for (project_path, _, summary) in project.read(cx).diagnostic_summaries(false, cx) {
        let key = (
            project_path.worktree_id.to_usize() as u64,
            project_path.path.as_unix_str().to_string(),
        );
        by_path
            .entry(key)
            .and_modify(|(_, existing)| {
                existing.error_count += summary.error_count;
                existing.warning_count += summary.warning_count;
            })
            .or_insert((project_path, summary));
    }
    by_path
        .into_values()
        .filter(|(_, summary)| summary.error_count > 0 || summary.warning_count > 0)
        .collect()
}

fn group_from_buffer(
    project_path: ProjectPath,
    summary: DiagnosticSummary,
    buffer: &Entity<Buffer>,
    cx: &App,
) -> ProblemFileGroup {
    let snapshot = buffer.read(cx).snapshot();
    let file_name = project_path
        .path
        .file_name()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| project_path.path.as_unix_str().to_string());
    let mut rows = snapshot
        .diagnostics_in_range::<_, Point>(Point::zero()..snapshot.max_point(), false)
        .filter(|entry| entry.diagnostic.is_primary)
        .map(|entry| ProblemRow {
            project_path: project_path.clone(),
            message: entry
                .diagnostic
                .message
                .as_str()
                .split_once('\n')
                .map_or(entry.diagnostic.message.as_str(), |(first, _)| first)
                .to_string(),
            severity: entry.diagnostic.severity,
            row: entry.range.start.row,
            column: entry.range.start.column,
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        left.row
            .cmp(&right.row)
            .then(left.column.cmp(&right.column))
            .then(left.severity.cmp(&right.severity))
    });
    ProblemFileGroup {
        project_path,
        file_name,
        error_count: summary.error_count,
        warning_count: summary.warning_count,
        rows,
    }
}

fn severity_icon(severity: DiagnosticSeverity) -> Icon {
    if severity == DiagnosticSeverity::ERROR {
        Icon::new(IconName::XCircle).color(Color::Error)
    } else if severity == DiagnosticSeverity::WARNING {
        Icon::new(IconName::Warning).color(Color::Warning)
    } else {
        Icon::new(IconName::Info).color(Color::Info)
    }
}

fn severity_counts(error_count: usize, warning_count: usize) -> String {
    let mut parts = Vec::new();
    if error_count > 0 {
        parts.push(format!(
            "{error_count} error{}",
            if error_count == 1 { "" } else { "s" }
        ));
    }
    if warning_count > 0 {
        parts.push(format!(
            "{warning_count} warning{}",
            if warning_count == 1 { "" } else { "s" }
        ));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_severity_counts_pluralizes() {
        assert_eq!(severity_counts(1, 0), "1 error");
        assert_eq!(severity_counts(2, 1), "2 errors, 1 warning");
        assert_eq!(severity_counts(0, 3), "3 warnings");
    }
}
