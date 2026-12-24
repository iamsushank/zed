use std::{path::PathBuf, process::ExitStatus};

use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui::{
    App, AppContext, AsyncWindowContext, Context, Entity, Global, Task, TaskExt, WeakEntity,
};
use language::Buffer;
use project::{Project, TaskSourceKind, Worktree, WorktreeId, trusted_worktrees::TrustedWorktrees};
use remote::ConnectionState;
use task::{
    BeforeLaunchTask, DebugScenario, LaunchPreparation, ResolvedTask, SaveStrategy,
    SharedTaskContext, SpawnInTerminal, TaskContext, TaskHook, TaskTemplate, TaskVariables,
    VariableName,
};
use ui::{IconName, Window};
use util::{ResultExt as _, TryFutureExt};

use crate::{SaveIntent, Toast, Workspace, notifications::NotificationId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduledTaskResult {
    Success,
    Failure,
    SpawnFailed,
    Cancelled,
}

type TaskCompletionHandler = Box<dyn FnOnce(ScheduledTaskResult, &mut AsyncWindowContext)>;

/// Another way to run a task, such as under a coverage tool or a profiler. Menus that run tasks
/// offer it next to Run and Debug.
#[derive(Clone, Copy)]
pub struct RunExecutor {
    pub id: &'static str,
    pub icon: IconName,
    /// The menu entry for a task with the given label.
    pub label: fn(&str) -> String,
    /// Called while menus are built, so it must not touch the file system.
    pub supports: fn(&SpawnInTerminal) -> bool,
    pub run: fn(&mut Workspace, TaskSourceKind, ResolvedTask, &mut Window, &mut Context<Workspace>),
}

#[derive(Default)]
struct RunExecutors(Vec<RunExecutor>);

impl Global for RunExecutors {}

pub fn register_run_executor(executor: RunExecutor, cx: &mut App) {
    let executors = &mut cx.default_global::<RunExecutors>().0;
    executors.retain(|existing| existing.id != executor.id);
    executors.push(executor);
}

/// The executors that can run `task`.
pub fn run_executors_for(task: &SpawnInTerminal, cx: &App) -> Vec<RunExecutor> {
    cx.try_global::<RunExecutors>()
        .into_iter()
        .flat_map(|executors| executors.0.iter().copied())
        .filter(|executor| (executor.supports)(task))
        .collect()
}

/// Why no executor can run tasks of `project`: they start processes on this machine.
pub fn run_executor_unavailable(project: &Project, cx: &App) -> Option<String> {
    let reason = if project.is_via_collab() {
        "Not available in shared projects."
    } else if project.is_via_remote_server() {
        "Not available in remote projects."
    } else if TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx) {
        "Not available until you trust this project."
    } else {
        return None;
    };
    Some(reason.to_string())
}

impl Workspace {
    pub fn can_schedule_tasks(&self, cx: &App) -> bool {
        match self.project.read(cx).remote_connection_state(cx) {
            None | Some(ConnectionState::Connected) => true,
            Some(
                ConnectionState::Connecting
                | ConnectionState::Disconnected
                | ConnectionState::HeartbeatMissed
                | ConnectionState::Reconnecting,
            ) => {
                log::warn!("Cannot schedule tasks when disconnected from a remote host");
                false
            }
        }
    }

    pub fn schedule_task(
        self: &mut Workspace,
        task_source_kind: TaskSourceKind,
        task_to_resolve: &TaskTemplate,
        task_cx: &TaskContext,
        omit_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_schedule_tasks(cx) {
            return;
        }

        if let Some(spawn_in_terminal) =
            task_to_resolve.resolve_task(&task_source_kind.to_id_base(), task_cx)
        {
            self.schedule_resolved_task(
                task_source_kind,
                spawn_in_terminal,
                omit_history,
                window,
                cx,
            );
        }
    }

    pub fn schedule_resolved_task(
        self: &mut Workspace,
        task_source_kind: TaskSourceKind,
        resolved_task: ResolvedTask,
        omit_history: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.schedule_resolved_task_internal(
            task_source_kind,
            resolved_task,
            omit_history,
            None,
            window,
            cx,
        );
    }

