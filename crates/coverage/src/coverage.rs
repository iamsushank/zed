//! Run with Coverage: runs a task under the coverage tool of its language, and shows the report
//! in the Coverage tool window and as colours in the gutters of editors.

mod cobertura;
mod goprofile;
mod import;
mod jacoco;
mod lcov;
mod model;
mod panel;
mod plan;
mod report;
mod simplecov;

pub use import::import;
pub use panel::CoveragePanel;
pub use report::{CoverageReportSpec, CoverageSuite, FileCoverage, LineCoverage, collect};

use report::{
    Accumulator, INCOMPLETE, MAX_BLOCK_LINES, MAX_LINE_BRANCHES, MAX_RANGE_LEN, TOO_LARGE,
    read_bounded, report_event,
};

use gpui::{App, AppContext as _, AsyncWindowContext, Context, WeakEntity, Window, actions};
use project::TaskSourceKind;
use run_tool::{RunConfig, ToolRun, run_task_with_tool, show_message, update_workspace};
use std::path::Path;
use task::{ResolvedTask, SpawnInTerminal};
use ui::IconName;
use workspace::{
    Workspace,
    tasks::{RunExecutor, ScheduledTaskResult, register_run_executor},
};

actions!(
    coverage,
    [
        /// Toggles focus on the Coverage tool window.
        ToggleFocus,
        /// Shows a coverage report collected elsewhere: lcov, Cobertura, JaCoCo, Go or SimpleCov.
        ImportReport,
        /// Shows or hides the coverage colours in editors.
        ToggleHighlighting,
        /// Removes all coverage data.
        Clear,
    ]
);

const KIND: &str = "coverage";

pub fn init(cx: &mut App) {
    register_run_executor(
        RunExecutor {
            id: KIND,
            icon: IconName::RunWithCoverage,
            label: |name| format!("Run '{name}' with Coverage"),
            supports,
            run,
        },
        cx,
    );
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<CoveragePanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &ImportReport, window, cx| {
            if let Some(panel) = workspace.panel::<CoveragePanel>(cx) {
                panel.update(cx, |panel, cx| panel.choose_report(window, cx));
            }
        });
        workspace.register_action(|workspace, _: &ToggleHighlighting, _, cx| {
            if let Some(panel) = workspace.panel::<CoveragePanel>(cx) {
                panel.update(cx, |panel, cx| panel.toggle_highlighting(cx));
            }
        });
        workspace.register_action(|workspace, _: &Clear, _, cx| {
            if let Some(panel) = workspace.panel::<CoveragePanel>(cx) {
                panel.update(cx, |panel, cx| panel.clear(cx));
            }
        });
    })
    .detach();
}

fn supports(task: &SpawnInTerminal) -> bool {
    RunConfig::from_task(task, Path::new("")).is_some_and(|config| plan::supports(&config))
}

fn run(
    workspace: &mut Workspace,
    source_kind: TaskSourceKind,
    task: ResolvedTask,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let name = task.display_label().to_string();
    let weak_workspace = cx.weak_entity();
    run_task_with_tool(
        workspace,
        source_kind,
        task,
        ToolRun {
            kind: KIND,
            label: |label| format!("{label} with Coverage"),
            prepare: Box::new(plan::prepare),
            finished: Box::new(move |report, result, cx| {
                finished(name, report, result, weak_workspace, cx)
            }),
        },
        window,
        cx,
    );
}

fn finished(
    name: String,
    report: CoverageReportSpec,
    result: ScheduledTaskResult,
    workspace: WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) {
    // Failing tests have coverage too.
    if !matches!(
        result,
        ScheduledTaskResult::Success | ScheduledTaskResult::Failure
    ) {
        return;
    }
    let collected = cx.background_spawn(async move { collect(&report) });
    cx.spawn(async move |cx| {
        let collected = collected.await;
        update_workspace(&workspace, cx, |workspace, window, cx| match collected {
            Ok(suite) => show_suite(workspace, name, suite, window, cx),
            Err(error) => show_message(
                workspace,
                KIND,
                format!("No coverage data for '{name}': {error:#}"),
                cx,
            ),
        });
    })
    .detach();
}

fn show_suite(
    workspace: &mut Workspace,
    name: String,
    suite: CoverageSuite,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel::<CoveragePanel>(cx) else {
        return;
    };
    panel.update(cx, |panel, cx| panel.add_suite(name, suite, None, cx));
    workspace.open_panel::<CoveragePanel>(window, cx);
}
