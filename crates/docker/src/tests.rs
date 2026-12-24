//! The tree, the actions and the editor against a fake `docker` executable.

use crate::client::{ComposeOperation, ContainerOperation, RunOptions};
use crate::dialogs::{ConnectionDialog, ConnectionKind, RunImageDialog};
use crate::docker_detail::{Content, Tab};
use crate::docker_tree::{DockerTree, NodePath};
use crate::operations::Operations;
use crate::store::{ConnectionStatus, DockerStore};
use crate::test_support::{FakeDocker, wait_until};
use crate::tree::{Group, NodeKey};
use editor::Editor;
use gpui::{Entity, Focusable, Task, TestAppContext, VisualTestContext, prelude::*};
use language::Point;
use multi_buffer::ToPoint as _;
use parking_lot::Mutex;
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;
use task::{Shell, SpawnInTerminal};
use ui::{Context, IntoElement, ParentElement, Render, Styled, Window, div, h_flex, px, v_flex};
use workspace::{AppState, TerminalProvider, Workspace};

const DATABASE: &str = "4f2b8c1d9e0a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c";
const WEB: &str = "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f9a8b";

struct Harness {
    workspace: Entity<Workspace>,
    tree: Entity<DockerTree>,
}

impl Render for Harness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = self.tree.read(cx).detail().clone();
        // The root view of a real window adds the actions of the workspace too.
        self.workspace
            .update(cx, |workspace, cx| workspace.actions(v_flex(), window, cx))
            .size_full()
            .child(
                h_flex()
                    .h(px(700.))
                    .w_full()
                    .items_start()
                    .child(div().w(px(500.)).h_full().child(self.tree.clone()))
                    .child(div().flex_1().h_full().child(detail)),
            )
            .child(div().h(px(500.)).w_full().child(self.workspace.clone()))
    }
}

struct RecordingTerminal(Arc<Mutex<Vec<SpawnInTerminal>>>);

impl TerminalProvider for RecordingTerminal {
    fn spawn(
        &self,
        task: SpawnInTerminal,
        _: &mut Window,
        _: &mut ui::App,
    ) -> Task<Option<anyhow::Result<ExitStatus>>> {
        self.0.lock().push(task);
        Task::ready(Some(Ok(ExitStatus::default())))
    }
}

struct Fixture {
    docker: FakeDocker,
    workspace: Entity<Workspace>,
    tree: Entity<DockerTree>,
    store: Entity<DockerStore>,
    terminals: Arc<Mutex<Vec<SpawnInTerminal>>>,
}

fn init_test(docker: &FakeDocker, cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let executable = docker.executable().to_string_lossy().into_owned();
    cx.update(|cx| {
        let mut settings = SettingsStore::test(cx);
        settings.update_user_settings(cx, |settings| {
            settings.docker.get_or_insert_default().path = Some(executable);
        });
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
    });
}

async fn fixture(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    let docker = FakeDocker::new();
    init_test(&docker, cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/My App",
        json!({
            "Dockerfile": "FROM rust AS build\nRUN cargo build\nFROM debian\n",
            "compose.yaml": "services:\n  db:\n    image: postgres\n  api:\n    image: api\n",
            "main.rs": "fn main() {}\n",
        }),
    )
    .await;
    let project = Project::test(fs.clone(), [Path::new("/My App")], cx).await;
    let app_state = cx.update(AppState::test);
    let terminals = Arc::new(Mutex::new(Vec::new()));
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let workspace = cx.new(|cx| {
            let mut workspace = Workspace::new(None, project.clone(), app_state, window, cx);
            workspace.set_terminal_provider(RecordingTerminal(terminals.clone()));
            workspace
        });
        let tree = cx.new(|cx| DockerTree::new(workspace.downgrade(), project.clone(), window, cx));
        Harness { workspace, tree }
    });
    cx.simulate_resize(gpui::size(px(1400.), px(1200.)));
    let (workspace, tree) = harness.read_with(cx, |harness, _| {
        (harness.workspace.clone(), harness.tree.clone())
    });
    let store = tree.read_with(cx, |tree, _| tree.store.clone());
    (
        Fixture {
            docker,
            workspace,
            tree,
            store,
            terminals,
        },
        cx,
    )
}