    pub fn schedule_resolved_task_with_completion(
        self: &mut Workspace,
        task_source_kind: TaskSourceKind,
        resolved_task: ResolvedTask,
        omit_history: bool,
        on_complete: impl FnOnce(ScheduledTaskResult, &mut AsyncWindowContext) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.schedule_resolved_task_internal(
            task_source_kind,
            resolved_task,
            omit_history,
            Some(Box::new(on_complete)),
            window,
            cx,
        );
    }

    fn schedule_resolved_task_internal(
        self: &mut Workspace,
        task_source_kind: TaskSourceKind,
        resolved_task: ResolvedTask,
        omit_history: bool,
        on_complete: Option<TaskCompletionHandler>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let task_to_spawn = resolved_task.clone();
        if !omit_history {
            if let Some(debugger_provider) = self.debugger_provider.as_ref() {
                debugger_provider.task_scheduled(cx);
            }

            self.project().update(cx, |project, cx| {
                if let Some(task_inventory) =
                    project.task_store().read(cx).task_inventory().cloned()
                {
                    task_inventory.update(cx, |inventory, _| {
                        inventory.task_scheduled(task_source_kind, resolved_task);
                    })
                }
            });
        }

        if self.terminal_provider.is_some() || self.test_runner_provider.is_some() {
            let task = cx.spawn_in(window, async move |workspace, cx| {
                Self::save_for_task(&workspace, task_to_spawn.resolved.save, cx).await;
                let result = match Self::prepare_task_launch(&workspace, task_to_spawn, cx).await {
                    Ok(task) => match Self::spawn_saved_task(&workspace, task.resolved, cx).await {
                        Some(Ok(status)) => {
                            if status.success() {
                                log::debug!("Task spawn succeeded");
                                ScheduledTaskResult::Success
                            } else {
                                log::debug!("Task spawn failed, code: {:?}", status.code());
                                ScheduledTaskResult::Failure
                            }
                        }
                        Some(Err(e)) => {
                            log::error!("Task spawn failed: {e:#}");
                            _ = workspace.update(cx, |w, cx| {
                                let id = NotificationId::unique::<ResolvedTask>();
                                w.show_toast(Toast::new(id, format!("Task spawn failed: {e}")), cx);
                            });
                            ScheduledTaskResult::SpawnFailed
                        }
                        None => {
                            log::debug!("Task spawn got cancelled");
                            ScheduledTaskResult::Cancelled
                        }
                    },
                    Err(_) => ScheduledTaskResult::SpawnFailed,
                };
                if let Some(on_complete) = on_complete {
                    on_complete(result, cx);
                }
            });
            self.scheduled_tasks.push(task);
        }
    }

