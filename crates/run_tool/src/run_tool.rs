//! Running a task under another tool, as Run with Coverage and Profile do: taking its command
//! line apart, checking that the tool is there, starting the changed command and telling the
//! user what is missing.

mod words;
pub mod wrap;

use collections::HashMap;
use gpui::{AppContext as _, AsyncWindowContext, ClipboardItem, Context, TaskExt as _, Window};
use project::TaskSourceKind;
use std::path::{Path, PathBuf};
use task::{ResolvedTask, SpawnInTerminal};
use util::ResultExt as _;
use workspace::{
    Toast, Workspace,
    notifications::NotificationId,
    tasks::{ScheduledTaskResult, run_executor_unavailable},
};

/// Output directories kept from earlier runs of a tool.
const KEPT_OUTPUTS: usize = 10;

/// The command line of a task, as the program receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// What the task adds to the environment.
    pub env: HashMap<String, String>,
}

impl RunConfig {
    /// Takes the command line of `task` apart; `None` when a shell has to interpret it
    /// (pipes, variables, several commands), so that no other tool can start it.
    pub fn from_task(task: &SpawnInTerminal, root: &Path) -> Option<Self> {
        let command_line = std::iter::once(task.command.as_deref()?)
            .chain(task.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let mut env = task.env.clone();
        let mut words = words::split(&command_line)?.into_iter().peekable();
        while let Some((name, value)) = words.peek().and_then(|word| words::assignment(word)) {
            env.insert(name.to_owned(), value.to_owned());
            words.next();
        }
        Some(Self {
            name: task.label.clone(),
            command: words.next()?,
            args: words.collect(),
            cwd: task
                .cwd
                .as_deref()
                .map_or_else(|| root.to_path_buf(), |cwd| root.join(cwd)),
            env,
        })
    }

    /// `task` with this command line; `None` when its shell can't express it.
    pub fn into_task(self, task: &SpawnInTerminal) -> Option<SpawnInTerminal> {
        let shell = task.shell.shell_kind(cfg!(windows));
        let quote = |word: &str| shell.try_quote(word).map(|word| word.into_owned());
        let command = quote(&self.command)?;
        let args = self
            .args
            .iter()
            .map(|arg| quote(arg))
            .collect::<Option<Vec<_>>>()?;
        Some(SpawnInTerminal {
            command_label: std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            command: Some(command),
            args,
            cwd: Some(self.cwd),
            env: self.env,
            ..task.clone()
        })
    }
}

/// How to run a task under a tool, or why that isn't possible.
#[derive(Clone, Debug, PartialEq)]
pub enum Prepared<Report> {
    Ready {
        /// What to launch instead of the task.
        launch: Box<RunConfig>,
        /// Where the run leaves its data.
        report: Report,
    },
    MissingTool {
        tool: String,
        message: String,
        /// The command that installs it, for the user to run.
        install: Option<Vec<String>>,
        homepage: Option<String>,
    },
    Unsupported {
        reason: String,
    },
}

/// One kind of run under a tool.
pub struct ToolRun<Report> {
    /// Names the kind in messages and in the directory for its data, such as `coverage`.
    pub kind: &'static str,
    /// Label of the run, from the label of the task.
    pub label: fn(&str) -> String,
    /// Gets the project directory, the task and an empty directory for the data. Runs on a
    /// background thread, and may look for tools there.
    pub prepare: Box<dyn FnOnce(&Path, &RunConfig, &Path) -> Prepared<Report> + Send>,
    pub finished: Box<dyn FnOnce(Report, ScheduledTaskResult, &mut AsyncWindowContext)>,
}

/// Runs `task` under a tool. The project's files aren't changed: the tool writes its data to a
/// directory in the app's cache.
pub fn run_task_with_tool<Report: Send + 'static>(
    workspace: &mut Workspace,
    source_kind: TaskSourceKind,
    task: ResolvedTask,
    run: ToolRun<Report>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().read(cx);
    if let Some(reason) = run_executor_unavailable(project, cx) {
        show_message(workspace, run.kind, reason, cx);
        return;
    }
    let Some(root) = project_root(workspace, task.resolved.cwd.as_deref(), cx) else {
        return;
    };
    let ToolRun {
        kind,
        label,
        prepare,
        finished,
    } = run;
    cx.spawn_in(window, async move |workspace, cx| {
        // Before the tool gets the task, which may need its environment and the files built first.
        if task.preparation.is_some() {
            Workspace::save_for_task(&workspace, task.resolved.save, cx).await;
        }
        let Ok(task) = Workspace::prepare_task_launch(&workspace, task, cx).await else {
            return anyhow::Ok(());
        };
        let spawn = task.resolved.clone();
        let prepared = cx.background_spawn(async move {
            let Some(config) = RunConfig::from_task(&spawn, &root) else {
                return anyhow::Ok(Prepared::Unsupported {
                    reason: format!(
                        "'{}' uses shell syntax, so no other tool can start it.",
                        spawn.label
                    ),
                });
            };
            let output = wrap::new_output_dir(&output_directory(kind), KEPT_OUTPUTS)?;
            Ok(prepare(&root, &config, &output))
        });
        let prepared = prepared.await;
        workspace.update_in(cx, |workspace, window, cx| {
            let (launch, report) = match prepared {
                Ok(Prepared::Ready { launch, report }) => (launch, report),
                Ok(Prepared::MissingTool {
                    tool,
                    message,
                    install,
                    homepage,
                }) => {
                    show_missing_tool(workspace, kind, &tool, &message, install, homepage, cx);
                    return;
                }
                Ok(Prepared::Unsupported { reason }) => {
                    show_message(workspace, kind, reason, cx);
                    return;
                }
                Err(error) => {
                    let message = format!("Cannot prepare the {kind} run: {error:#}");
                    show_message(workspace, kind, message, cx);
                    return;
                }
            };
            let mut task = task;
            let Some(mut resolved) = launch.into_task(&task.resolved) else {
                let message = "The shell of this task cannot start the changed command.";
                show_message(workspace, kind, message.to_string(), cx);
                return;
            };
            resolved.id.0 = format!("{}-{kind}", resolved.id.0);
            resolved.label = label(&resolved.label);
            resolved.full_label = label(&resolved.full_label);
            // A rerun from the terminal would write into this run's directory without anybody
            // reading it.
            resolved.show_rerun = false;
            task.id = resolved.id.clone();
            task.resolved = resolved;
            workspace.schedule_resolved_task_with_completion(
                source_kind,
                task,
                true,
                move |result, cx| finished(report, result, cx),
                window,
                cx,
            );
        })
    })
    .detach_and_log_err(cx);
}