impl Fixture {
    fn status(&self, cx: &TestAppContext) -> ConnectionStatus {
        self.store
            .read_with(cx, |store, _| store.connections()[0].status.clone())
    }

    fn is_connected(&self, cx: &TestAppContext) -> bool {
        matches!(self.status(cx), ConnectionStatus::Connected { .. })
    }

    fn set_visible(&self, is_visible: bool, cx: &mut VisualTestContext) {
        self.tree.update_in(cx, |tree, window, cx| {
            tree.set_visible(is_visible, window, cx)
        });
    }

    fn connect(&self, cx: &mut VisualTestContext) {
        self.set_visible(true, cx);
        self.store
            .update(cx, |store, cx| store.connect("Docker", cx));
        wait_until(cx, "the connection", |cx| self.is_connected(cx));
        wait_until(cx, "the events", |_| {
            self.docker.followers("events").len() == 1
        });
    }

    fn select(&self, key: NodeKey, tab: Tab, cx: &mut VisualTestContext) {
        self.tree.update_in(cx, |tree, window, cx| {
            tree.select(path(key), Some(tab), window, cx)
        });
    }

    fn operations(&self) -> Operations {
        Operations {
            store: self.store.clone(),
            workspace: self.workspace.downgrade(),
            connection: "Docker".into(),
        }
    }

    fn wait_for_change(&self, expected: &str, cx: &mut VisualTestContext) {
        wait_until(cx, expected, |_| {
            self.docker.changes().iter().any(|call| call == expected)
        });
    }

    fn terminal_arguments(&self) -> Vec<String> {
        self.terminals
            .lock()
            .iter()
            .map(|task| {
                assert!(task.command.is_none(), "a shell would run the command");
                match &task.shell {
                    Shell::WithArguments { program, args, .. } => {
                        assert_eq!(*program, self.docker.executable().to_string_lossy());
                        args.join(" ")
                    }
                    shell => panic!("unexpected shell {shell:?}"),
                }
            })
            .collect()
    }
}

fn path(key: NodeKey) -> NodePath {
    NodePath {
        connection: "Docker".into(),
        key,
    }
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not shown"));
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
}

fn open_menu(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not shown"));
    for event in [true, false] {
        if event {
            cx.simulate_event(gpui::MouseDownEvent {
                position: bounds.center(),
                button: gpui::MouseButton::Right,
                click_count: 1,
                ..Default::default()
            });
        } else {
            cx.simulate_event(gpui::MouseUpEvent {
                position: bounds.center(),
                button: gpui::MouseButton::Right,
                click_count: 1,
                ..Default::default()
            });
        }
    }
    cx.run_until_parked();
}