    /// Starts a task in the test runner or a terminal, and waits for its end.
    async fn spawn_saved_task(
        workspace: &WeakEntity<Self>,
        spawn_in_terminal: SpawnInTerminal,
        cx: &mut AsyncWindowContext,
    ) -> Option<Result<ExitStatus>> {
        // The provider reads and updates the workspace itself, so it has to be called
        // while the workspace isn't being updated.
        let test_runner_task = workspace
            .read_with(cx, |workspace, _| workspace.test_runner_provider.clone())
            .ok()
            .flatten()
            .and_then(|provider| {
                cx.update(|window, cx| provider.try_run(&spawn_in_terminal, window, cx))
                    .ok()
                    .flatten()
            });
        let spawn_task = test_runner_task.or_else(|| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace
                        .terminal_provider
                        .as_ref()
                        .map(|terminal_provider| {
                            terminal_provider.spawn(spawn_in_terminal, window, cx)
                        })
                })
                .ok()
                .flatten()
        })?;
        cx.background_spawn(spawn_task).await
    }

    /// Runs what `task` wants to run first, and reads its environment files. If it fails, the
    /// task must not start; the user has been told why.
    pub async fn prepare_task_launch(
        workspace: &WeakEntity<Self>,
        task: ResolvedTask,
        cx: &mut AsyncWindowContext,
    ) -> Result<ResolvedTask> {
        let label = task.resolved.label.clone();
        let result = Self::prepare_launch(workspace, task, Vec::new(), cx).await;
        if let Err(error) = &result {
            workspace
                .update(cx, |workspace, cx| {
                    let id = NotificationId::unique::<LaunchPreparation>();
                    let message = format!("'{label}' was not started. {error:#}");
                    workspace.show_toast(Toast::new(id, message), cx);
                })
                .log_err();
        }
        result
    }

    /// `callers` are the labels of the tasks that wait for this one.
    fn prepare_launch<'a>(
        workspace: &'a WeakEntity<Self>,
        mut task: ResolvedTask,
        mut callers: Vec<String>,
        cx: &'a mut AsyncWindowContext,
    ) -> LocalBoxFuture<'a, Result<ResolvedTask>> {
        async move {
            let Some(preparation) = task.preparation.take() else {
                return Ok(task);
            };
            let (root, fs) = workspace.read_with(cx, |workspace, cx| {
                let project = workspace.project.read(cx);
                ensure!(
                    !TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx),
                    "Trust this project first"
                );
                ensure!(
                    project.is_local()
                        || (preparation.env_files.is_empty() && preparation.input_file.is_none()),
                    "Environment files and input files are not available in remote and shared projects"
                );
                let worktree = workspace.worktree_for_task(&task, cx);
                let root = worktree.map(|worktree| {
                    let worktree = worktree.read(cx);
                    worktree
                        .root_dir()
                        .unwrap_or_else(|| worktree.abs_path())
                        .to_path_buf()
                });
                anyhow::Ok((root, project.fs().clone()))
            })??;

            callers.push(task.original_task().label.clone());
            for step in &preparation.before_launch {
                let name = match step {
                    BeforeLaunchTask::Run(name) | BeforeLaunchTask::Command(name) => name,
                };
                Self::run_before_launch(workspace, step, &task, &preparation, &callers, cx)
                    .await
                    .with_context(|| format!("Before launch: '{name}'"))?;
            }

            // A step before the launch may have written the files.
            let resolve = |path: &String| match &root {
                Some(root) => root.join(path),
                None => PathBuf::from(path),
            };
            let mut texts = Vec::new();
            for path in preparation.env_files.iter().map(resolve) {
                let text = fs.load(&path).await;
                texts.push(text.with_context(|| format!("Cannot read {}", path.display()))?);
            }
            task.add_env_files(&texts);
            if let Some(path) = preparation.input_file.as_ref().map(resolve) {
                ensure!(
                    fs.is_file(&path).await,
                    "Cannot redirect the input: {} is not a file",
                    path.display()
                );
                task.resolved.input_file = Some(path);
            }
            Ok(task)
        }
        .boxed_local()
    }

    async fn run_before_launch(
        workspace: &WeakEntity<Self>,
        step: &BeforeLaunchTask,
        task: &ResolvedTask,
        preparation: &LaunchPreparation,
        callers: &[String],
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let template = match step {
            BeforeLaunchTask::Command(line) => {
                ensure!(!line.trim().is_empty(), "The command is empty");
                TaskTemplate {
                    label: line.clone(),
                    command: line.clone(),
                    cwd: task.original_task().cwd.clone(),
                    shell: task.original_task().shell.clone(),
                    show_summary: true,
                    show_command: true,
                    ..TaskTemplate::default()
                }
            }
            BeforeLaunchTask::Run(label) => {
                ensure!(
                    !callers.contains(label),
                    "The configurations wait for each other"
                );
                let template = workspace.read_with(cx, |workspace, cx| {
                    let worktree = workspace.worktree_for_task(task, cx);
                    let inventory = workspace
                        .project
                        .read(cx)
                        .task_store()
                        .read(cx)
                        .task_inventory()?;
                    Some(inventory.read(cx).task_template_by_label(
                        None,
                        worktree.map(|worktree| worktree.read(cx).id()),
                        label,
                        cx,
                    ))
                })?;
                match template {
                    Some(template) => template.await,
                    None => None,
                }
                .context("There is no such configuration")?
            }
        };
        let mut step_task = template
            .resolve_task("before-launch", &preparation.task_context)
            .context("It uses a variable that has no value here")?;
        // It is not in the history of tasks, where a rerun looks for it.
        step_task.resolved.show_rerun = false;
        Self::save_for_task(workspace, step_task.resolved.save, cx).await;
        let step_task = Self::prepare_launch(workspace, step_task, callers.to_vec(), cx).await?;
        match Self::spawn_saved_task(workspace, step_task.resolved, cx).await {
            Some(Ok(status)) if status.success() => Ok(()),
            Some(Ok(status)) => match status.code() {
                Some(code) => bail!("Failed with exit code {code}"),
                None => bail!("Was stopped"),
            },
            Some(Err(error)) => Err(error),
            None => bail!("Was cancelled"),
        }
    }

    /// The project folder that holds the working directory of `task`, else the first one.
    fn worktree_for_task(&self, task: &ResolvedTask, cx: &App) -> Option<Entity<Worktree>> {
        let project = self.project.read(cx);
        task.resolved
            .cwd
            .as_deref()
            .and_then(|cwd| project.find_worktree(cwd, cx))
            .map(|(worktree, _)| worktree)
            .or_else(|| project.visible_worktrees(cx).next())
    }

    pub async fn save_for_task(
        workspace: &WeakEntity<Self>,
        save_strategy: SaveStrategy,
        cx: &mut AsyncWindowContext,
    ) {
        let save_action = match save_strategy {
            SaveStrategy::All => {
                let save_all = workspace.update_in(cx, |workspace, window, cx| {
                    let task = workspace.save_all_internal(SaveIntent::SaveAll, true, window, cx);
                    cx.background_spawn(async { task.await.map(|_| ()) })
                });
                save_all.ok()
            }
            SaveStrategy::Current => {
                let save_current = workspace.update_in(cx, |workspace, window, cx| {
                    workspace.save_active_item(SaveIntent::SaveAll, window, cx)
                });
                save_current.ok()
            }
            SaveStrategy::None => None,
        };
        if let Some(save_action) = save_action {
            save_action.log_err().await;
        }
    }

    pub fn start_debug_session(
        &mut self,
        scenario: DebugScenario,
        task_context: SharedTaskContext,
        active_buffer: Option<Entity<Buffer>>,
        worktree_id: Option<WorktreeId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(provider) = self.debugger_provider.as_mut() {
            provider.start_session(
                scenario,
                task_context,
                active_buffer,
                worktree_id,
                window,
                cx,
            )
        }
    }

    pub fn spawn_in_terminal(
        self: &mut Workspace,
        spawn_in_terminal: SpawnInTerminal,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<Option<Result<ExitStatus>>> {
        if let Some(terminal_provider) = self.terminal_provider.as_ref() {
            terminal_provider.spawn(spawn_in_terminal, window, cx)
        } else {
            Task::ready(None)
        }
    }

    pub fn run_create_worktree_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project().clone();
        let hooks = HashSet::from_iter([TaskHook::CreateWorktree]);
        let worktree_store = project.read(cx).worktree_store();
        let mut worktrees: Vec<_> = project.read(cx).worktrees(cx).collect();
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            worktrees.retain(|worktree| {
                let worktree_id = worktree.read(cx).id();
                trusted_worktrees.update(cx, |trusted_worktrees, cx| {
                    trusted_worktrees.can_trust(&worktree_store, worktree_id, cx)
                })
            });
        }

        let worktree_tasks: Vec<(WorktreeId, TaskContext, Vec<TaskTemplate>)> = {
            let project = project.read(cx);
            let task_store = project.task_store();
            let Some(inventory) = task_store.read(cx).task_inventory().cloned() else {
                return;
            };

            let git_store = project.git_store().read(cx);

            let mut worktree_tasks = Vec::new();
            for worktree in worktrees {
                let worktree = worktree.read(cx);
                let worktree_id = worktree.id();
                let worktree_abs_path = worktree.abs_path();

                let templates: Vec<TaskTemplate> = inventory
                    .read(cx)
                    .templates_with_hooks(&hooks, worktree_id)
                    .into_iter()
                    .map(|(_, template)| template)
                    .collect();

                if templates.is_empty() {
                    continue;
                }

                let mut task_variables = TaskVariables::default();
                task_variables.insert(
                    VariableName::WorktreeRoot,
                    worktree_abs_path.to_string_lossy().into_owned(),
                );

                if let Some(path) = git_store.original_repo_path_for_worktree(worktree_id, cx) {
                    task_variables.insert(
                        VariableName::MainGitWorktree,
                        path.to_string_lossy().into_owned(),
                    );
                }

                let task_context = TaskContext {
                    cwd: Some(worktree_abs_path.to_path_buf()),
                    task_variables,
                    project_env: Default::default(),
                };

                worktree_tasks.push((worktree_id, task_context, templates));
            }
            worktree_tasks
        };

        if worktree_tasks.is_empty() {
            return;
        }

        let task = cx.spawn_in(window, async move |workspace, cx| {
            let mut tasks = Vec::new();
            for (worktree_id, task_context, templates) in worktree_tasks {
                let id_base = format!("worktree_setup_{worktree_id}");

                tasks.push(cx.spawn({
                    let workspace = workspace.clone();
                    async move |cx| {
                        for task_template in templates {
                            let Some(resolved) =
                                task_template.resolve_task(&id_base, &task_context)
                            else {
                                continue;
                            };

                            let status = workspace.update_in(cx, |workspace, window, cx| {
                                workspace.spawn_in_terminal(resolved.resolved, window, cx)
                            })?;

                            if let Some(result) = status.await {
                                match result {
                                    Ok(exit_status) if !exit_status.success() => {
                                        log::error!(
                                            "Git worktree setup task failed with status: {:?}",
                                            exit_status.code()
                                        );
                                        break;
                                    }
                                    Err(error) => {
                                        log::error!("Git worktree setup task error: {error:#}");
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        anyhow::Ok(())
                    }
                }));
            }

            futures::future::join_all(tasks).await;
            anyhow::Ok(())
        });
        task.detach_and_log_err(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        TerminalProvider,
        item::test::{TestItem, TestProjectItem},
        register_serializable_item,
    };
    use gpui::{App, TestAppContext};
    use parking_lot::Mutex;
    use project::{FakeFs, Fs as _, Project, TaskSourceKind};
    use serde_json::json;
    use std::sync::Arc;
    use task::TaskTemplate;

    struct Fixture {
        workspace: Entity<Workspace>,
        item: Entity<TestItem>,
        task: ResolvedTask,
        dirty_before_spawn: Arc<Mutex<Option<bool>>>,
    }

    #[gpui::test]
    fn test_run_executors_are_offered_for_supported_tasks(cx: &mut App) {
        let executor = |id, supports| RunExecutor {
            id,
            icon: IconName::PlayFilled,
            label: |label| label.to_string(),
            supports,
            run: |_, _, _, _, _| {},
        };
        let ids = |cx: &App| {
            run_executors_for(&SpawnInTerminal::default(), cx)
                .iter()
                .map(|executor| executor.id)
                .collect::<Vec<_>>()
        };
        assert!(ids(cx).is_empty());
        register_run_executor(executor("coverage", |_| true), cx);
        register_run_executor(executor("profiler", |_| false), cx);
        assert_eq!(ids(cx), ["coverage"]);
        register_run_executor(executor("coverage", |_| false), cx);
        assert!(ids(cx).is_empty());
    }

    #[gpui::test]
    async fn test_schedule_resolved_task_save_all(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::All).await;
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.schedule_resolved_task(
                TaskSourceKind::UserInput,
                fixture.task,
                false,
                window,
                cx,
            );
        });
        cx.executor().run_until_parked();

        assert_eq!(*fixture.dirty_before_spawn.lock(), Some(false));
        assert!(cx.read(|cx| !fixture.item.read(cx).is_dirty));
    }

    #[gpui::test]
    async fn test_schedule_resolved_task_save_current(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::Current).await;
        // Add a second inactive dirty item
        let inactive = add_test_item(&fixture.workspace, "file2.txt", false, cx);
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.schedule_resolved_task(
                TaskSourceKind::UserInput,
                fixture.task,
                false,
                window,
                cx,
            );
        });
        cx.executor().run_until_parked();

        // The active item (fixture.item) should be saved
        assert_eq!(*fixture.dirty_before_spawn.lock(), Some(false));
        assert!(cx.read(|cx| !fixture.item.read(cx).is_dirty));
        // The inactive item should not be saved
        assert!(cx.read(|cx| inactive.read(cx).is_dirty));
    }

    #[gpui::test]
    async fn test_schedule_resolved_task_save_none(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::None).await;
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.schedule_resolved_task(
                TaskSourceKind::UserInput,
                fixture.task,
                false,
                window,
                cx,
            );
        });
        cx.executor().run_until_parked();

        assert_eq!(*fixture.dirty_before_spawn.lock(), Some(true));
        assert!(cx.read(|cx| fixture.item.read(cx).is_dirty));
    }

    #[gpui::test]
    async fn test_schedule_resolved_task_with_completion_reports_success(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::None).await;
        let task_result = Arc::new(Mutex::new(None));
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.schedule_resolved_task_with_completion(
                TaskSourceKind::UserInput,
                fixture.task,
                false,
                {
                    let task_result = task_result.clone();
                    move |result, _| {
                        *task_result.lock() = Some(result);
                    }
                },
                window,
                cx,
            );
        });
        cx.executor().run_until_parked();

        assert_eq!(*task_result.lock(), Some(ScheduledTaskResult::Success));
    }

    async fn create_fixture(
        cx: &mut TestAppContext,
        save_strategy: SaveStrategy,
    ) -> (Fixture, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            register_serializable_item::<TestItem>(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/root", json!({ "file.txt": "dirty" }))
            .await;
        let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        // Add a dirty item to the workspace
        let item = add_test_item(&workspace, "file.txt", true, cx);

        let template = TaskTemplate {
            label: "test".to_string(),
            command: "echo".to_string(),
            save: save_strategy,
            ..Default::default()
        };
        let task = template
            .resolve_task("test", &task::TaskContext::default())
            .unwrap();
        let dirty_before_spawn: Arc<Mutex<Option<bool>>> = Arc::default();
        let terminal_provider = Box::new(TestTerminalProvider {
            item: item.clone(),
            dirty_before_spawn: dirty_before_spawn.clone(),
        });
        workspace.update(cx, |workspace, _| {
            workspace.terminal_provider = Some(terminal_provider);
        });
        let fixture = Fixture {
            workspace,
            item,
            task,
            dirty_before_spawn,
        };
        (fixture, cx)
    }

    fn add_test_item(
        workspace: &Entity<Workspace>,
        name: &str,
        active: bool,
        cx: &mut gpui::VisualTestContext,
    ) -> Entity<TestItem> {
        let item = cx.new(|cx| {
            TestItem::new(cx)
                .with_dirty(true)
                .with_project_items(&[TestProjectItem::new(1, name, cx)])
        });
        workspace.update_in(cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            workspace.add_item(pane, Box::new(item.clone()), None, true, active, window, cx);
        });
        item
    }

    #[gpui::test]
    async fn test_save_for_task_all(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::All).await;
        let workspace = fixture.workspace.downgrade();
        cx.run_until_parked();

        assert!(cx.read(|cx| fixture.item.read(cx).is_dirty));
        fixture.workspace.update_in(cx, |_workspace, window, cx| {
            cx.spawn_in(window, {
                let workspace = workspace.clone();
                async move |_this, cx| {
                    Workspace::save_for_task(&workspace, SaveStrategy::All, cx).await;
                }
            })
            .detach();
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| !fixture.item.read(cx).is_dirty));
    }

    #[gpui::test]
    async fn test_save_for_task_none(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::None).await;
        let workspace = fixture.workspace.downgrade();
        cx.run_until_parked();

        assert!(cx.read(|cx| fixture.item.read(cx).is_dirty));
        fixture.workspace.update_in(cx, |_workspace, window, cx| {
            cx.spawn_in(window, {
                let workspace = workspace.clone();
                async move |_this, cx| {
                    Workspace::save_for_task(&workspace, SaveStrategy::None, cx).await;
                }
            })
            .detach();
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| fixture.item.read(cx).is_dirty));
    }

    #[gpui::test]
    async fn test_save_for_task_current(cx: &mut TestAppContext) {
        let (fixture, cx) = create_fixture(cx, SaveStrategy::Current).await;
        let inactive = add_test_item(&fixture.workspace, "file2.txt", false, cx);
        let workspace = fixture.workspace.downgrade();
        cx.run_until_parked();

        assert!(cx.read(|cx| fixture.item.read(cx).is_dirty));
        assert!(cx.read(|cx| inactive.read(cx).is_dirty));
        fixture.workspace.update_in(cx, |_workspace, window, cx| {
            cx.spawn_in(window, {
                let workspace = workspace.clone();
                async move |_this, cx| {
                    Workspace::save_for_task(&workspace, SaveStrategy::Current, cx).await;
                }
            })
            .detach();
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| !fixture.item.read(cx).is_dirty));
        assert!(cx.read(|cx| inactive.read(cx).is_dirty));
    }

    /// Records what is started, and fails what contains "fail".
    struct RecordingProvider(Arc<Mutex<Vec<task::SpawnInTerminal>>>);

    impl TerminalProvider for RecordingProvider {
        fn spawn(
            &self,
            task: task::SpawnInTerminal,
            _window: &mut ui::Window,
            _cx: &mut App,
        ) -> Task<Option<Result<ExitStatus>>> {
            let fails = task
                .command
                .as_ref()
                .is_some_and(|line| line.contains("fail"));
            self.0.lock().push(task);
            Task::ready(Some(if fails {
                Err(anyhow::anyhow!("it failed"))
            } else {
                Ok(ExitStatus::default())
            }))
        }
    }

    struct LaunchFixture {
        workspace: Entity<Workspace>,
        started: Arc<Mutex<Vec<task::SpawnInTerminal>>>,
        fs: Arc<FakeFs>,
    }

    impl LaunchFixture {
        fn run(
            &self,
            template: TaskTemplate,
            cx: &mut gpui::VisualTestContext,
        ) -> Option<ScheduledTaskResult> {
            self.started.lock().clear();
            let result = Arc::new(Mutex::new(None));
            let task = template
                .resolve_task("test", &task::TaskContext::default())
                .unwrap();
            self.workspace.update_in(cx, |workspace, window, cx| {
                workspace.schedule_resolved_task_with_completion(
                    TaskSourceKind::UserInput,
                    task,
                    false,
                    {
                        let result = result.clone();
                        move |status, _| *result.lock() = Some(status)
                    },
                    window,
                    cx,
                );
            });
            cx.run_until_parked();
            result.lock().take()
        }

        fn started(&self) -> Vec<String> {
            self.started
                .lock()
                .iter()
                .map(|task| task.command.clone().unwrap_or_default())
                .collect()
        }

        fn toast(&self, cx: &mut gpui::VisualTestContext) -> String {
            self.workspace.read_with(cx, |workspace, cx| {
                let log = workspace.session_notifications().read(cx);
                log.entries()
                    .first()
                    .map(|entry| entry.title.to_string())
                    .unwrap_or_default()
            })
        }
    }

    async fn launch_fixture(
        tasks: serde_json::Value,
        trusts_worktrees: bool,
        cx: &mut TestAppContext,
    ) -> (LaunchFixture, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            if !trusts_worktrees {
                project::trusted_worktrees::init(Default::default(), cx);
            }
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/root",
            json!({
                ".env": "TOKEN='pa$$word'\nBOTH=first\nOWN=file",
                "local.env": "BOTH=second",
                "in.txt": "input",
                ".zed": { "tasks.json": tasks.to_string() }
            }),
        )
        .await;
        let project = if trusts_worktrees {
            Project::test(fs.clone(), ["/root".as_ref()], cx).await
        } else {
            Project::test_with_worktree_trust(fs.clone(), ["/root".as_ref()], cx).await
        };
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let started = Arc::default();
        workspace.update(cx, |workspace, _| {
            workspace.terminal_provider = Some(Box::new(RecordingProvider(Arc::clone(&started))));
        });
        cx.run_until_parked();
        let fixture = LaunchFixture {
            workspace,
            started,
            fs,
        };
        (fixture, cx)
    }

    fn app(before_launch: &[BeforeLaunchTask]) -> TaskTemplate {
        TaskTemplate {
            label: "App".into(),
            command: "app".into(),
            before_launch: before_launch.to_vec(),
            ..Default::default()
        }
    }

    #[gpui::test]
    async fn runs_what_comes_before_the_launch_in_order(cx: &mut TestAppContext) {
        let tasks = json!([
            {
                "label": "Build",
                "command": "build",
                "before_launch": [{ "kind": "command", "target": "generate" }]
            }
        ]);
        let (fixture, cx) = launch_fixture(tasks, true, cx).await;
        let result = fixture.run(
            app(&[
                BeforeLaunchTask::Run("Build".into()),
                BeforeLaunchTask::Command("make x".into()),
            ]),
            cx,
        );
        assert_eq!(result, Some(ScheduledTaskResult::Success));
        assert_eq!(fixture.started(), ["generate", "build", "make x", "app"]);
    }

    #[gpui::test]
    async fn a_failing_step_stops_the_launch(cx: &mut TestAppContext) {
        let (fixture, cx) = launch_fixture(json!([]), true, cx).await;
        let result = fixture.run(
            app(&[
                BeforeLaunchTask::Command("fail".into()),
                BeforeLaunchTask::Command("next".into()),
            ]),
            cx,
        );
        assert_eq!(result, Some(ScheduledTaskResult::SpawnFailed));
        assert_eq!(fixture.started(), ["fail"]);
        assert_eq!(
            fixture.toast(cx),
            "'App' was not started. Before launch: 'fail': it failed"
        );

        fixture.run(app(&[BeforeLaunchTask::Run("Gone".into())]), cx);
        assert_eq!(fixture.started(), Vec::<String>::new());
        assert_eq!(
            fixture.toast(cx),
            "'App' was not started. Before launch: 'Gone': There is no such configuration"
        );
    }

    #[gpui::test]
    async fn configurations_that_wait_for_each_other_do_not_start(cx: &mut TestAppContext) {
        let tasks = json!([
            {
                "label": "App",
                "command": "app",
                "before_launch": [{ "kind": "run", "target": "Build" }]
            },
            {
                "label": "Build",
                "command": "build",
                "before_launch": [{ "kind": "run", "target": "App" }]
            }
        ]);
        let (fixture, cx) = launch_fixture(tasks, true, cx).await;
        fixture.run(app(&[BeforeLaunchTask::Run("Build".into())]), cx);
        assert_eq!(fixture.started(), Vec::<String>::new());
        assert!(
            fixture
                .toast(cx)
                .ends_with("The configurations wait for each other")
        );
    }

    #[gpui::test]
    async fn loads_env_files_and_the_input_file(cx: &mut TestAppContext) {
        let (fixture, cx) = launch_fixture(json!([]), true, cx).await;
        let mut template = app(&[]);
        template.env.insert("OWN".into(), "template".into());
        template.env_files = vec![".env".into(), "local.env".into()];
        template.input_file = Some("in.txt".into());
        assert_eq!(
            fixture.run(template.clone(), cx),
            Some(ScheduledTaskResult::Success)
        );
        {
            let started = fixture.started.lock();
            let env = &started[0].env;
            assert_eq!(env["TOKEN"], "pa$$word");
            assert_eq!(env["BOTH"], "second");
            assert_eq!(env["OWN"], "template");
            assert_eq!(
                started[0].input_file.as_deref(),
                Some(std::path::Path::new("/root/in.txt"))
            );
        }

        // A rerun reads the files again, so the history must not keep their values.
        let last = fixture.workspace.read_with(cx, |workspace, cx| {
            let project = workspace.project().read(cx);
            let inventory = project
                .task_store()
                .read(cx)
                .task_inventory()
                .cloned()
                .unwrap();
            inventory.read(cx).last_scheduled_task(None).unwrap().1
        });
        assert!(!format!("{last:?}").contains("pa$$word"));

        fixture
            .fs
            .remove_file("/root/local.env".as_ref(), Default::default())
            .await
            .unwrap();
        assert_eq!(
            fixture.run(template, cx),
            Some(ScheduledTaskResult::SpawnFailed)
        );
        assert_eq!(fixture.started(), Vec::<String>::new());
        assert!(fixture.toast(cx).contains("Cannot read /root/local.env"));
    }

    #[gpui::test]
    async fn an_untrusted_project_runs_nothing_before_a_launch(cx: &mut TestAppContext) {
        let (fixture, cx) = launch_fixture(json!([]), false, cx).await;
        let result = fixture.run(app(&[BeforeLaunchTask::Command("make".into())]), cx);
        assert_eq!(result, Some(ScheduledTaskResult::SpawnFailed));
        assert_eq!(fixture.started(), Vec::<String>::new());
        assert_eq!(
            fixture.toast(cx),
            "'App' was not started. Trust this project first"
        );
    }

    struct TestTerminalProvider {
        item: Entity<TestItem>,
        dirty_before_spawn: Arc<Mutex<Option<bool>>>,
    }

    impl TerminalProvider for TestTerminalProvider {
        fn spawn(
            &self,
            _task: task::SpawnInTerminal,
            _window: &mut ui::Window,
            cx: &mut App,
        ) -> Task<Option<Result<ExitStatus>>> {
            *self.dirty_before_spawn.lock() = Some(cx.read_entity(&self.item, |e, _| e.is_dirty));
            Task::ready(Some(Ok(ExitStatus::default())))
        }
    }
}