/// Where the runs of a kind keep their data.
pub fn output_directory(kind: &str) -> PathBuf {
    paths::temp_dir().join(kind)
}

/// The project directory that holds `cwd`, else the first one.
pub fn project_root(workspace: &Workspace, cwd: Option<&Path>, cx: &gpui::App) -> Option<PathBuf> {
    let project = workspace.project().read(cx);
    let containing = cwd
        .and_then(|cwd| project.find_worktree(cwd, cx))
        .map(|(worktree, _)| worktree);
    let worktree = containing.or_else(|| project.visible_worktrees(cx).next())?;
    let worktree = worktree.read(cx);
    let path = worktree.abs_path();
    if worktree.is_single_file() {
        path.parent().map(Path::to_path_buf)
    } else {
        Some(path.to_path_buf())
    }
}

struct ToolRunNotification;

fn notification_id(kind: &'static str) -> NotificationId {
    NotificationId::composite::<ToolRunNotification>(kind)
}

/// Shows a message about a run, in place of the previous one of that kind.
pub fn show_message(
    workspace: &mut Workspace,
    kind: &'static str,
    message: String,
    cx: &mut Context<Workspace>,
) {
    workspace.show_toast(Toast::new(notification_id(kind), message), cx);
}

fn show_missing_tool(
    workspace: &mut Workspace,
    kind: &'static str,
    tool: &str,
    message: &str,
    install: Option<Vec<String>>,
    homepage: Option<String>,
    cx: &mut Context<Workspace>,
) {
    let text = format!("{tool} is not installed. {message}");
    // Installing changes the project or the machine, so the user runs the command.
    let toast = match (install, homepage) {
        (Some(install), _) => {
            let command = install
                .iter()
                .map(|word| {
                    task::ShellKind::system()
                        .try_quote(word)
                        .map_or_else(|| word.clone(), |word| word.into_owned())
                })
                .collect::<Vec<_>>()
                .join(" ");
            Toast::new(
                notification_id(kind),
                format!("{text} Install it with: {command}"),
            )
            .on_click("Copy Command", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
            })
        }
        (None, Some(homepage)) => Toast::new(notification_id(kind), format!("{text} {homepage}"))
            .on_click("Open Website", move |_, cx| cx.open_url(&homepage)),
        (None, None) => Toast::new(notification_id(kind), text),
    };
    workspace.show_toast(toast, cx);
}