#[gpui::test]
async fn nothing_runs_until_the_user_opens_docker(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.set_visible(true, cx);
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fixture.docker.calls(), Vec::<String>::new());
    assert!(cx.debug_bounds("docker-row-Docker").is_some());
    assert!(cx.debug_bounds("docker-row-Images").is_none());

    fixture.tree.update(cx, |tree, cx| {
        tree.toggle(path(NodeKey::Connection), cx);
    });
    wait_until(cx, "the connection", |cx| fixture.is_connected(cx));
    cx.run_until_parked();
    for row in [
        "docker-row-Compose: shop",
        "docker-row-db",
        "docker-row-web",
        "docker-row-Images",
        "docker-row-Networks",
        "docker-row-Volumes",
    ] {
        assert!(cx.debug_bounds(row).is_some(), "{row} is not shown");
    }
    // Images are collapsed at first.
    assert!(cx.debug_bounds("docker-row-postgres:16").is_none());
    fixture.tree.update(cx, |tree, cx| {
        tree.toggle(path(NodeKey::Group(Group::Images)), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("docker-row-postgres:16").is_some());
    assert_eq!(fixture.docker.changes(), Vec::<String>::new());
}

#[gpui::test]
async fn events_refresh_only_what_changed(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    assert_eq!(fixture.docker.count_calls("ps"), 1);
    assert_eq!(fixture.docker.count_calls("image ls"), 1);

    fixture.docker.write("ps", "");
    for _ in 0..5 {
        fixture.docker.append(
            "events",
            r#"{"Type":"container","Action":"destroy","Actor":{"ID":"x","Attributes":{"name":"web"}}}"#,
        );
    }
    wait_until(cx, "the refresh", |cx| {
        fixture.store.read_with(cx, |store, _| {
            store.connections()[0].snapshot.containers.is_empty()
        })
    });
    assert_eq!(fixture.docker.count_calls("image ls"), 1);
    // Usually one; the events may arrive in two reads.
    assert!(fixture.docker.count_calls("ps") <= 3);

    // Without events nothing is read, however much time passes.
    let calls = fixture.docker.calls().len();
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fixture.docker.calls().len(), calls);
}

#[gpui::test]
async fn hiding_the_tool_window_ends_every_process(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    fixture.select(NodeKey::Container(DATABASE.into()), Tab::Log, cx);
    wait_until(cx, "the log", |_| {
        fixture.docker.followers("logs").len() == 1
    });

    fixture.set_visible(false, cx);
    wait_until(cx, "the end of the processes", |_| {
        fixture.docker.followers("logs").is_empty() && fixture.docker.followers("events").is_empty()
    });

    fixture.set_visible(true, cx);
    wait_until(cx, "the processes", |_| {
        fixture.docker.followers("events").len() == 1 && fixture.docker.followers("logs").len() == 1
    });

    fixture
        .store
        .update(cx, |store, cx| store.disconnect("Docker", cx));
    wait_until(cx, "the end of the processes", |_| {
        fixture.docker.followers("logs").is_empty() && fixture.docker.followers("events").is_empty()
    });
    assert_eq!(fixture.status(cx), ConnectionStatus::Disconnected);
}

#[gpui::test]
async fn a_stopped_daemon_is_explained_once(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.docker.set_running(false);
    fixture.set_visible(true, cx);
    fixture
        .store
        .update(cx, |store, cx| store.connect("Docker", cx));
    wait_until(cx, "the status", |cx| {
        matches!(fixture.status(cx), ConnectionStatus::Unavailable(_))
    });
    let ConnectionStatus::Unavailable(message) = fixture.status(cx) else {
        unreachable!()
    };
    assert!(message.contains("Cannot connect"), "{message}");
    cx.run_until_parked();
    assert!(cx.debug_bounds("docker-message").is_some());

    // No second attempt until the user asks for one.
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fixture.docker.calls().len(), 1);
    assert!(!cx.has_pending_prompt());

    fixture.docker.set_running(true);
    fixture
        .store
        .update(cx, |store, cx| store.connect("Docker", cx));
    wait_until(cx, "the connection", |cx| fixture.is_connected(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("docker-message").is_none());
}

