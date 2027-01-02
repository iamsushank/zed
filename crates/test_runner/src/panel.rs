use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use editor::{Editor, RunnableTaskStatus};
use futures::channel::oneshot;
use gpui::{
    Action, App, AsyncWindowContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, Pixels, ScrollHandle, Task, WeakEntity, Window, actions,
    div, px, relative,
};
use multi_buffer::MultiBuffer;
use project::{DirectoryLister, Project};
use regex::Regex;
use settings::Settings as _;
use task::{Shell, SpawnInTerminal};
use text::Point;
use ui::{
    ContextMenu, Icon, IconButton, IconName, IconSize, Label, LabelSize, PopoverMenu, Tooltip,
    prelude::*,
};
use util::ResultExt as _;
use workspace::{
    OpenOptions, Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
};

use crate::{
    ExportFormat, ExportInfo, MAX_RECENT_RUNS, OutputLink, ProcessHandle, RunnerMessage,
    TestFramework, TestLocation, TestResults, TestStatus, build_rerun_failed_task,
    classify_test_task,
    comparison::{self, Comparison},
    export_results, format_duration,
    js_parser::vitest_project,
    js_tests::{self, JsLaunch},
    parse_output_links, spawn_test_process,
};

actions!(
    test_runner,
    [
        /// Toggles focus on the Test Results panel.
        ToggleFocus,
        /// Reruns the active test run.
        Rerun,
        /// Reruns only the failed tests from the active run.
        RerunFailed,
        /// Stops the running test process.
        Stop,
        /// Toggles visibility of passed tests in the results tree.
        ToggleShowPassed,
        /// Toggles visibility of ignored/skipped tests in the results tree.
        ToggleShowIgnored,
        /// Expands all suite nodes in the results tree.
        ExpandAll,
        /// Collapses all suite nodes in the results tree.
        CollapseAll,
        /// Exports the active test results as an HTML report.
        ExportHtml,
        /// Exports the active test results as an XML report.
        ExportXml,
        /// Opens the full raw output of the active test run in an editor tab.
        OpenRawOutput,
        /// Opens the expected and actual values of the selected test's failure side by side.
        ShowDiff,
        /// Reruns the selected Jest or Vitest tests whose snapshots don't match and rewrites them.
        UpdateSnapshots,
    ]
);

const TEST_RUNNER_PANEL_KEY: &str = "TestRunnerPanel";
const MAX_RAW_LOG_LINES: usize = 50_000;
const MAX_FALLBACK_LOG_LINES: usize = 2_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TestSortMode {
    #[default]
    Default,
    Alphabetical,
    ByDuration,
}

pub struct TestRun {
    pub id: u64,
    pub label: String,
    pub framework: TestFramework,
    pub base_task: SpawnInTerminal,
    pub results: TestResults,
    pub raw_log: Vec<String>,
    pub fallback_log: Vec<String>,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub started_at: Instant,
    pub elapsed_ms: Option<f64>,
    stop_requested: bool,
    process: Option<ProcessHandle>,
    _pump_task: Option<Task<()>>,
}

impl TestRun {
    fn new(id: u64, framework: TestFramework, base_task: SpawnInTerminal) -> Self {
        let label = if base_task.label.is_empty() {
            base_task
                .command
                .clone()
                .unwrap_or_else(|| "Tests".to_string())
        } else {
            base_task.label.clone()
        };
        Self {
            id,
            label,
            framework,
            base_task,
            results: TestResults::new(),
            raw_log: Vec::new(),
            fallback_log: Vec::new(),
            running: true,
            exit_code: None,
            started_at: Instant::now(),
            elapsed_ms: None,
            stop_requested: false,
            process: None,
            _pump_task: None,
        }
    }

    /// Whether the run was asked to stop while it was still going, whatever it reported afterwards.
    pub fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    pub fn stop(&mut self) {
        if self.running {
            self.stop_requested = true;
        }
        if let Some(process) = &mut self.process {
            process.stop();
        }
    }