/// Updates the workspace from the end of a run, when it may be gone already.
pub fn update_workspace(
    workspace: &gpui::WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
    update: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    workspace.update_in(cx, update).log_err();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use pretty_assertions::assert_eq;
    use project::{FakeFs, Project};
    use std::cell::RefCell;
    use std::rc::Rc;
    use task::{BeforeLaunchTask, TaskContext, TaskTemplate};

    pub(crate) fn run_config(command: &str, args: &[&str]) -> RunConfig {
        RunConfig {
            name: "t".into(),
            command: command.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: PathBuf::from("/project"),
            env: HashMap::default(),
        }
    }

    fn spawn(command: &str, args: &[&str]) -> SpawnInTerminal {
        SpawnInTerminal {
            label: "label".into(),
            command: Some(command.into()),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            shell: task::Shell::Program("/bin/zsh".into()),
            ..Default::default()
        }
    }

    #[test]
    fn command_lines_survive_being_taken_apart() {
        let task = spawn("go", &["test", "-run", "\\^TestX\\$", "'./a b'"]);
        let config = RunConfig::from_task(&task, Path::new("/project")).unwrap();
        assert_eq!(config.args, ["test", "-run", "^TestX$", "./a b"]);
        assert_eq!(config.cwd, Path::new("/project"));
        let task = config.into_task(&task).unwrap();
        assert_eq!(task.command.as_deref(), Some("go"));
        assert_eq!(
            words::split(&task.args.join(" ")).unwrap(),
            ["test", "-run", "^TestX$", "./a b"]
        );
    }

    #[test]
    fn whole_command_lines_and_assignments_are_read() {
        let mut task = spawn("NODE_ENV=test npm run test -- --bail", &[]);
        task.cwd = Some("packages/app".into());
        let config = RunConfig::from_task(&task, Path::new("/project")).unwrap();
        assert_eq!(config.command, "npm");
        assert_eq!(config.args, ["run", "test", "--", "--bail"]);
        assert_eq!(config.env["NODE_ENV"], "test");
        assert_eq!(config.cwd, Path::new("/project/packages/app"));
        for command in ["a && b", "echo $HOME", "a | b", "a > b"] {
            assert_eq!(
                RunConfig::from_task(&spawn(command, &[]), Path::new("/project")),
                None
            );
        }
    }

    struct FakeTerminal(Rc<RefCell<Vec<SpawnInTerminal>>>);

    impl workspace::TerminalProvider for FakeTerminal {
        fn spawn(
            &self,
            task: SpawnInTerminal,
            _: &mut Window,
            _: &mut gpui::App,
        ) -> gpui::Task<Option<anyhow::Result<std::process::ExitStatus>>> {
            self.0.borrow_mut().push(task);
            gpui::Task::ready(Some(Ok(std::process::ExitStatus::default())))
        }
    }

    async fn workspace(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Rc<RefCell<Vec<SpawnInTerminal>>>,
        &mut VisualTestContext,
    ) {
        cx.update(|cx| {
            let app_state = workspace::AppState::test(cx);
            workspace::init(app_state, cx);
        });
        cx.executor().allow_parking();
        let file_system = FakeFs::new(cx.executor());
        file_system
            .insert_tree(
                "/project",
                serde_json::json!({"a.go": "", "local.env": "TOKEN=secret"}),
            )
            .await;
        let project = Project::test(file_system, ["/project".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let spawned = Rc::default();
        workspace.update(cx, |workspace, _| {
            workspace.set_terminal_provider(FakeTerminal(Rc::clone(&spawned)))
        });
        (workspace, spawned, cx)
    }

    fn resolved(command: &str) -> ResolvedTask {
        TaskTemplate {
            label: "the task".into(),
            command: command.into(),
            ..Default::default()
        }
        .resolve_task("test", &TaskContext::default())
        .unwrap()
    }

    fn start(
        workspace: &Entity<Workspace>,
        command: &str,
        prepare: impl FnOnce(&Path, &RunConfig, &Path) -> Prepared<PathBuf> + Send + 'static,
        cx: &mut VisualTestContext,
    ) -> Rc<RefCell<Option<(PathBuf, ScheduledTaskResult)>>> {
        let result = Rc::new(RefCell::new(None));
        let run = ToolRun {
            kind: "run-tool-test",
            label: |label| format!("{label} with Tool"),
            prepare: Box::new(prepare),
            finished: Box::new({
                let result = result.clone();
                move |report, status, _| *result.borrow_mut() = Some((report, status))
            }),
        };
        workspace.update_in(cx, |workspace, window, cx| {
            run_task_with_tool(
                workspace,
                TaskSourceKind::UserInput,
                resolved(command),
                run,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        result
    }

    #[gpui::test]
    async fn starts_the_changed_command_and_reports_its_end(cx: &mut TestAppContext) {
        let (workspace, spawned, cx) = workspace(cx).await;
        let result = start(
            &workspace,
            "go test ./...",
            |root, config, output| {
                assert_eq!(root, Path::new("/project"));
                assert!(output.is_dir());
                let mut launch = config.clone();
                launch.args.push("-cover profile".into());
                Prepared::Ready {
                    launch: Box::new(launch),
                    report: "report".into(),
                }
            },
            cx,
        );
        assert_eq!(
            *result.borrow(),
            Some(("report".into(), ScheduledTaskResult::Success))
        );
        let spawned = spawned.borrow();
        assert_eq!(spawned.len(), 1);
        assert_eq!(spawned[0].label, "the task with Tool");
        assert_eq!(spawned[0].args, ["test", "./...", "'-cover profile'"]);
        assert!(!spawned[0].show_rerun);
    }

    #[gpui::test]
    async fn honours_the_preparation_of_the_launch(cx: &mut TestAppContext) {
        let (workspace, spawned, cx) = workspace(cx).await;
        let run = |before_launch: Vec<BeforeLaunchTask>, cx: &mut VisualTestContext| {
            let task = TaskTemplate {
                label: "the task".into(),
                command: "go test".into(),
                env_files: vec!["local.env".into()],
                input_file: Some("a.go".into()),
                before_launch,
                ..Default::default()
            }
            .resolve_task("test", &TaskContext::default())
            .unwrap();
            let run = ToolRun {
                kind: "run-tool-test",
                label: |label| label.to_owned(),
                prepare: Box::new(|_, config, _| Prepared::Ready {
                    launch: Box::new(config.clone()),
                    report: PathBuf::new(),
                }),
                finished: Box::new(|_, _, _| {}),
            };
            workspace.update_in(cx, |workspace, window, cx| {
                run_task_with_tool(workspace, TaskSourceKind::UserInput, task, run, window, cx)
            });
            cx.run_until_parked();
        };
        run(vec![BeforeLaunchTask::Command("generate".into())], cx);
        {
            let mut spawned = spawned.borrow_mut();
            assert_eq!(spawned.len(), 2);
            assert_eq!(spawned[0].command.as_deref(), Some("generate"));
            assert_eq!(spawned[1].command.as_deref(), Some("go"));
            assert_eq!(spawned[1].env["TOKEN"], "secret");
            assert_eq!(
                spawned[1].input_file.as_deref(),
                Some(Path::new("/project/a.go"))
            );
            spawned.clear();
        }
        run(vec![BeforeLaunchTask::Run("Gone".into())], cx);
        assert!(spawned.borrow().is_empty());
    }

    #[gpui::test]
    async fn runs_nothing_when_the_tool_cannot_be_used(cx: &mut TestAppContext) {
        let (workspace, spawned, cx) = workspace(cx).await;
        start(
            &workspace,
            "go test",
            |_, _, _| Prepared::MissingTool {
                tool: "tool".into(),
                message: "It is needed.".into(),
                install: Some(vec!["pip".into(), "install".into(), "tool".into()]),
                homepage: None,
            },
            cx,
        );
        let id = notification_id("run-tool-test");
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.has_notification(&id));
            workspace.dismiss_notification(&id, cx);
        });
        start(
            &workspace,
            "go test | cat",
            |_, _, _| panic!("a pipeline cannot be wrapped"),
            cx,
        );
        workspace.update(cx, |workspace, _| {
            assert!(workspace.has_notification(&id));
        });
        assert!(spawned.borrow().is_empty());
    }
}