#[gpui::test]
async fn a_missing_docker_is_explained(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    std::fs::remove_file(fixture.docker.executable()).unwrap();
    fixture.set_visible(true, cx);
    fixture
        .store
        .update(cx, |store, cx| store.connect("Docker", cx));
    wait_until(cx, "the status", |cx| {
        fixture.status(cx) == ConnectionStatus::NotInstalled
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("docker-message").is_some());
}

#[gpui::test]
async fn a_list_that_fails_does_not_hide_the_others(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.docker.write("fail", "image ls");
    fixture.connect(cx);
    fixture.store.read_with(cx, |store, _| {
        let connection = &store.connections()[0];
        assert_eq!(connection.snapshot.containers.len(), 2);
        assert!(connection.errors["Images"].contains("it did not work"));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("docker-message").is_some());
}

#[gpui::test]
async fn containers_change_from_the_menu(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    cx.run_until_parked();

    open_menu("docker-row-db", cx);
    assert!(cx.debug_bounds("MENU_ITEM-Start").is_none());
    click("MENU_ITEM-Restart", cx);
    fixture.wait_for_change(&format!("container restart {DATABASE}"), cx);

    open_menu("docker-row-web", cx);
    assert!(cx.debug_bounds("MENU_ITEM-Stop").is_none());
    click("MENU_ITEM-Start", cx);
    fixture.wait_for_change(&format!("container start {WEB}"), cx);

    for (operation, verb) in [
        (ContainerOperation::Stop, "stop"),
        (ContainerOperation::Pause, "pause"),
        (ContainerOperation::Unpause, "unpause"),
    ] {
        cx.update(|window, cx| {
            fixture
                .operations()
                .change_containers(vec![DATABASE.into()], operation, window, cx)
        });
        fixture.wait_for_change(&format!("container {verb} {DATABASE}"), cx);
    }
    wait_until(cx, "the end of the changes", |cx| {
        fixture.store.read_with(cx, |store, _| {
            store.connections()[0].progress(DATABASE).is_none()
        })
    });
}

#[gpui::test]
async fn removing_asks_first(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    cx.run_until_parked();

    open_menu("docker-row-db", cx);
    click("MENU_ITEM-Remove…", cx);
    let (title, detail) = cx.pending_prompt().expect("a question");
    assert!(title.contains("shop-db-1"));
    assert!(detail.contains("lost"));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fixture.docker.changes(), Vec::<String>::new());

    let volume = NodeKey::Volume("shop_pgdata".into());
    cx.update(|window, cx| fixture.operations().remove(volume, window, cx));
    cx.run_until_parked();
    let (_, detail) = cx.pending_prompt().expect("a question");
    assert!(detail.contains("All data") && detail.contains("shop_pgdata"));
    cx.simulate_prompt_answer("Remove");
    fixture.wait_for_change("volume rm shop_pgdata", cx);
}

#[gpui::test]
async fn taking_a_project_down_asks_and_keeps_volumes(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    cx.run_until_parked();

    open_menu("docker-row-Compose: shop", cx);
    click("MENU_ITEM-Down with Volumes…", cx);
    let (_, detail) = cx.pending_prompt().expect("a question");
    assert!(detail.contains("shop_pgdata"));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(fixture.terminals.lock().is_empty());

    cx.update(|window, cx| {
        fixture
            .operations()
            .compose("shop".into(), ComposeOperation::Down, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Take Down");
    wait_until(cx, "the terminal", |_| !fixture.terminals.lock().is_empty());
    assert_eq!(
        fixture.terminal_arguments(),
        ["compose --project-name shop down"]
    );
    assert_eq!(fixture.docker.changes(), Vec::<String>::new());
}

#[gpui::test]
async fn a_terminal_opens_in_a_container(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    cx.run_until_parked();
    open_menu("docker-row-db", cx);
    click("MENU_ITEM-Open Terminal", cx);
    wait_until(cx, "the terminal", |_| !fixture.terminals.lock().is_empty());
    let arguments = fixture.terminal_arguments();
    assert!(
        arguments[0].starts_with(&format!("exec --interactive --tty {DATABASE} sh")),
        "{arguments:?}"
    );
}

#[gpui::test]
async fn secrets_are_hidden_until_asked_for(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.docker.write(
        "inspect",
        r#"[{"Config":{"Env":["POSTGRES_PASSWORD=hunter2","LANG=C"]},"State":{"Running":true}}]"#,
    );
    fixture.connect(cx);
    fixture.select(NodeKey::Container(DATABASE.into()), Tab::Inspect, cx);
    let detail = fixture.tree.read_with(cx, |tree, _| tree.detail().clone());
    wait_until(cx, "the inspection", |cx| {
        detail.read_with(cx, |detail, cx| detail.inspect_text(cx).is_some())
    });
    let text = |cx: &mut VisualTestContext| {
        detail
            .read_with(cx, |detail, cx| detail.inspect_text(cx))
            .unwrap()
    };
    assert!(text(cx).contains("LANG=C"));
    assert!(!text(cx).contains("hunter2"));
    detail.update_in(cx, |detail, window, cx| {
        detail.set_show_secrets(true, window, cx)
    });
    assert!(text(cx).contains("hunter2"));

    // Another selection hides them again.
    fixture.select(NodeKey::Container(WEB.into()), Tab::Overview, cx);
    fixture.select(NodeKey::Container(DATABASE.into()), Tab::Inspect, cx);
    wait_until(cx, "the inspection", |cx| {
        detail.read_with(cx, |detail, cx| detail.inspect_text(cx).is_some())
    });
    assert!(!text(cx).contains("hunter2"));
}

#[gpui::test]
async fn the_log_is_followed_while_its_tab_is_open(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    fixture.select(NodeKey::Container(DATABASE.into()), Tab::Log, cx);
    fixture.docker.append("logs", "ready to accept connections");
    let detail = fixture.tree.read_with(cx, |tree, _| tree.detail().clone());
    let terminal = detail.read_with(cx, |detail, cx| match &detail.content {
        Content::Log(log) => log.read(cx).terminal.clone(),
        _ => panic!("the log is not shown"),
    });
    wait_until(cx, "the log", |cx| {
        terminal.read_with(cx, |terminal, _| {
            terminal.get_content().contains("ready to accept")
        })
    });
    detail.update_in(cx, |detail, window, cx| {
        detail.select_tab(Tab::Overview, window, cx)
    });
    wait_until(cx, "the end of the log", |_| {
        fixture.docker.followers("logs").is_empty()
    });
    assert_eq!(fixture.docker.followers("events").len(), 1);
}

#[gpui::test]
async fn statistics_are_followed_while_their_tab_is_open(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    fixture.connect(cx);
    fixture.select(NodeKey::Container(DATABASE.into()), Tab::Stats, cx);
    let detail = fixture.tree.read_with(cx, |tree, _| tree.detail().clone());
    for cpu in ["1.5%", "2.5%"] {
        fixture.docker.append(
            "stats",
            &format!(
                r#"{{"CPUPerc":"{cpu}","MemUsage":"10MiB / 1GiB","MemPerc":"1%","NetIO":"1kB / 2kB","BlockIO":"0B / 0B","PIDs":"3"}}"#
            ),
        );
    }
    wait_until(cx, "the samples", |cx| {
        detail.read_with(cx, |detail, cx| match &detail.content {
            Content::Stats(stats) => stats.read(cx).samples.len() == 2,
            _ => false,
        })
    });
    // Draws the charts.
    cx.run_until_parked();
    fixture.select(NodeKey::Group(Group::Images), Tab::Overview, cx);
    wait_until(cx, "the end of the statistics", |_| {
        fixture.docker.followers("stats").is_empty()
    });

    fixture.select(NodeKey::Container(WEB.into()), Tab::Stats, cx);
    cx.run_until_parked();
    assert_eq!(fixture.docker.count_calls("stats"), 1);
}

#[gpui::test]
async fn running_an_image_replaces_a_container_only_when_agreed(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let options = |name: &str| RunOptions {
        image: "nginx:1.27".into(),
        name: Some(name.into()),
        ports: vec!["8080:80".into()],
        ..Default::default()
    };
    cx.update(|window, cx| fixture.operations().run_image(options("new"), window, cx));
    wait_until(cx, "the container", |_| {
        fixture.docker.count_calls("run") == 1
    });
    assert!(!cx.has_pending_prompt());

    cx.update(|window, cx| fixture.operations().run_image(options("web"), window, cx));
    wait_until(cx, "the question", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fixture.docker.changes().len(), 1);

    cx.update(|window, cx| fixture.operations().run_image(options("web"), window, cx));
    wait_until(cx, "the question", |cx| cx.has_pending_prompt());
    cx.simulate_prompt_answer("Replace");
    wait_until(cx, "the container", |_| {
        fixture.docker.count_calls("run") == 2
    });
    let changes = fixture.docker.changes();
    assert!(
        changes[1].contains("rm --force") && changes[1].contains(WEB),
        "{changes:?}"
    );
}

#[gpui::test]
async fn the_run_dialog_reads_lists(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let dialog = cx.update(|window, cx| {
        cx.new(|cx| RunImageDialog::new(fixture.operations(), "team/my-app:1".into(), window, cx))
    });
    dialog.update_in(cx, |dialog, window, cx| {
        for (field, text) in [
            (&dialog.ports, "8080:80, 5432:5432"),
            (&dialog.environment, "A=1 B=\"two words\""),
            (&dialog.volumes, "data:/data"),
            (&dialog.command, "sh -c 'echo hi'"),
        ] {
            field.update(cx, |field, cx| field.set_text(text, window, cx));
        }
        let options = dialog.options(cx).unwrap();
        assert_eq!(options.name.as_deref(), Some("my-app"));
        assert_eq!(options.ports, ["8080:80", "5432:5432"]);
        assert_eq!(options.environment, ["A=1", "B=two words"]);
        assert_eq!(options.volumes, ["data:/data"]);
        assert_eq!(options.command, ["sh", "-c", "echo hi"]);

        dialog
            .environment
            .update(cx, |field, cx| field.set_text("A=\"1", window, cx));
        assert!(dialog.options(cx).is_err());
    });
}

#[gpui::test]
async fn connections_are_saved_to_the_settings(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let dialog = cx.update(|window, cx| {
        cx.new(|cx| ConnectionDialog::new(fixture.workspace.downgrade(), None, window, cx))
    });
    dialog.update_in(cx, |dialog, window, cx| {
        assert!(dialog.content(cx).is_err());
        dialog
            .name
            .update(cx, |field, cx| field.set_text("Build", window, cx));
        dialog.kind = ConnectionKind::Tcp;
        assert!(dialog.content(cx).is_err());
        dialog.host.update(cx, |field, cx| {
            field.set_text("tcp://build:2376", window, cx)
        });
        dialog
            .tls_certificates
            .update(cx, |field, cx| field.set_text("/certs", window, cx));
        let content = dialog.content(cx).unwrap();
        assert_eq!(content.host.as_deref(), Some("tcp://build:2376"));
        assert_eq!(content.tls_certificates.as_deref(), Some("/certs"));
        crate::dialogs::save_connection(&fixture.workspace.downgrade(), None, Some(content), cx);
    });
    cx.run_until_parked();
    let fs = fixture
        .workspace
        .read_with(cx, |workspace, _| workspace.app_state().fs.clone());
    let text = fs.load(paths::settings_file()).await.unwrap();
    // The connection that was shown without any settings stays.
    assert!(text.contains("\"Docker\""), "{text}");
    assert!(text.contains("tcp://build:2376"), "{text}");
}

async fn open_editor(fixture: &Fixture, name: &str, cx: &mut VisualTestContext) -> Entity<Editor> {
    let file = Path::new("/My App").join(name);
    let item = fixture
        .workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(file, Default::default(), window, cx)
        })
        .await
        .unwrap();
    let editor = item.downcast::<Editor>().unwrap();
    editor.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    editor
}

fn gutter(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<String> {
    editor.read_with(cx, |editor, _| {
        editor
            .gutter_run_buttons()
            .iter()
            .map(|action| action.tooltip.to_string())
            .collect()
    })
}

#[gpui::test]
async fn container_files_have_run_buttons(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let editor = open_editor(&fixture, "main.rs", cx).await;
    assert!(gutter(&editor, cx).is_empty());

    let editor = open_editor(&fixture, "compose.yaml", cx).await;
    assert_eq!(
        gutter(&editor, cx),
        ["Run All Services", "Run Service “db”", "Run Service “api”"]
    );
    cx.dispatch_action(crate::ComposeUp);
    wait_until(cx, "the terminal", |_| fixture.terminals.lock().len() == 1);

    let editor = open_editor(&fixture, "Dockerfile", cx).await;
    assert_eq!(
        gutter(&editor, cx),
        ["Build Stage “build”", "Build or Run Dockerfile"]
    );
    cx.dispatch_action(crate::BuildImage);
    wait_until(cx, "the terminal", |_| fixture.terminals.lock().len() == 2);
    let arguments = fixture.terminal_arguments();
    assert_eq!(
        arguments[0],
        "compose --file /My App/compose.yaml up --detach"
    );
    assert!(
        arguments[1].starts_with("build ") && arguments[1].contains("my-app:latest"),
        "{arguments:?}"
    );

    // A button follows its line at once, before the file is read again.
    let button_lines = |cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .gutter_run_buttons()
                .iter()
                .map(|button| button.position.to_point(&snapshot).row)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(button_lines(cx), [0, 2]);
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(1, 0)..Point::new(1, 0)])
        });
        editor.insert("WORKDIR /src\n", window, cx);
    });
    assert_eq!(button_lines(cx), [0, 3]);

    // The menu of a button.
    let on_click = editor.read_with(cx, |editor, _| {
        editor.gutter_run_buttons()[0].on_click.clone()
    });
    cx.update(|window, cx| on_click(window, cx));
    cx.run_until_parked();
    click("MENU_ITEM-Build Stage “build”", cx);
    wait_until(cx, "the terminal", |_| fixture.terminals.lock().len() == 3);
    let arguments = fixture.terminal_arguments();
    assert!(arguments[2].contains("--target build"), "{arguments:?}");

    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("FROM debian\n", window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(gutter(&editor, cx), ["Build or Run Dockerfile"]);
}