    pub fn summary_text(&self) -> String {
        let counts = self.results.counts();
        let duration = self
            .results
            .total_duration_ms()
            .or(self.elapsed_ms)
            .filter(|ms| *ms >= 0.0)
            .map(format_duration)
            .filter(|text| !text.is_empty());

        let base = if counts.total == 0 {
            if self.running {
                "Running tests…".to_string()
            } else {
                "No tests".to_string()
            }
        } else if counts.failed > 0 {
            let mut parts = vec![format!("Tests failed: {}", counts.failed)];
            if counts.passed > 0 {
                parts.push(format!("passed: {}", counts.passed));
            }
            if counts.skipped > 0 {
                parts.push(format!("ignored: {}", counts.skipped));
            }
            format!("{} of {} tests", parts.join(", "), counts.total)
        } else if counts.passed > 0 {
            let mut text = format!("Tests passed: {} of {} tests", counts.passed, counts.total);
            if counts.skipped > 0 {
                text.push_str(&format!(", ignored: {}", counts.skipped));
            }
            text
        } else if counts.skipped > 0 {
            format!(
                "Tests ignored: {} of {} tests",
                counts.skipped, counts.total
            )
        } else if self.running {
            format!("Running {} tests…", counts.running)
        } else {
            "No tests".to_string()
        };

        let mut text = match duration {
            Some(duration) if counts.total > 0 => format!("{base} – {duration}"),
            _ => base,
        };
        if let Some(snapshots) = &self.results.snapshots {
            text.push_str(&format!(" – Snapshots: {snapshots}"));
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisibleRow {
    pub id: String,
    pub name: String,
    pub depth: usize,
    pub status: Option<TestStatus>,
    pub duration_ms: Option<f64>,
    pub is_suite: bool,
    pub is_expanded: bool,
    pub suite_passed: usize,
    pub suite_total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLocation {
    pub path: PathBuf,
    pub line: u32,
    pub col: u32,
}

pub fn resolve_test_location(
    framework: TestFramework,
    cwd: Option<&Path>,
    node_path: &[String],
    location: Option<&TestLocation>,
) -> Option<ResolvedLocation> {
    if let Some(loc) = location {
        let candidate = PathBuf::from(&loc.path);
        let full = if candidate.is_absolute() {
            candidate
        } else if let Some(base) = cwd {
            let direct = base.join(&candidate);
            if direct.exists() {
                direct
            } else {
                find_named_file_in_dir(base, &loc.path).unwrap_or(direct)
            }
        } else {
            candidate
        };
        if full.exists() {
            return Some(ResolvedLocation {
                path: full,
                line: loc.line.unwrap_or(1),
                col: loc.col.unwrap_or(1),
            });
        }
    }

    let base_dir = cwd?;
    let search_name = match framework {
        TestFramework::JavaScript => return find_js_test(base_dir, node_path),
        TestFramework::Go => node_path.get(1)?.as_str(),
        TestFramework::Cargo => node_path.last()?.as_str(),
    };
    if search_name.is_empty() {
        return None;
    }

    let escaped = regex::escape(search_name);
    let pattern = match framework {
        TestFramework::Go => format!(r"(?m)^func\s+{escaped}\s*\("),
        TestFramework::Cargo => format!(r"(?m)^\s*(?:async\s+)?fn\s+{escaped}\s*\("),
        TestFramework::JavaScript => return None,
    };
    let regex = Regex::new(&pattern).ok()?;
    search_dir_for_test_fn(base_dir, framework, &regex, 0)
}

fn find_js_test(base_dir: &Path, node_path: &[String]) -> Option<ResolvedLocation> {
    let path = base_dir.join(node_path.first()?.trim_start_matches("./"));
    let source = std::fs::read_to_string(&path).ok()?;
    let is_project = vitest_project(node_path).is_some();
    let names = node_path.get(if is_project { 2 } else { 1 }..)?;
    Some(ResolvedLocation {
        path,
        line: js_tests::find_test_line(&source, names).unwrap_or(1),
        col: 1,
    })
}

fn find_named_file_in_dir(dir: &Path, file_name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let target = Path::new(file_name).file_name()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name() == Some(target) {
            return Some(path);
        }
    }
    None
}

fn search_dir_for_test_fn(
    dir: &Path,
    framework: TestFramework,
    regex: &Regex,
    depth: usize,
) -> Option<ResolvedLocation> {
    if depth > 3 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && !matches!(name, "target" | "node_modules" | ".git")
            {
                subdirs.push(path);
            }
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let matches_ext = match framework {
            TestFramework::Go => name.ends_with("_test.go"),
            TestFramework::Cargo => name.ends_with(".rs"),
            TestFramework::JavaScript => false,
        };
        if !matches_ext {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(matched) = regex.find(&content) {
            let line = content[..matched.start()]
                .bytes()
                .filter(|&b| b == b'\n')
                .count() as u32
                + 1;
            return Some(ResolvedLocation { path, line, col: 1 });
        }
    }
    if framework == TestFramework::Cargo {
        for subdir in subdirs {
            if let Some(found) = search_dir_for_test_fn(&subdir, framework, regex, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_link_path(
    link_path: &str,
    cwd: Option<&Path>,
    project_roots: &[PathBuf],
) -> Option<PathBuf> {
    let candidate = PathBuf::from(link_path);
    if candidate.is_absolute() && candidate.exists() {
        return Some(candidate);
    }
    if let Some(base) = cwd {
        let joined = base.join(&candidate);
        if joined.exists() {
            return Some(joined);
        }
    }
    for root in project_roots {
        let joined = root.join(&candidate);
        if joined.exists() {
            return Some(joined);
        }
    }
    None
}

pub struct TestRunnerPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus_handle: FocusHandle,
    tree_scroll_handle: ScrollHandle,
    output_scroll_handle: ScrollHandle,
    runs: Vec<TestRun>,
    active_run: Option<usize>,
    next_run_id: u64,
    selected_id: Option<String>,
    collapsed: HashSet<String>,
    has_manual_collapse: bool,
    pub show_passed: bool,
    pub show_ignored: bool,
    pub sort_mode: TestSortMode,
    height: Pixels,
    active: bool,
    on_results_finished: Option<Arc<dyn Fn(&TestRun, &mut AsyncWindowContext) + Send + Sync>>,
    #[cfg(test)]
    env_resolver: Option<
        Box<
            dyn Fn(
                &Entity<Project>,
                Option<Arc<Path>>,
                &mut App,
            ) -> Task<Option<HashMap<String, String>>>,
        >,
    >,
    #[cfg(test)]
    spawn_override: Option<Arc<dyn Fn(&SpawnInTerminal, TestFramework, &HashMap<String, String>)>>,
}

impl TestRunnerPanel {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            workspace,
            project,
            focus_handle: cx.focus_handle(),
            tree_scroll_handle: ScrollHandle::new(),
            output_scroll_handle: ScrollHandle::new(),
            runs: Vec::new(),
            active_run: None,
            next_run_id: 1,
            selected_id: None,
            collapsed: HashSet::default(),
            has_manual_collapse: false,
            show_passed: true,
            show_ignored: true,
            sort_mode: TestSortMode::Default,
            height: px(280.0),
            active: false,
            on_results_finished: None,
            #[cfg(test)]
            env_resolver: None,
            #[cfg(test)]
            spawn_override: None,
        }
    }

    #[cfg(test)]
    pub fn set_env_resolver_for_test(
        &mut self,
        resolver: impl Fn(
            &Entity<Project>,
            Option<Arc<Path>>,
            &mut App,
        ) -> Task<Option<HashMap<String, String>>>
        + 'static,
    ) {
        self.env_resolver = Some(Box::new(resolver));
    }

    #[cfg(test)]
    pub fn set_spawn_override_for_test(
        &mut self,
        override_fn: impl Fn(&SpawnInTerminal, TestFramework, &HashMap<String, String>) + 'static,
    ) {
        self.spawn_override = Some(Arc::new(override_fn));
    }

    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            let project = workspace
                .update(cx, |workspace, _| workspace.project().clone())
                .context("workspace dropped")?;
            Ok(cx.new(|cx| Self::new(workspace, project, cx)))
        })
    }

    pub fn set_on_results_finished(
        &mut self,
        callback: impl Fn(&TestRun, &mut AsyncWindowContext) + Send + Sync + 'static,
    ) {
        self.on_results_finished = Some(Arc::new(callback));
    }

    pub fn runs_len(&self) -> usize {
        self.runs.len()
    }

    pub fn runs(&self) -> &[TestRun] {
        &self.runs
    }

    pub fn activate_run_by_id(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.runs.iter().position(|run| run.id == id) else {
            return false;
        };
        self.active_run = Some(index);
        self.selected_id = None;
        self.collapsed.clear();
        cx.notify();
        true
    }

    pub fn stop_run_by_id(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(run) = self.runs.iter_mut().find(|run| run.id == id) else {
            return false;
        };
        run.stop();
        cx.notify();
        true
    }

    pub fn active_run(&self) -> Option<&TestRun> {
        self.active_run.and_then(|index| self.runs.get(index))
    }

    pub fn active_run_mut(&mut self) -> Option<&mut TestRun> {
        self.active_run.and_then(|index| self.runs.get_mut(index))
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.selected_id.as_deref()
    }

    pub fn start_task(
        &mut self,
        task: SpawnInTerminal,
        framework: TestFramework,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Result<ExitStatus>>> {
        let resolved_cwd = resolve_task_cwd(task.cwd.as_deref(), self.project.read(cx), cx);
        let terminal_settings_env = self
            .project
            .read(cx)
            .terminal_settings(&resolved_cwd.as_deref().map(Path::to_path_buf), cx)
            .env
            .clone();
        let env_task = self.load_directory_env(resolved_cwd.clone(), cx);

        let (result_tx, result_rx) = oneshot::channel();
        let panel_weak = cx.weak_entity();
        let workspace_weak = self.workspace.clone();
        let on_finished = self.on_results_finished.clone();

        cx.spawn_in(window, async move |_, cx| {
            let Some(mut extra_env) = env_task.await else {
                log::warn!(
                    "Failed to load project environment for test task {:?}; falling back to terminal",
                    task.label
                );
                let terminal_task = workspace_weak.update_in(cx, |workspace, window, cx| {
                    workspace.spawn_in_terminal(task, window, cx)
                });
                let result = match terminal_task {
                    Ok(terminal_task) => terminal_task.await,
                    Err(_) => None,
                };
                result_tx.send(result).ok();
                return;
            };

            extra_env.extend(terminal_settings_env);

            let mut effective_task = task;
            if let Some(cwd) = resolved_cwd {
                effective_task.cwd = Some(cwd.to_path_buf());
            }

            let started = panel_weak.update_in(cx, |panel, window, cx| {
                let run_id = panel.next_run_id;
                panel.next_run_id += 1;

                let mut run = TestRun::new(run_id, framework, effective_task.clone());
                let (tx, rx) = async_channel::unbounded::<RunnerMessage>();
                #[cfg(test)]
                if let Some(override_fn) = &panel.spawn_override {
                    override_fn(&effective_task, framework, &extra_env);
                    run.running = false;
                    run.exit_code = Some(0);
                    panel.push_run(run);
                    panel.selected_id = None;
                    panel.collapsed.clear();
                    panel.has_manual_collapse = false;
                    cx.notify();
                    return None;
                }
                let (process_handle, process_task) =
                    spawn_test_process(effective_task, framework, extra_env, tx);
                run.process = Some(process_handle);

                let pump_panel_weak = cx.weak_entity();
                let pump_on_finished = on_finished.clone();
                let pump_task = cx.spawn_in(window, async move |_, cx| {
                    while let Ok(message) = rx.recv().await {
                        let mut batch = vec![message];
                        while let Ok(more) = rx.try_recv() {
                            batch.push(more);
                            if batch.len() >= 128 {
                                break;
                            }
                        }
                        let mut did_finish = false;
                        let updated = pump_panel_weak.update(cx, |panel, cx| {
                            let Some(run) = panel.runs.iter_mut().find(|r| r.id == run_id) else {
                                return false;
                            };
                            for msg in batch {
                                match msg {
                                    RunnerMessage::Events(events) => {
                                        run.results.apply(&events);
                                    }
                                    RunnerMessage::RawLine {
                                        line,
                                        show_in_fallback,
                                    } => {
                                        if run.raw_log.len() < MAX_RAW_LOG_LINES {
                                            run.raw_log.push(line.clone());
                                        } else if run.raw_log.len() == MAX_RAW_LOG_LINES {
                                            run.raw_log
                                                .push("… raw output truncated …".to_string());
                                        }
                                        if show_in_fallback
                                            && run.fallback_log.len() < MAX_FALLBACK_LOG_LINES
                                        {
                                            run.fallback_log.push(line);
                                        }
                                    }
                                    RunnerMessage::SpawnError(error) => {
                                        if run.raw_log.len() < MAX_RAW_LOG_LINES {
                                            run.raw_log.push(error.clone());
                                        }
                                        run.fallback_log.push(error);
                                        run.running = false;
                                        run.elapsed_ms =
                                            Some(run.started_at.elapsed().as_secs_f64() * 1000.0);
                                        run.results.finish(None);
                                        did_finish = true;
                                    }
                                    RunnerMessage::Finished { exit_code } => {
                                        run.running = false;
                                        run.exit_code = exit_code;
                                        run.elapsed_ms =
                                            Some(run.started_at.elapsed().as_secs_f64() * 1000.0);
                                        run.results.finish(exit_code);
                                        did_finish = true;
                                    }
                                }
                            }
                            if did_finish {
                                if panel.selected_id.is_none() {
                                    panel.selected_id = run
                                        .results
                                        .first_failure_id()
                                        .or_else(|| run.results.roots.first().cloned());
                                }
                                let statuses = collect_gutter_statuses(run.framework, &run.results);
                                if run.framework == TestFramework::JavaScript {
                                    apply_js_gutter_statuses(run, &panel.workspace, cx);
                                } else if !statuses.is_empty()
                                    && let Some(workspace) = panel.workspace.upgrade()
                                {
                                    let editors: Vec<Entity<Editor>> = workspace
                                        .read(cx)
                                        .items_of_type::<Editor>(cx)
                                        .collect();
                                    for editor in editors {
                                        editor.update(cx, |editor, cx| {
                                            editor.apply_test_statuses_by_name(&statuses, cx);
                                        });
                                    }
                                }
                            }
                            cx.notify();
                            true
                        });
                        if !matches!(updated, Ok(true)) {
                            break;
                        }
                        if did_finish && let Some(callback) = pump_on_finished.as_ref() {
                            let snapshot = pump_panel_weak.read_with(cx, |panel, _| {
                                panel
                                    .runs
                                    .iter()
                                    .find(|r| r.id == run_id)
                                    .map(|r| (r.framework, r.base_task.clone(), r.results.clone()))
                            });
                            if let Ok(Some((framework, base_task, results))) = snapshot {
                                let synthetic = TestRun {
                                    id: run_id,
                                    label: base_task.label.clone(),
                                    framework,
                                    base_task,
                                    results,
                                    raw_log: Vec::new(),
                                    fallback_log: Vec::new(),
                                    running: false,
                                    exit_code: None,
                                    started_at: Instant::now(),
                                    elapsed_ms: None,
                                    stop_requested: false,
                                    process: None,
                                    _pump_task: None,
                                };
                                callback(&synthetic, cx);
                            }
                        }
                    }
                });
                run._pump_task = Some(pump_task);

                panel.push_run(run);
                panel.selected_id = None;
                panel.collapsed.clear();
                panel.has_manual_collapse = false;
                cx.notify();

                Some(process_task)
            });

            if started.is_ok() {
                workspace_weak
                    .update_in(cx, |workspace, window, cx| {
                        workspace.focus_panel::<Self>(window, cx);
                    })
                    .ok();
            }

            match started {
                Ok(Some(process_task)) => {
                    let result = process_task.await;
                    result_tx.send(result).ok();
                }
                Ok(None) => {
                    result_tx.send(Some(Ok(ExitStatus::default()))).ok();
                }
                Err(_) => {
                    result_tx.send(None).ok();
                }
            }
        })
        .detach();

        cx.background_spawn(async move { result_rx.await.ok().flatten() })
    }

    fn load_directory_env(
        &self,
        cwd: Option<Arc<Path>>,
        cx: &mut App,
    ) -> Task<Option<HashMap<String, String>>> {
        #[cfg(test)]
        if let Some(resolver) = &self.env_resolver {
            return resolver(&self.project, cwd, cx);
        }
        load_project_env(&self.project, cwd, cx)
    }

    pub fn push_run(&mut self, run: TestRun) {
        self.runs.push(run);
        if self.runs.len() > MAX_RECENT_RUNS {
            let overflow = self.runs.len() - MAX_RECENT_RUNS;
            self.runs.drain(0..overflow);
        }
        self.active_run = Some(self.runs.len() - 1);
    }

    #[cfg(test)]
    pub fn push_finished_results_for_test(
        &mut self,
        framework: TestFramework,
        label: impl Into<String>,
        results: TestResults,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_run_id;
        self.next_run_id += 1;
        let label = label.into();
        let mut run = TestRun::new(
            id,
            framework,
            SpawnInTerminal {
                label,
                command: Some(match framework {
                    TestFramework::Go => "go".to_string(),
                    TestFramework::Cargo => "cargo".to_string(),
                    TestFramework::JavaScript => "jest".to_string(),
                }),
                args: vec!["test".to_string()],
                ..Default::default()
            },
        );
        run.results = results;
        run.running = false;
        run.elapsed_ms = run.results.total_duration_ms();
        self.push_run(run);
        self.selected_id = None;
        cx.notify();
    }

    pub fn rerun(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((task, framework)) = self
            .active_run()
            .map(|run| (run.base_task.clone(), run.framework))
        else {
            return;
        };
        self.start_task(task, framework, window, cx).detach();
    }

    pub fn rerun_failed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(failed_task) = self.active_run().and_then(|run| {
            let failed_paths = run.results.failed_test_paths();
            build_rerun_failed_task(&run.base_task, run.framework, &failed_paths)
                .map(|task| (task, run.framework))
        }) else {
            return;
        };
        self.start_task(failed_task.0, failed_task.1, window, cx)
            .detach();
    }

    /// The expected and actual values of the selected test's failure.
    pub fn selected_comparison(&self) -> Option<Comparison> {
        let node = self
            .active_run()?
            .results
            .get(self.selected_id.as_deref()?)?;
        if node.own != Some(TestStatus::Failed) {
            return None;
        }
        comparison::parse_comparison(&node.output)
    }

    pub fn show_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(comparison) = self.selected_comparison() else {
            return;
        };
        let test_name = self
            .active_run()
            .zip(self.selected_id.as_deref())
            .and_then(|(run, id)| run.results.get(id))
            .map(|node| node.name.clone())
            .unwrap_or_default();
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            comparison::open_comparison(comparison, test_name, project, workspace, cx).await
        })
        .detach_and_log_err(cx);
    }

    fn update_snapshots_task(&self) -> Option<SpawnInTerminal> {
        let run = self.active_run()?;
        if run.running || run.framework != TestFramework::JavaScript {
            return None;
        }
        let (runner, paths) =
            js_tests::snapshot_failures(&run.results, self.selected_id.as_deref()?)?;
        let command = run.base_task.command.as_deref()?;
        let args = js_tests::update_snapshots_args(command, &run.base_task.args, runner, &paths)?;
        let label = format!("Update snapshots: {}", run.label);
        Some(SpawnInTerminal {
            label: label.clone(),
            full_label: label,
            args,
            ..run.base_task.clone()
        })
    }

    pub fn update_snapshots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(task) = self.update_snapshots_task() {
            self.start_task(task, TestFramework::JavaScript, window, cx)
                .detach();
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.active_run_mut() {
            run.stop();
        }
        cx.notify();
    }

    pub fn toggle_show_passed(&mut self, cx: &mut Context<Self>) {
        self.show_passed = !self.show_passed;
        cx.notify();
    }

    pub fn toggle_show_ignored(&mut self, cx: &mut Context<Self>) {
        self.show_ignored = !self.show_ignored;
        cx.notify();
    }

    pub fn toggle_sort_alphabetically(&mut self, cx: &mut Context<Self>) {
        self.sort_mode = if self.sort_mode == TestSortMode::Alphabetical {
            TestSortMode::Default
        } else {
            TestSortMode::Alphabetical
        };
        cx.notify();
    }

    pub fn toggle_sort_by_duration(&mut self, cx: &mut Context<Self>) {
        self.sort_mode = if self.sort_mode == TestSortMode::ByDuration {
            TestSortMode::Default
        } else {
            TestSortMode::ByDuration
        };
        cx.notify();
    }

    pub fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.collapsed.clear();
        self.has_manual_collapse = true;
        cx.notify();
    }

    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let suite_ids: Vec<String> = self
            .active_run()
            .map(|run| {
                run.results
                    .all_nodes()
                    .filter(|node| !node.children.is_empty())
                    .map(|node| node.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        self.collapsed = suite_ids.into_iter().collect();
        self.has_manual_collapse = true;
        cx.notify();
    }

    pub fn toggle_expanded(&mut self, id: &str, cx: &mut Context<Self>) {
        self.has_manual_collapse = true;
        if !self.collapsed.remove(id) {
            self.collapsed.insert(id.to_string());
        }
        cx.notify();
    }

    pub fn select_node(&mut self, id: impl Into<String>, cx: &mut Context<Self>) {
        self.selected_id = Some(id.into());
        cx.notify();
    }

    pub fn cycle_run(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.runs.is_empty() {
            return;
        }
        let current = self.active_run.unwrap_or(self.runs.len() - 1) as isize;
        let len = self.runs.len() as isize;
        let next = (current + delta).rem_euclid(len) as usize;
        self.active_run = Some(next);
        self.selected_id = None;
        self.collapsed.clear();
        cx.notify();
    }

    pub fn visible_rows(&self) -> Vec<VisibleRow> {
        let Some(run) = self.active_run() else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let sort_mode = if self.sort_mode == TestSortMode::ByDuration && run.running {
            TestSortMode::Default
        } else {
            self.sort_mode
        };
        let sorted_roots = self.sorted_ids(&run.results, &run.results.roots, sort_mode);
        for root_id in sorted_roots {
            self.collect_visible_rows(&run.results, &root_id, 0, sort_mode, &mut rows);
        }
        rows
    }

    fn sorted_ids(
        &self,
        results: &TestResults,
        ids: &[String],
        sort_mode: TestSortMode,
    ) -> Vec<String> {
        let mut out = ids.to_vec();
        match sort_mode {
            TestSortMode::Default => {}
            TestSortMode::Alphabetical => {
                out.sort_by(|a, b| {
                    let name_a = results
                        .get(a)
                        .map(|n| n.name.to_lowercase())
                        .unwrap_or_default();
                    let name_b = results
                        .get(b)
                        .map(|n| n.name.to_lowercase())
                        .unwrap_or_default();
                    name_a.cmp(&name_b)
                });
            }
            TestSortMode::ByDuration => {
                out.sort_by(|a, b| {
                    let dur_a = results.node_duration_ms(a).unwrap_or(-1.0);
                    let dur_b = results.node_duration_ms(b).unwrap_or(-1.0);
                    dur_b
                        .partial_cmp(&dur_a)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }
        out
    }

    fn node_matches_filter(&self, results: &TestResults, id: &str) -> bool {
        let Some(node) = results.get(id) else {
            return false;
        };
        if node.children.is_empty() {
            return match node.own {
                Some(TestStatus::Passed) => self.show_passed,
                Some(TestStatus::Skipped) => self.show_ignored,
                _ => true,
            };
        }
        node.children
            .iter()
            .any(|child_id| self.node_matches_filter(results, child_id))
    }

    fn collect_visible_rows(
        &self,
        results: &TestResults,
        id: &str,
        depth: usize,
        sort_mode: TestSortMode,
        out: &mut Vec<VisibleRow>,
    ) {
        let Some(node) = results.get(id) else {
            return;
        };
        if !self.node_matches_filter(results, id) {
            return;
        }
        let is_suite = !node.children.is_empty();
        let status = results.node_status(id);
        let is_expanded = if !is_suite {
            false
        } else if self.has_manual_collapse {
            !self.collapsed.contains(id)
        } else {
            !self.collapsed.contains(id) && (depth == 0 || status == Some(TestStatus::Failed))
        };
        let counts = if is_suite {
            results.node_leaf_counts(id)
        } else {
            Default::default()
        };
        out.push(VisibleRow {
            id: node.id.clone(),
            name: node.name.clone(),
            depth,
            status,
            duration_ms: results.node_duration_ms(id),
            is_suite,
            is_expanded,
            suite_passed: counts.passed,
            suite_total: counts.total,
        });
        if is_suite && is_expanded {
            let children = self.sorted_ids(results, &node.children, sort_mode);
            for child_id in children {
                self.collect_visible_rows(results, &child_id, depth + 1, sort_mode, out);
            }
        }
    }

    pub fn selected_output_lines(&self) -> Vec<String> {
        let Some(run) = self.active_run() else {
            return Vec::new();
        };
        if let Some(selected_id) = &self.selected_id {
            let lines = run.results.node_output(selected_id);
            if !lines.is_empty() {
                return lines;
            }
        }
        if !run.fallback_log.is_empty() {
            return run.fallback_log.clone();
        }
        Vec::new()
    }

    pub fn open_raw_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.active_run() else {
            return;
        };
        if self.project.read(cx).is_remote() {
            return;
        }
        let title = format!("Test Output: {}", run.label);
        let text = if run.raw_log.is_empty() {
            String::new()
        } else {
            run.raw_log.join("\n")
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = self.project.clone();
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer(&text, None, false, cx)
        });
        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(title));
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_multibuffer(multi_buffer, Some(project), window, cx);
            editor.set_read_only(true);
            editor
        });
        workspace.update(cx, |workspace, cx| {
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
        });
    }

    fn export_with_format(
        &mut self,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.active_run() else {
            return;
        };
        if run.running || run.results.is_empty() {
            return;
        }
        let ext = match format {
            ExportFormat::Html => "html",
            ExportFormat::Xml => "xml",
        };
        let sanitized: String = run
            .label
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let suggested = format!("test-results-{sanitized}.{ext}");
        let cwd = run
            .base_task
            .cwd
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let content = export_results(
            format,
            &run.results,
            &ExportInfo {
                name: &run.label,
                cwd: &cwd,
            },
        );
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let rx = workspace.update(cx, |workspace, cx| {
            workspace.prompt_for_new_path(
                DirectoryLister::Project(self.project.clone()),
                Some(suggested),
                window,
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(mut paths)) = rx.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            let result = cx
                .background_spawn(async move { std::fs::write(&path, content).map(|_| path) })
                .await;
            this.update(cx, |panel, cx| {
                if let Some(workspace) = panel.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| match result {
                        Ok(path) => {
                            let id = NotificationId::unique::<TestRunnerPanel>();
                            workspace.show_toast(
                                Toast::new(
                                    id,
                                    format!("Exported test results to {}", path.display()),
                                ),
                                cx,
                            );
                        }
                        Err(error) => {
                            let id = NotificationId::unique::<TestRunnerPanel>();
                            workspace.show_toast(
                                Toast::new(id, format!("Failed to export test results: {error}")),
                                cx,
                            );
                        }
                    });
                }
            })
            .log_err();
        })
        .detach();
    }

    fn jump_to_node(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.active_run() else {
            return;
        };
        let Some(node) = run.results.get(id) else {
            return;
        };
        let framework = run.framework;
        let cwd = run.base_task.cwd.clone();
        let node_path = node.path.clone();
        let location = node.location.clone();
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let workspace_weak = workspace.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let resolved = cx
                .background_spawn(async move {
                    resolve_test_location(framework, cwd.as_deref(), &node_path, location.as_ref())
                })
                .await;
            let Some(resolved) = resolved else {
                return;
            };
            open_abs_path_at_location(workspace_weak, resolved, cx).await;
        })
        .detach();
    }

    fn jump_to_link(&mut self, link: OutputLink, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.active_run().and_then(|run| run.base_task.cwd.clone());
        let project_roots: Vec<PathBuf> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect();
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let workspace_weak = workspace.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let resolved = cx
                .background_spawn(async move {
                    resolve_link_path(&link.path, cwd.as_deref(), &project_roots).map(|path| {
                        ResolvedLocation {
                            path,
                            line: link.line,
                            col: link.col.unwrap_or(1),
                        }
                    })
                })
                .await;
            let Some(resolved) = resolved else {
                return;
            };
            open_abs_path_at_location(workspace_weak, resolved, cx).await;
        })
        .detach();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let current_idx = self
            .selected_id
            .as_deref()
            .and_then(|selected| rows.iter().position(|row| row.id == selected));
        match key {
            "down" => {
                let next = current_idx
                    .map(|idx| (idx + 1).min(rows.len() - 1))
                    .unwrap_or(0);
                if let Some(row) = rows.get(next) {
                    self.selected_id = Some(row.id.clone());
                    cx.notify();
                }
            }
            "up" => {
                let prev = current_idx.map(|idx| idx.saturating_sub(1)).unwrap_or(0);
                if let Some(row) = rows.get(prev) {
                    self.selected_id = Some(row.id.clone());
                    cx.notify();
                }
            }
            "left" => {
                if let Some(idx) = current_idx
                    && let Some(row) = rows.get(idx)
                    && row.is_suite
                    && row.is_expanded
                {
                    let id = row.id.clone();
                    self.toggle_expanded(&id, cx);
                }
            }
            "right" => {
                if let Some(idx) = current_idx
                    && let Some(row) = rows.get(idx)
                    && row.is_suite
                    && !row.is_expanded
                {
                    let id = row.id.clone();
                    self.toggle_expanded(&id, cx);
                }
            }
            "enter" => {
                if let Some(id) = self.selected_id.clone() {
                    self.jump_to_node(&id, window, cx);
                }
            }
            _ => {}
        }
    }

    fn render_status_icon(status: Option<TestStatus>, cx: &App) -> impl IntoElement {
        let status_colors = cx.theme().status();
        match status {
            Some(TestStatus::Passed) => Icon::new(IconName::Check)
                .size(IconSize::XSmall)
                .color(Color::Custom(status_colors.success)),
            Some(TestStatus::Failed) => Icon::new(IconName::XCircle)
                .size(IconSize::XSmall)
                .color(Color::Custom(status_colors.error)),
            Some(TestStatus::Skipped) => Icon::new(IconName::Dash)
                .size(IconSize::XSmall)
                .color(Color::Custom(status_colors.ignored)),
            Some(TestStatus::Running) => Icon::new(IconName::LoadCircle)
                .size(IconSize::XSmall)
                .color(Color::Accent),
            None => Icon::new(IconName::Circle)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let status_colors = cx.theme().status();
        let run = self.active_run();
        let is_running = run.is_some_and(|r| r.running);
        let has_run = run.is_some();
        let has_failed = run.is_some_and(|r| r.results.counts().failed > 0);
        let can_export = run.is_some_and(|r| !r.running && !r.results.is_empty());
        let run_count = self.runs.len();
        let run_index = self.active_run.unwrap_or(0);
        let panel_entity = cx.entity();

        h_flex()
            .id("test-runner-toolbar")
            .flex_none()
            .w_full()
            .h(px(30.0))
            .px_1p5()
            .gap_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.toolbar_background)
            .child(
                IconButton::new("test-rerun", IconName::Rerun)
                    .icon_size(IconSize::Small)
                    .disabled(!has_run)
                    .tooltip(Tooltip::text("Rerun"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.rerun(window, cx);
                    })),
            )
            .child(
                IconButton::new("test-rerun-failed", IconName::HistoryRerun)
                    .icon_size(IconSize::Small)
                    .disabled(is_running || !has_failed)
                    .tooltip(Tooltip::text("Rerun Failed"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.rerun_failed(window, cx);
                    })),
            )
            .child(
                IconButton::new("test-stop", IconName::Stop)
                    .icon_size(IconSize::Small)
                    .disabled(!is_running)
                    .icon_color(if is_running {
                        Color::Custom(status_colors.error)
                    } else {
                        Color::Muted
                    })
                    .tooltip(Tooltip::text("Stop"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.stop(cx);
                    })),
            )
            .child(
                div()
                    .w(px(1.0))
                    .h(px(16.0))
                    .mx_0p5()
                    .bg(colors.border_variant),
            )
            .child(
                IconButton::new("test-show-passed", IconName::Check)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.show_passed)
                    .icon_color(if self.show_passed {
                        Color::Custom(status_colors.success)
                    } else {
                        Color::Muted
                    })
                    .tooltip(Tooltip::text("Show Passed"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.toggle_show_passed(cx);
                    })),
            )
            .child(
                IconButton::new("test-show-ignored", IconName::Dash)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.show_ignored)
                    .icon_color(if self.show_ignored {
                        Color::Custom(status_colors.ignored)
                    } else {
                        Color::Muted
                    })
                    .tooltip(Tooltip::text("Show Ignored"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.toggle_show_ignored(cx);
                    })),
            )
            .child(
                div()
                    .w(px(1.0))
                    .h(px(16.0))
                    .mx_0p5()
                    .bg(colors.border_variant),
            )
            .child(
                IconButton::new("test-sort-alpha", IconName::ArrowDown)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.sort_mode == TestSortMode::Alphabetical)
                    .tooltip(Tooltip::text("Sort Alphabetically"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.toggle_sort_alphabetically(cx);
                    })),
            )
            .child(
                IconButton::new("test-sort-duration", IconName::Clock)
                    .icon_size(IconSize::Small)
                    .disabled(is_running)
                    .toggle_state(self.sort_mode == TestSortMode::ByDuration)
                    .tooltip(Tooltip::text("Sort by Duration"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.toggle_sort_by_duration(cx);
                    })),
            )
            .child(
                div()
                    .w(px(1.0))
                    .h(px(16.0))
                    .mx_0p5()
                    .bg(colors.border_variant),
            )
            .child(
                IconButton::new("test-expand-all", IconName::ExpandVertical)
                    .icon_size(IconSize::Small)
                    .disabled(!has_run)
                    .tooltip(Tooltip::text("Expand All"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.expand_all(cx);
                    })),
            )
            .child(
                IconButton::new("test-collapse-all", IconName::ListCollapse)
                    .icon_size(IconSize::Small)
                    .disabled(!has_run)
                    .tooltip(Tooltip::text("Collapse All"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.collapse_all(cx);
                    })),
            )
            .child(div().flex_1())
            .when(run_count > 1, |this| {
                this.child(
                    h_flex()
                        .gap_0p5()
                        .child(
                            IconButton::new("test-prev-run", IconName::ChevronLeft)
                                .icon_size(IconSize::XSmall)
                                .tooltip(Tooltip::text("Previous Run"))
                                .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                    this.cycle_run(-1, cx);
                                })),
                        )
                        .child(
                            Label::new(format!("{}/{}", run_index + 1, run_count))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            IconButton::new("test-next-run", IconName::ChevronRight)
                                .icon_size(IconSize::XSmall)
                                .tooltip(Tooltip::text("Next Run"))
                                .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                    this.cycle_run(1, cx);
                                })),
                        ),
                )
            })
            .child(
                IconButton::new("test-open-raw-output", IconName::Terminal)
                    .icon_size(IconSize::Small)
                    .disabled(!has_run)
                    .tooltip(Tooltip::text("Open Raw Output"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_raw_output(window, cx);
                    })),
            )
            .child(
                PopoverMenu::new("test-export-menu")
                    .trigger_with_tooltip(
                        IconButton::new("test-export", IconName::Download)
                            .icon_size(IconSize::Small)
                            .disabled(!can_export),
                        Tooltip::text("Export Test Results…"),
                    )
                    .menu(move |window, cx| {
                        let panel_for_html = panel_entity.clone();
                        let panel_for_xml = panel_entity.clone();
                        Some(ContextMenu::build(window, cx, move |menu, _, _| {
                            menu.entry("Export as HTML…", None, {
                                let panel = panel_for_html.clone();
                                move |window, cx| {
                                    panel.update(cx, |this, cx| {
                                        this.export_with_format(ExportFormat::Html, window, cx);
                                    });
                                }
                            })
                            .entry("Export as XML…", None, {
                                let panel = panel_for_xml;
                                move |window, cx| {
                                    panel.update(cx, |this, cx| {
                                        this.export_with_format(ExportFormat::Xml, window, cx);
                                    });
                                }
                            })
                        }))
                    }),
            )
    }

    fn render_summary_bar(&self, cx: &App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let status_colors = cx.theme().status();
        let run = self.active_run();
        let (summary_text, overall_status, passed_frac, failed_frac, skipped_frac) = match run {
            Some(run) => {
                let counts = run.results.counts();
                let status = if run.running {
                    Some(TestStatus::Running)
                } else if counts.failed > 0 {
                    Some(TestStatus::Failed)
                } else if counts.passed > 0 {
                    Some(TestStatus::Passed)
                } else if counts.skipped > 0 {
                    Some(TestStatus::Skipped)
                } else {
                    None
                };
                let denom = counts.total.max(1) as f32;
                let passed = counts.passed as f32 / denom;
                let failed = counts.failed as f32 / denom;
                let skipped = counts.skipped as f32 / denom;
                (run.summary_text(), status, passed, failed, skipped)
            }
            None => ("No tests run yet".to_string(), None, 0.0, 0.0, 0.0),
        };

        v_flex()
            .flex_none()
            .w_full()
            .border_b_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .w_full()
                    .h(px(26.0))
                    .px_2()
                    .gap_1p5()
                    .child(Self::render_status_icon(overall_status, cx))
                    .child(Label::new(summary_text).size(LabelSize::Small).color(
                        match overall_status {
                            Some(TestStatus::Failed) => Color::Custom(status_colors.error),
                            Some(TestStatus::Passed) => Color::Custom(status_colors.success),
                            _ => Color::Muted,
                        },
                    ))
                    .when_some(run, |this, run| {
                        this.child(div().flex_1()).child(
                            Label::new(run.label.clone())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .h(px(3.0))
                    .bg(colors.element_background)
                    .when(passed_frac > 0.0, |this| {
                        this.child(
                            div()
                                .h_full()
                                .w(relative(passed_frac))
                                .bg(status_colors.success),
                        )
                    })
                    .when(failed_frac > 0.0, |this| {
                        this.child(
                            div()
                                .h_full()
                                .w(relative(failed_frac))
                                .bg(status_colors.error),
                        )
                    })
                    .when(skipped_frac > 0.0, |this| {
                        this.child(
                            div()
                                .h_full()
                                .w(relative(skipped_frac))
                                .bg(status_colors.ignored),
                        )
                    })
                    .when(
                        overall_status == Some(TestStatus::Running)
                            && passed_frac == 0.0
                            && failed_frac == 0.0
                            && skipped_frac == 0.0,
                        |this| this.child(div().h_full().w_full().bg(colors.text_accent)),
                    ),
            )
    }

    fn render_tree_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let rows = self.visible_rows();
        let has_run = self.active_run().is_some();
        let is_running = self.active_run().is_some_and(|r| r.running);
        let is_empty_results = self.active_run().is_none_or(|r| r.results.is_empty());

        div()
            .id("test-runner-tree-pane")
            .w(relative(0.45))
            .min_w(px(180.0))
            .h_full()
            .border_r_1()
            .border_color(colors.border)
            .overflow_y_scroll()
            .track_scroll(&self.tree_scroll_handle)
            .child(if rows.is_empty() {
                div()
                    .p_3()
                    .child(
                        Label::new(if !has_run {
                            "Run a Go, Cargo, Jest or Vitest test to see results here."
                        } else if is_running {
                            "Waiting for test results…"
                        } else if is_empty_results {
                            "No test results"
                        } else {
                            "All tests are hidden by current filters"
                        })
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .py_0p5()
                    .children(rows.into_iter().enumerate().map(|(row_ix, row)| {
                        let is_selected = self.selected_id.as_deref() == Some(row.id.as_str());
                        let id_for_select = row.id.clone();
                        let id_for_toggle = row.id.clone();
                        let id_for_jump = row.id.clone();
                        let indent = px(8.0 + (row.depth as f32) * 16.0);
                        let duration_label = row.duration_ms.map(format_duration);
                        let count_label = (row.is_suite && row.suite_total > 0)
                            .then(|| format!("{}/{}", row.suite_passed, row.suite_total));
                        let name_color = match row.status {
                            Some(TestStatus::Skipped) => Color::Muted,
                            _ => Color::Default,
                        };
                        let name_weight = if row.is_suite {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        };

                        h_flex()
                            .id(("test-row", row_ix))
                            .w_full()
                            .h(px(24.0))
                            .pl(indent)
                            .pr_2()
                            .gap_1()
                            .when(is_selected, |this| this.bg(colors.element_selected))
                            .hover(|style| {
                                if is_selected {
                                    style
                                } else {
                                    style.bg(colors.ghost_element_hover)
                                }
                            })
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.select_node(id_for_select.clone(), cx);
                                if event.click_count() >= 2 {
                                    this.jump_to_node(&id_for_jump, window, cx);
                                }
                            }))
                            .child(if row.is_suite {
                                div()
                                    .id(("test-chevron", row_ix))
                                    .flex_none()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _window, cx| {
                                            cx.stop_propagation();
                                            this.toggle_expanded(&id_for_toggle, cx);
                                        },
                                    ))
                                    .child(
                                        Icon::new(if row.is_expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                    )
                                    .into_any_element()
                            } else {
                                div().flex_none().w(px(16.0)).into_any_element()
                            })
                            .child(Self::render_status_icon(row.status, cx))
                            .child(
                                div().flex_1().min_w_0().overflow_hidden().child(
                                    Label::new(row.name)
                                        .size(LabelSize::Small)
                                        .weight(name_weight)
                                        .color(name_color)
                                        .single_line(),
                                ),
                            )
                            .when_some(count_label, |this, label| {
                                this.child(
                                    Label::new(label)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            })
                            .when_some(duration_label, |this, label| {
                                this.child(
                                    Label::new(label)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            })
                    }))
                    .into_any_element()
            })
    }

    fn render_failure_actions(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let has_diff = self.selected_comparison().is_some();
        let can_update = self.update_snapshots_task().is_some();
        if !has_diff && !can_update {
            return None;
        }
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px_2()
                .py_1()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().colors().border)
                .when(has_diff, |this| {
                    this.child(
                        Button::new("test-show-diff", "Show Diff")
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.show_diff(window, cx);
                            })),
                    )
                })
                .when(can_update, |this| {
                    this.child(
                        Button::new("test-update-snapshots", "Update Snapshot")
                            .label_size(LabelSize::Small)
                            .tooltip(Tooltip::text(
                                "Rerun these tests and save what they produce as the snapshots",
                            ))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.update_snapshots(window, cx);
                            })),
                    )
                }),
        )
    }

    fn render_output_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let lines = self.selected_output_lines();
        let has_selection = self.selected_id.is_some();
        let buffer_font = theme_settings::ThemeSettings::get_global(cx)
            .buffer_font
            .family
            .clone();

        div()
            .id("test-runner-output-pane")
            .flex_1()
            .min_h_0()
            .w_full()
            .p_2()
            .bg(colors.editor_background)
            .overflow_y_scroll()
            .track_scroll(&self.output_scroll_handle)
            .font_family(buffer_font)
            .text_size(px(12.0))
            .child(if lines.is_empty() {
                Label::new(if has_selection {
                    "No output"
                } else {
                    "Select a test to see its output"
                })
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .gap_0p5()
                    .children(lines.into_iter().enumerate().map(|(line_ix, line)| {
                        let links = parse_output_links(&line);
                        if links.is_empty() {
                            return div()
                                .w_full()
                                .text_color(colors.text)
                                .child(line)
                                .into_any_element();
                        }
                        let mut segments = Vec::new();
                        let mut cursor = 0usize;
                        for (link_ix, link) in links.into_iter().enumerate() {
                            if link.start > cursor
                                && let Some(prefix) = line.get(cursor..link.start)
                            {
                                segments.push(
                                    div()
                                        .flex_none()
                                        .text_color(colors.text)
                                        .child(prefix.to_string())
                                        .into_any_element(),
                                );
                            }
                            let link_text = line
                                .get(link.start..link.end)
                                .unwrap_or_default()
                                .to_string();
                            let next_cursor = link.end;
                            segments.push(
                                div()
                                    .id(("output-link", line_ix * 100 + link_ix))
                                    .flex_none()
                                    .cursor_pointer()
                                    .text_color(colors.text_accent)
                                    .hover(|style| style.underline())
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.jump_to_link(link.clone(), window, cx);
                                        },
                                    ))
                                    .child(link_text)
                                    .into_any_element(),
                            );
                            cursor = next_cursor;
                        }
                        if cursor < line.len()
                            && let Some(suffix) = line.get(cursor..)
                        {
                            segments.push(
                                div()
                                    .flex_none()
                                    .text_color(colors.text)
                                    .child(suffix.to_string())
                                    .into_any_element(),
                            );
                        }
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .children(segments)
                            .into_any_element()
                    }))
                    .into_any_element()
            })
    }
}

