//! Run with Profiler: runs a task under the profiler of its language, and shows the profile as a
//! flame graph, a call tree and a method list in the Profiler tool window.

mod cpuprofile;
mod model;
mod panel;
mod plan;
mod pstats;
mod report;
mod tree;

pub use panel::ProfilerPanel;
pub use report::{CallEdge, MethodStat, Profile, ProfileFrame, ProfileNode, ProfileSpec, collect};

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
    profiler,
    [
        /// Toggles focus on the Profiler tool window.
        ToggleFocus,
        /// Opens a saved profile: a V8 .cpuprofile file or a cProfile file.
        OpenSnapshot,
    ]
);

const KIND: &str = "profiler";

pub fn init(cx: &mut App) {
    register_run_executor(
        RunExecutor {
            id: KIND,
            icon: IconName::RunWithProfiler,
            label: |name| format!("Profile '{name}'"),
            supports,
            run,
        },
        cx,
    );
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<ProfilerPanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &OpenSnapshot, window, cx| {
            if let Some(panel) = workspace.panel::<ProfilerPanel>(cx) {
                panel.update(cx, |panel, cx| panel.choose_snapshot(window, cx));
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
            label: |label| format!("{label} with Profiler"),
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
    report: ProfileSpec,
    result: ScheduledTaskResult,
    workspace: WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) {
    // A program that fails or is interrupted has a profile too.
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
            Ok(profile) => {
                if let Some(panel) = workspace.panel::<ProfilerPanel>(cx) {
                    panel.update(cx, |panel, cx| panel.add_snapshot(name, profile, cx));
                    workspace.open_panel::<ProfilerPanel>(window, cx);
                }
            }
            Err(error) => show_message(
                workspace,
                KIND,
                format!("No profile of '{name}': {error:#}"),
                cx,
            ),
        });
    })
    .detach();
}