#[gpui::test]
async fn run_buttons_of_other_features_stay(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let editor = open_editor(&fixture, "main.rs", cx).await;
    editor.update_in(cx, |editor, window, cx| {
        let position = editor
            .buffer()
            .read(cx)
            .snapshot(cx)
            .anchor_before(Point::zero());
        let button = editor::GutterRunButton {
            position,
            status: None,
            tooltip: "Send Request".into(),
            on_click: std::rc::Rc::new(|_, _| {}),
        };
        editor.set_gutter_run_buttons(vec![button], cx);
        editor.insert("// edited\n", window, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(gutter(&editor, cx), ["Send Request"]);
}

#[gpui::test]
async fn nothing_runs_in_an_untrusted_project(cx: &mut TestAppContext) {
    let docker = FakeDocker::new();
    init_test(&docker, cx);
    cx.update(|cx| project::trusted_worktrees::init(Default::default(), cx));
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/project", json!({ "Dockerfile": "FROM debian\n" }))
        .await;
    let project = Project::test_with_worktree_trust(fs, [Path::new("/project")], cx).await;
    let store = cx.new(|cx| DockerStore::new(project.clone(), cx));
    store.update(cx, |store, cx| {
        assert!(store.unsupported_reason(cx).is_some());
        store.set_visible(true, cx);
        store.set_expanded("Docker", true, cx);
        store.connect("Docker", cx);
    });
    let change = store.update(cx, |store, cx| {
        store.change_containers("Docker", vec!["a".into()], ContainerOperation::Stop, cx)
    });
    assert!(change.await.is_err());
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(docker.calls(), Vec::<String>::new());
}