fn resolve_task_cwd(task_cwd: Option<&Path>, project: &Project, cx: &App) -> Option<Arc<Path>> {
    if let Some(cwd) = task_cwd {
        let cwd = cwd.to_string_lossy();
        let tilde_substituted = shellexpand::tilde(&cwd);
        Some(Arc::from(Path::new(tilde_substituted.as_ref())))
    } else {
        project.active_project_directory(cx)
    }
}

fn load_project_env(
    project: &Entity<Project>,
    cwd: Option<Arc<Path>>,
    cx: &mut App,
) -> Task<Option<HashMap<String, String>>> {
    let Some(cwd) = cwd else {
        return Task::ready(None);
    };
    let shell = Shell::Program(util::get_system_shell());
    let environment = project.read(cx).environment().clone();
    let env_task = environment.update(cx, |project_env, cx| {
        project_env.local_directory_environment(&shell, cwd, cx)
    });
    cx.background_spawn(env_task)
}

fn apply_js_gutter_statuses(run: &TestRun, workspace: &WeakEntity<Workspace>, cx: &mut App) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    let editors: Vec<Entity<Editor>> = workspace.read(cx).items_of_type::<Editor>(cx).collect();
    for editor in editors {
        let path = editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| Some(buffer.read(cx).file()?.as_local()?.abs_path(cx)));
        let Some(path) = path else {
            continue;
        };
        let statuses = js_tests::file_statuses(&run.results, run.base_task.cwd.as_deref(), &path);
        if statuses.is_empty() {
            continue;
        }
        editor.update(cx, |editor, cx| {
            editor.apply_test_statuses_by_titles(
                |names| match js_tests::status_of(&statuses, names)? {
                    TestStatus::Passed => Some(RunnableTaskStatus::Passed),
                    TestStatus::Failed => Some(RunnableTaskStatus::Failed),
                    TestStatus::Running | TestStatus::Skipped => None,
                },
                cx,
            );
        });
    }
}

fn collect_gutter_statuses(
    framework: TestFramework,
    results: &TestResults,
) -> HashMap<String, RunnableTaskStatus> {
    let mut out = HashMap::default();
    for node in results.all_nodes() {
        let status = match framework {
            TestFramework::Go => {
                if node.path.len() < 2 {
                    continue;
                }
                node.own.or_else(|| results.node_status(&node.id))
            }
            TestFramework::JavaScript => return out,
            TestFramework::Cargo => {
                if !node.is_leaf() {
                    continue;
                }
                node.own
            }
        };
        let Some(status) = status else {
            continue;
        };
        let mapped = match status {
            TestStatus::Passed => RunnableTaskStatus::Passed,
            TestStatus::Failed => RunnableTaskStatus::Failed,
            TestStatus::Running => RunnableTaskStatus::Running,
            TestStatus::Skipped => continue,
        };
        let name = match framework {
            TestFramework::Go => node.path[1..].join("/"),
            TestFramework::Cargo | TestFramework::JavaScript => node.name.clone(),
        };
        out.entry(name)
            .and_modify(|existing| {
                if *existing != RunnableTaskStatus::Failed && mapped == RunnableTaskStatus::Failed {
                    *existing = RunnableTaskStatus::Failed;
                }
            })
            .or_insert(mapped);
    }
    out
}

async fn open_abs_path_at_location(
    workspace: WeakEntity<Workspace>,
    resolved: ResolvedLocation,
    cx: &mut AsyncWindowContext,
) {
    let open_task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_abs_path(
            resolved.path.clone(),
            OpenOptions {
                focus: Some(true),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    let Ok(open_task) = open_task else {
        return;
    };
    let Ok(item) = open_task.await else {
        return;
    };
    if let Some(editor) = item.downcast::<Editor>() {
        let point = Point::new(
            resolved.line.saturating_sub(1),
            resolved.col.saturating_sub(1),
        );
        editor
            .downgrade()
            .update_in(cx, |editor, window, cx| {
                editor.go_to_singleton_buffer_point(point, window, cx);
            })
            .log_err();
    }
}

impl Focusable for TestRunnerPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for TestRunnerPanel {}

impl Render for TestRunnerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .id("test-runner-panel")
            .key_context("TestRunnerPanel")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_action(cx.listener(|this, _: &Rerun, window, cx| this.rerun(window, cx)))
            .on_action(
                cx.listener(|this, _: &RerunFailed, window, cx| this.rerun_failed(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Stop, _window, cx| this.stop(cx)))
            .on_action(
                cx.listener(|this, _: &ToggleShowPassed, _window, cx| this.toggle_show_passed(cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleShowIgnored, _window, cx| {
                    this.toggle_show_ignored(cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ExpandAll, _window, cx| this.expand_all(cx)))
            .on_action(cx.listener(|this, _: &CollapseAll, _window, cx| this.collapse_all(cx)))
            .on_action(cx.listener(|this, _: &ExportHtml, window, cx| {
                this.export_with_format(ExportFormat::Html, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExportXml, window, cx| {
                this.export_with_format(ExportFormat::Xml, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &OpenRawOutput, window, cx| this.open_raw_output(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowDiff, window, cx| this.show_diff(window, cx)))
            .on_action(cx.listener(|this, _: &UpdateSnapshots, window, cx| {
                this.update_snapshots(window, cx)
            }))
            .size_full()
            .bg(colors.panel_background)
            .child(self.render_toolbar(cx))
            .child(self.render_summary_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_tree_pane(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(200.0))
                            .h_full()
                            .children(self.render_failure_actions(cx))
                            .child(self.render_output_pane(cx)),
                    ),
            )
    }
}

impl Panel for TestRunnerPanel {
    fn persistent_name() -> &'static str {
        TEST_RUNNER_PANEL_KEY
    }

    fn panel_key() -> &'static str {
        "test_runner_panel"
    }

    fn tool_window() -> workspace::dock::ToolWindow {
        workspace::dock::ToolWindow::new("Test Results", IconName::CheckDouble, 5.).on_use()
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

    fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
        self.active = active;
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::CheckDouble)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Test Results")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn activation_priority(&self) -> u32 {
        14
    }
}

pub struct WorkspaceTestRunnerProvider {
    workspace: WeakEntity<Workspace>,
}

impl workspace::TestRunnerProvider for WorkspaceTestRunnerProvider {
    fn try_run(
        &self,
        task: &SpawnInTerminal,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Task<Option<Result<ExitStatus>>>> {
        let framework = classify_test_task(task);
        let package_script = task
            .command
            .as_deref()
            .filter(|_| framework.is_none())
            .and_then(|command| js_tests::js_launch(command, &task.args))
            .and_then(|launch| match launch {
                JsLaunch::PackageScript(script) => Some(script),
                JsLaunch::Runner(_) => None,
            });
        if framework.is_none() && package_script.is_none() {
            return None;
        }
        let workspace = self.workspace.upgrade()?;
        if workspace.read(cx).project().read(cx).is_remote() {
            log::debug!(
                "TestRunnerProvider: skipping remote project for test task {:?}",
                task.label
            );
            return None;
        }
        let panel = workspace.read(cx).panel::<TestRunnerPanel>(cx)?;
        if let Some(framework) = framework {
            let task = task.clone();
            return Some(panel.update(cx, |panel, cx| {
                panel.start_task(task, framework, window, cx)
            }));
        }
        Some(run_package_script(
            task.clone(),
            package_script?,
            panel,
            workspace,
            window,
            cx,
        ))
    }
}

/// Runs a script of `package.json`: in the test panel if it starts Jest or Vitest, else in the
/// terminal.
fn run_package_script(
    task: SpawnInTerminal,
    script: String,
    panel: Entity<TestRunnerPanel>,
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Option<Result<ExitStatus>>> {
    let project = workspace.read(cx).project().clone();
    let cwd = resolve_task_cwd(task.cwd.as_deref(), project.read(cx), cx);
    let file_system = project.read(cx).fs().clone();
    let (result_tx, result_rx) = oneshot::channel();
    window
        .spawn(cx, async move |cx| {
            let package_json = match cwd {
                Some(cwd) => file_system.load(&cwd.join("package.json")).await.ok(),
                None => None,
            };
            let test_task = package_json
                .and_then(|package_json| js_tests::package_script_text(&package_json, &script))
                .and_then(|text| js_tests::script_task(&task, &text));
            let run = match test_task {
                Some(task) => panel.update_in(cx, |panel, window, cx| {
                    panel.start_task(task, TestFramework::JavaScript, window, cx)
                }),
                None => workspace.update_in(cx, |workspace, window, cx| {
                    workspace.spawn_in_terminal(task, window, cx)
                }),
            };
            let result = match run {
                Ok(run) => run.await,
                Err(error) => Some(Err(error)),
            };
            // The receiver is gone when nobody waits for the task anymore.
            result_tx.send(result).ok();
        })
        .detach();
    cx.background_spawn(async move { result_rx.await.ok().flatten() })
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        let weak_workspace = cx.weak_entity();
        workspace.set_test_runner_provider(WorkspaceTestRunnerProvider {
            workspace: weak_workspace,
        });
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<TestRunnerPanel>(window, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TestEvent;
    use gpui::{TestAppContext, VisualTestContext};
    use project::FakeFs;
    use serde_json::json;
    use settings::SettingsStore;

    async fn create_panel(
        cx: &mut TestAppContext,
    ) -> (Entity<TestRunnerPanel>, gpui::AnyWindowHandle) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree("/project", json!({ "main_test.go": "package main\n" }))
            .await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let panel = cx.new(|cx| TestRunnerPanel::new(workspace.downgrade(), project, cx));
        let handle = cx.window_handle();
        (panel, handle)
    }

    fn sample_results() -> TestResults {
        let mut results = TestResults::new();
        results.apply(&[
            TestEvent::Result {
                path: vec!["pkg".into(), "TestZulu".into()],
                status: TestStatus::Passed,
                duration_ms: Some(15.0),
            },
            TestEvent::Result {
                path: vec!["pkg".into(), "TestAlpha".into()],
                status: TestStatus::Failed,
                duration_ms: Some(80.0),
            },
            TestEvent::Output {
                path: vec!["pkg".into(), "TestAlpha".into()],
                line: "main_test.go:12: expected 1 got 2".into(),
                failure: true,
            },
            TestEvent::Result {
                path: vec!["pkg".into(), "TestBeta".into()],
                status: TestStatus::Skipped,
                duration_ms: Some(0.0),
            },
        ]);
        results.finish(Some(1));
        results
    }

    #[gpui::test]
    async fn test_tree_filtering_sorting_and_selection(cx: &mut TestAppContext) {
        let (panel, window) = create_panel(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        panel.update(cx, |panel, cx| {
            panel.push_finished_results_for_test(
                TestFramework::Go,
                "go test ./...",
                sample_results(),
                cx,
            );
            let rows = panel.visible_rows();
            assert_eq!(rows.len(), 4);
            assert_eq!(rows[0].name, "pkg");
            assert_eq!(rows[0].suite_passed, 1);
            assert_eq!(rows[0].suite_total, 3);
            assert_eq!(
                panel.active_run().map(TestRun::summary_text).as_deref(),
                Some("Tests failed: 1, passed: 1, ignored: 1 of 3 tests – 95 ms")
            );

            panel.toggle_show_passed(cx);
            assert!(
                !panel
                    .visible_rows()
                    .iter()
                    .any(|row| row.name == "TestZulu")
            );

            panel.toggle_show_ignored(cx);
            let only_failed = panel.visible_rows();
            assert_eq!(only_failed.len(), 2);
            assert_eq!(only_failed[1].name, "TestAlpha");

            panel.toggle_show_passed(cx);
            panel.toggle_show_ignored(cx);
            panel.toggle_sort_alphabetically(cx);
            let alpha_names: Vec<_> = panel
                .visible_rows()
                .into_iter()
                .skip(1)
                .map(|r| r.name)
                .collect();
            assert_eq!(alpha_names, vec!["TestAlpha", "TestBeta", "TestZulu"]);

            panel.toggle_sort_by_duration(cx);
            let dur_names: Vec<_> = panel
                .visible_rows()
                .into_iter()
                .skip(1)
                .map(|r| r.name)
                .collect();
            assert_eq!(dur_names, vec!["TestAlpha", "TestZulu", "TestBeta"]);

            let alpha_id = TestResults::node_id(&["pkg".into(), "TestAlpha".into()]);
            panel.select_node(alpha_id, cx);
            assert_eq!(
                panel.selected_output_lines(),
                vec!["main_test.go:12: expected 1 got 2"]
            );

            panel.collapse_all(cx);
            assert_eq!(panel.visible_rows().len(), 1);
            panel.expand_all(cx);
            assert_eq!(panel.visible_rows().len(), 4);
        });
    }

    #[gpui::test]
    async fn test_keeps_at_most_five_recent_runs(cx: &mut TestAppContext) {
        let (panel, window) = create_panel(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        panel.update(cx, |panel, cx| {
            for idx in 0..8 {
                panel.push_finished_results_for_test(
                    TestFramework::Go,
                    format!("run-{idx}"),
                    sample_results(),
                    cx,
                );
            }
            assert_eq!(panel.runs_len(), MAX_RECENT_RUNS);
            assert_eq!(panel.active_run().map(|r| r.label.as_str()), Some("run-7"));
        });
    }

    #[test]
    fn resolves_go_and_rust_test_functions_in_package_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let go_file = dir.path().join("math_test.go");
        std::fs::write(
            &go_file,
            "package math\n\nfunc TestAdd(t *testing.T) {\n\t// ok\n}\n",
        )
        .expect("write go file");
        let resolved_go = resolve_test_location(
            TestFramework::Go,
            Some(dir.path()),
            &["example.com/math".into(), "TestAdd".into()],
            None,
        )
        .expect("resolve go test");
        assert_eq!(resolved_go.path, go_file);
        assert_eq!(resolved_go.line, 3);

        let rs_file = dir.path().join("lib.rs");
        std::fs::write(&rs_file, "#[test]\nfn my_rust_test() {}\n").expect("write rs file");
        let resolved_rs = resolve_test_location(
            TestFramework::Cargo,
            Some(dir.path()),
            &["src/lib.rs (demo)".into(), "my_rust_test".into()],
            None,
        )
        .expect("resolve rust test");
        assert_eq!(resolved_rs.path, rs_file);
        assert_eq!(resolved_rs.line, 2);
    }

    #[test]
    fn collects_gutter_statuses_with_sticky_failures() {
        let mut results = TestResults::new();
        results.apply(&[
            TestEvent::Result {
                path: vec!["pkg".into(), "TestMath".into(), "add".into()],
                status: TestStatus::Passed,
                duration_ms: Some(1.0),
            },
            TestEvent::Result {
                path: vec!["pkg".into(), "TestMath".into(), "sub".into()],
                status: TestStatus::Failed,
                duration_ms: Some(2.0),
            },
            TestEvent::Result {
                path: vec!["pkg".into(), "TestOk".into()],
                status: TestStatus::Passed,
                duration_ms: Some(1.0),
            },
        ]);
        let statuses = collect_gutter_statuses(TestFramework::Go, &results);
        assert_eq!(statuses.get("TestMath"), Some(&RunnableTaskStatus::Failed));
        assert_eq!(statuses.get("TestOk"), Some(&RunnableTaskStatus::Passed));
    }

    async fn create_panel_with_workspace(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<Project>,
        Entity<TestRunnerPanel>,
        gpui::AnyWindowHandle,
    ) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree("/project", json!({ "main_test.go": "package main\n" }))
            .await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let panel = cx.new(|cx| TestRunnerPanel::new(workspace.downgrade(), project.clone(), cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
        });
        let handle = cx.window_handle();
        (workspace, project, panel, handle)
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_env_from_project_reaches_child_and_task_env_overrides(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;

        let (workspace, _project, panel, window) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("cargo");
        std::fs::write(
            &script_path,
            r#"#!/bin/sh
echo "running 1 test"
echo "PROJECT_ONLY=$PROJECT_ONLY"
echo "SETTINGS_OVERRIDE=$SETTINGS_OVERRIDE"
echo "TASK_OVERRIDE=$TASK_OVERRIDE"
echo "test env_check ... ok"
echo "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
"#,
        )
        .expect("write script");
        let mut perms = std::fs::metadata(&script_path)
            .expect("metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).expect("chmod");

        cx.update(|_window, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store
                    .set_user_settings(
                        r#"{"terminal":{"env":{"SETTINGS_OVERRIDE":"from_settings","TASK_OVERRIDE":"from_settings"}}}"#,
                        cx,
                    )
                    .expect("set terminal env settings");
            });
        });

        let expected_cwd = dir.path().to_path_buf();
        let observed_cwd = Arc::new(parking_lot::Mutex::new(None));
        let observed_cwd_clone = observed_cwd.clone();
        let captured_spawn = Arc::new(parking_lot::Mutex::new(None));
        let captured_spawn_clone = captured_spawn.clone();
        panel.update(cx, |panel, _| {
            panel.set_env_resolver_for_test(move |_project, cwd, _cx| {
                *observed_cwd_clone.lock() = cwd.map(|p| p.to_path_buf());
                let mut env = HashMap::default();
                env.insert("PROJECT_ONLY".to_string(), "from_project".to_string());
                env.insert("SETTINGS_OVERRIDE".to_string(), "from_project".to_string());
                env.insert("TASK_OVERRIDE".to_string(), "from_project".to_string());
                Task::ready(Some(env))
            });
            panel.set_spawn_override_for_test(move |task, framework, extra_env| {
                *captured_spawn_clone.lock() = Some((task.clone(), framework, extra_env.clone()));
            });
        });

        let mut task_env = HashMap::default();
        task_env.insert("TASK_OVERRIDE".to_string(), "from_task".to_string());

        let task = SpawnInTerminal {
            label: "cargo test".to_string(),
            full_label: "cargo test".to_string(),
            command: Some(script_path.to_string_lossy().into_owned()),
            args: vec!["test".to_string()],
            env: task_env,
            cwd: Some(expected_cwd.clone()),
            ..Default::default()
        };

        let _status_task = workspace.update_in(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.start_task(task, TestFramework::Cargo, window, cx)
            })
        });
        cx.run_until_parked();

        assert_eq!(*observed_cwd.lock(), Some(expected_cwd));
        let (effective_task, framework, extra_env) = captured_spawn
            .lock()
            .take()
            .expect("start_task should spawn test process");

        assert_eq!(
            extra_env.get("PROJECT_ONLY").map(String::as_str),
            Some("from_project")
        );
        assert_eq!(
            extra_env.get("SETTINGS_OVERRIDE").map(String::as_str),
            Some("from_settings")
        );
        assert_eq!(
            effective_task.env.get("TASK_OVERRIDE").map(String::as_str),
            Some("from_task")
        );

        let (tx, rx) = async_channel::unbounded();
        let (_handle, process_task) = spawn_test_process(effective_task, framework, extra_env, tx);
        let (status, raw_log) = smol::block_on(async {
            let status = process_task.await;
            let mut raw_log = Vec::new();
            while let Ok(message) = rx.try_recv() {
                if let RunnerMessage::RawLine { line, .. } = message {
                    raw_log.push(line);
                }
            }
            (status, raw_log)
        });
        assert!(status.expect("exit result").expect("exit ok").success());
        assert!(
            raw_log
                .iter()
                .any(|line| line == "PROJECT_ONLY=from_project"),
            "missing PROJECT_ONLY in {raw_log:?}"
        );
        assert!(
            raw_log
                .iter()
                .any(|line| line == "SETTINGS_OVERRIDE=from_settings"),
            "missing SETTINGS_OVERRIDE in {raw_log:?}"
        );
        assert!(
            raw_log.iter().any(|line| line == "TASK_OVERRIDE=from_task"),
            "missing TASK_OVERRIDE in {raw_log:?}"
        );
    }

    #[gpui::test]
    async fn test_falls_back_to_terminal_when_env_fails_to_load(cx: &mut TestAppContext) {
        struct RecordingTerminalProvider {
            spawned_labels: Arc<parking_lot::Mutex<Vec<String>>>,
        }

        impl workspace::TerminalProvider for RecordingTerminalProvider {
            fn spawn(
                &self,
                task: SpawnInTerminal,
                _window: &mut Window,
                _cx: &mut App,
            ) -> Task<Option<Result<ExitStatus>>> {
                self.spawned_labels.lock().push(task.label);
                Task::ready(Some(Ok(ExitStatus::default())))
            }
        }

        let (workspace, _project, panel, window) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        let spawned_labels = Arc::new(parking_lot::Mutex::new(Vec::new()));
        workspace.update(cx, |workspace, _| {
            workspace.set_terminal_provider(RecordingTerminalProvider {
                spawned_labels: spawned_labels.clone(),
            });
        });

        panel.update(cx, |panel, _| {
            panel.set_env_resolver_for_test(|_project, _cwd, _cx| Task::ready(None));
        });

        let task = SpawnInTerminal {
            label: "go test ./...".to_string(),
            full_label: "go test ./...".to_string(),
            command: Some("go".to_string()),
            args: vec!["test".to_string(), "./...".to_string()],
            cwd: Some(PathBuf::from("/project")),
            ..Default::default()
        };

        let result_task = workspace.update_in(cx, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.start_task(task, TestFramework::Go, window, cx)
            })
        });
        cx.run_until_parked();

        assert_eq!(panel.read_with(cx, |panel, _| panel.runs_len()), 0);
        assert_eq!(*spawned_labels.lock(), vec!["go test ./..."]);
        assert!(
            result_task
                .await
                .expect("result")
                .expect("exit ok")
                .success()
        );
    }

    #[gpui::test]
    async fn test_scheduling_a_test_task_runs_it_in_the_panel(cx: &mut TestAppContext) {
        let (workspace, _project, panel, window) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        workspace.update(cx, |workspace, cx| {
            let weak_workspace = cx.weak_entity();
            workspace.set_test_runner_provider(WorkspaceTestRunnerProvider {
                workspace: weak_workspace,
            });
        });
        panel.update(cx, |panel, _| {
            panel.set_env_resolver_for_test(|_project, _cwd, _cx| {
                Task::ready(Some(Default::default()))
            });
            panel.set_spawn_override_for_test(|_task, _framework, _env| {});
        });

        let template = task::TaskTemplate {
            label: "go test .".to_string(),
            command: "go".to_string(),
            args: vec!["test".to_string(), ".".to_string()],
            ..Default::default()
        };
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.schedule_task(
                project::TaskSourceKind::UserInput,
                &template,
                &task::TaskContext::default(),
                true,
                window,
                cx,
            );
        });
        cx.run_until_parked();

        assert_eq!(panel.read_with(cx, |panel, _| panel.runs_len()), 1);
    }

    #[gpui::test]
    async fn test_remote_project_is_not_intercepted(cx: &mut TestAppContext) {
        use workspace::TestRunnerProvider as _;

        let (workspace, project, _panel, window) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        let provider = WorkspaceTestRunnerProvider {
            workspace: workspace.downgrade(),
        };
        let go_task = SpawnInTerminal {
            label: "go test ./...".to_string(),
            command: Some("go".to_string()),
            args: vec!["test".to_string(), "./...".to_string()],
            ..Default::default()
        };
        let cargo_task = SpawnInTerminal {
            label: "cargo test".to_string(),
            command: Some("cargo".to_string()),
            args: vec!["test".to_string()],
            ..Default::default()
        };

        project.update(cx, |project, _| {
            project.mark_as_collab_for_testing();
            assert!(project.is_remote());
        });

        let (go_intercepted, cargo_intercepted) = cx.update(|window, cx| {
            (
                provider.try_run(&go_task, window, cx).is_some(),
                provider.try_run(&cargo_task, window, cx).is_some(),
            )
        });
        assert!(
            !go_intercepted,
            "remote go test task must not be intercepted"
        );
        assert!(
            !cargo_intercepted,
            "remote cargo test task must not be intercepted"
        );
    }

    #[gpui::test]
    async fn test_open_raw_output_opens_read_only_editor_with_full_log(cx: &mut TestAppContext) {
        let (workspace, _project, panel, window) = create_panel_with_workspace(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);

        panel.update(cx, |panel, cx| {
            panel.push_finished_results_for_test(
                TestFramework::Go,
                "go test ./pkg",
                sample_results(),
                cx,
            );
            if let Some(run) = panel.active_run_mut() {
                run.raw_log = vec![
                    r#"{"Action":"run","Test":"TestAlpha"}"#.to_string(),
                    "stderr line".to_string(),
                ];
            }
        });

        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.open_raw_output(window, cx);
            });
        });

        let (text, read_only, title) = workspace.read_with(cx, |workspace, cx| {
            let editor = workspace
                .items_of_type::<Editor>(cx)
                .next()
                .expect("raw output editor opened");
            let editor_ref = editor.read(cx);
            let buffer = editor_ref.buffer().read(cx);
            (
                editor_ref.text(cx),
                editor_ref.read_only(cx),
                buffer.title(cx).to_string(),
            )
        });

        assert!(read_only);
        assert_eq!(title, "Test Output: go test ./pkg");
        assert_eq!(
            text,
            "{\"Action\":\"run\",\"Test\":\"TestAlpha\"}\nstderr line"
        );
    }

    #[test]
    fn collect_gutter_statuses_includes_go_parent_and_subtests() {
        let mut results = TestResults::new();
        results.apply(&[
            crate::TestEvent::Start {
                path: vec!["example.com/app".into(), "TestFormatLabel".into()],
            },
            crate::TestEvent::Result {
                path: vec![
                    "example.com/app".into(),
                    "TestFormatLabel".into(),
                    "plain_label".into(),
                ],
                status: TestStatus::Passed,
                duration_ms: Some(1.0),
            },
            crate::TestEvent::Result {
                path: vec![
                    "example.com/app".into(),
                    "TestFormatLabel".into(),
                    "with_error".into(),
                ],
                status: TestStatus::Failed,
                duration_ms: Some(2.0),
            },
            crate::TestEvent::Result {
                path: vec!["example.com/app".into(), "TestFormatLabel".into()],
                status: TestStatus::Failed,
                duration_ms: Some(3.0),
            },
        ]);

        let statuses = collect_gutter_statuses(TestFramework::Go, &results);
        assert_eq!(
            statuses.get("TestFormatLabel"),
            Some(&RunnableTaskStatus::Failed)
        );
        assert_eq!(
            statuses.get("TestFormatLabel/plain_label"),
            Some(&RunnableTaskStatus::Passed)
        );
        assert_eq!(
            statuses.get("TestFormatLabel/with_error"),
            Some(&RunnableTaskStatus::Failed)
        );
    }

    #[gpui::test]
    async fn test_javascript_failures_offer_diff_and_snapshot_update(cx: &mut TestAppContext) {
        let (panel, window) = create_panel(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(|window, _| window.activate_window());
        let started = Arc::new(parking_lot::Mutex::new(Vec::new()));

        let failed = |test: &str| format!("a.test.js\0cart\0{test}");
        panel.update(cx, |panel, cx| {
            let started = started.clone();
            panel.set_env_resolver_for_test(|_, _, _| Task::ready(Some(HashMap::default())));
            panel.set_spawn_override_for_test(move |task, framework, _| {
                started
                    .lock()
                    .push((task.label.clone(), task.args.clone(), framework));
            });
            let mut results =
                crate::js_parser::tests::results(include_str!("../fixtures/vitest-snapshots.txt"));
            results.finish(Some(1));
            panel.push_finished_results_for_test(
                TestFramework::JavaScript,
                "vitest file test",
                results,
                cx,
            );
            let run = panel.active_run_mut().expect("a run");
            run.base_task.command = Some("npx".into());
            run.base_task.args = vec!["vitest".into(), "run".into()];
            assert_eq!(
                run.summary_text(),
                "Tests failed: 4 of 4 tests – 486 ms – Snapshots: 3 failed"
            );

            panel.select_node(failed("plain fail"), cx);
            assert_eq!(
                panel.selected_comparison(),
                Some(Comparison {
                    expected: "2".into(),
                    actual: "1".into()
                })
            );
            assert!(panel.update_snapshots_task().is_none());
            panel.select_node(failed("file snap"), cx);
            assert!(panel.selected_comparison().is_some());
        });
        panel.update_in(cx, |panel, window, cx| panel.update_snapshots(window, cx));
        cx.run_until_parked();
        {
            let started = started.lock();
            let [(label, args, framework)] = started.as_slice() else {
                panic!("one run was started, got {started:?}");
            };
            assert_eq!(label, "Update snapshots: vitest file test");
            assert_eq!(*framework, TestFramework::JavaScript);
            assert_eq!(args.last().map(String::as_str), Some("-u"));
            assert!(args.iter().any(|arg| arg.contains("file snap")));
        }
    }

    #[gpui::test]
    async fn test_show_diff_opens_the_values(cx: &mut TestAppContext) {
        let (panel, window) = create_panel(cx).await;
        let cx = &mut VisualTestContext::from_window(window, cx);
        cx.update(|_, cx| editor::init(cx));
        panel.update_in(cx, |panel, window, cx| {
            let results =
                crate::js_parser::tests::results(include_str!("../fixtures/jest-snapshots.txt"));
            panel.push_finished_results_for_test(TestFramework::JavaScript, "jest", results, cx);
            panel.select_node("./a.test.js\0cart\0plain fail", cx);
            panel.show_diff(window, cx);
        });
        cx.run_until_parked();
        let workspace = panel.read_with(cx, |panel, _| panel.workspace.clone());
        workspace
            .update(cx, |workspace, cx| {
                let item = workspace.active_item(cx).expect("the diff is open");
                assert_eq!(
                    item.tab_content_text(0, cx).as_ref(),
                    "Expected ↔ Actual: plain fail"
                );
                let editor = item
                    .act_as::<Editor>(cx)
                    .expect("the diff is an editor")
                    .read(cx);
                assert_eq!(editor.text(cx).trim(), "1");
            })
            .expect("workspace");
    }

    #[test]
    fn test_finds_javascript_tests_without_a_reported_place() {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            directory.path().join("a.test.js"),
            "describe('cart', () => {\n  it('adds %i', () => {});\n});\n",
        )
        .expect("write test");
        let path: Vec<String> = ["./a.test.js", "cart", "adds 2"].map(str::to_string).into();
        assert_eq!(
            resolve_test_location(
                TestFramework::JavaScript,
                Some(directory.path()),
                &path,
                None
            ),
            Some(ResolvedLocation {
                path: directory.path().join("a.test.js"),
                line: 2,
                col: 1,
            })
        );
    }
}
