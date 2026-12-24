//! Tests of the views, against a server on this computer.

use crate::{
    AddPublicEnvironment, CopyAsCurl, HttpClient, HttpClientPanel, HttpClientToolbar, NewRequest,
    RequestFile, RunAllRequests, RunRequest, StopRequest, client::Target,
};
use editor::{Editor, HighlightKey};
use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, UpdateGlobal as _, VisualContext as _,
    VisualTestContext, WindowHandle,
};
use language::Point;
use project::{
    Project,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use settings::SettingsStore;
use std::{
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use workspace::{MultiWorkspace, ToolbarItemLocation, ToolbarItemView as _, Workspace};

/// Serves on 127.0.0.1 and reports the head of each request.
struct Server {
    url: String,
    requests: mpsc::Receiver<String>,
}

impl Server {
    fn new(respond: impl Fn(&str, &mut TcpStream) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                if sender.send(request.clone()).is_err() {
                    return;
                }
                respond(&request, &mut stream);
            }
        });
        Self { url, requests }
    }

    fn responding(content_type: &'static str, body: &'static [u8]) -> Self {
        Self::new(move |_, stream| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        })
    }

    /// The first lines of the requests received since the last call.
    fn seen(&self) -> Vec<String> {
        self.requests
            .try_iter()
            .map(|request| request.lines().next().unwrap_or_default().to_owned())
            .collect()
    }
}

struct Fixture {
    folder: PathBuf,
    data: tempfile::TempDir,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    panel: Entity<HttpClientPanel>,
    client: Entity<HttpClient>,
    _folder: tempfile::TempDir,
}

impl Fixture {
    async fn new<'a>(
        files: &[(&str, &str)],
        is_trusted: bool,
        cx: &'a mut TestAppContext,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().canonicalize().unwrap();
        for (name, text) in files {
            std::fs::write(folder.join(name), text).unwrap();
        }
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            gpui_tokio::init(cx);
            editor::init(cx);
        });
        let fs = fs::RealFs::new(None, cx.executor());
        let roots = [folder.as_path()];
        cx.update(|cx| {
            trusted_worktrees::init(Default::default(), cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.session.get_or_insert_default().trust_all_worktrees = Some(is_trusted);
                });
            });
        });
        let project = Project::test_with_worktree_trust(fs, roots, cx).await;
        project.update(cx, |project, cx| crate::init(project.languages(), cx));
        let window: WindowHandle<MultiWorkspace> =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let data = tempfile::tempdir().unwrap();
        let client = cx.update(|cx| HttpClient::for_project(&project, cx));
        client.update(cx, |client, _| {
            client.set_data_directory(data.path().to_path_buf())
        });
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = HttpClientPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        (
            Self {
                folder,
                data,
                project,
                workspace,
                panel,
                client,
                _folder: temporary,
            },
            cx,
        )
    }

    async fn open(&self, name: &str, cx: &mut VisualTestContext) -> Entity<Editor> {
        let path = self.folder.join(name);
        let item = self
            .workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap();
        let editor = item.downcast::<Editor>().unwrap();
        settle(cx);
        editor
    }

    fn wait_until(
        &self,
        what: &str,
        cx: &mut VisualTestContext,
        condition: impl Fn(&Self, &mut VisualTestContext) -> bool,
    ) {
        for _ in 0..1000 {
            settle(cx);
            if condition(self, cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting until {what}");
    }

    fn wait_for_responses(&self, count: usize, cx: &mut VisualTestContext) {
        self.wait_until("the responses arrived", cx, |this, cx| {
            this.client.read_with(cx, |client, _| {
                client.running().is_none() && client.entries().len() == count
            })
        });
    }

    fn shown(&self, cx: &mut VisualTestContext) -> String {
        settle(cx);
        self.panel
            .read_with(cx, |panel, cx| panel.shown_for_test(cx))
    }

    fn has_notification(&self, cx: &mut VisualTestContext) -> bool {
        self.workspace
            .read_with(cx, |workspace, _| !workspace.notification_ids().is_empty())
    }
}

fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
}

fn tooltips(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<String> {
    editor.read_with(cx, |editor, _| {
        editor
            .gutter_run_buttons()
            .iter()
            .map(|button| button.tooltip.to_string())
            .collect()
    })
}

fn click_run_button(editor: &Entity<Editor>, index: usize, cx: &mut VisualTestContext) {
    let on_click = editor.read_with(cx, |editor, _| {
        editor.gutter_run_buttons()[index].on_click.clone()
    });
    cx.update(|window, cx| on_click(window, cx));
}

fn put_caret(editor: &Entity<Editor>, row: u32, column: u32, cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        editor.change_selections(Default::default(), window, cx, |selections| {
            let point = Point::new(row, column);
            selections.select_ranges([point..point]);
        });
    });
    cx.run_until_parked();
}

fn request_file(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Entity<RequestFile> {
    cx.update(|_, cx| RequestFile::of(editor, cx)).unwrap()
}

#[gpui::test]
async fn a_request_is_sent_from_the_gutter_only(cx: &mut TestAppContext) {
    let server = Server::responding("application/json", br#"{"id":1,"name":"Ada"}"#);
    let text = format!(
        "### First\nGET {0}/first\n\n###\nGET {0}/second\nAuthorization: Bearer hunter22\n",
        server.url
    );
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    assert_eq!(
        tooltips(&editor, cx),
        [
            "Run 'First'".to_owned(),
            format!("Run 'GET {}/second'", server.url)
        ]
    );

    // Nothing is sent by opening, moving the caret, or typing.
    put_caret(&editor, 1, 0, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.move_down(&Default::default(), window, cx);
        editor.insert("\n", window, cx);
    });
    settle(cx);
    std::thread::sleep(Duration::from_millis(50));
    assert!(server.seen().is_empty());
    assert!(!fixture.panel_is_open(cx));

    click_run_button(&editor, 1, cx);
    fixture.wait_for_responses(1, cx);
    assert_eq!(server.seen(), ["GET /second HTTP/1.1"]);
    assert!(fixture.panel_is_open(cx));
    assert!(
        editor.update_in(cx, |editor, window, cx| editor
            .focus_handle(cx)
            .is_focused(window)),
        "the editor keeps the focus"
    );
    assert_eq!(fixture.shown(cx), "{\n  \"id\": 1,\n  \"name\": \"Ada\"\n}");
    assert!(cx.debug_bounds("http-client-content").is_some());

    // The history is outside of the project, and has no credentials.
    let names: Vec<_> = std::fs::read_dir(&fixture.folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["api.http"]);
    let saved = all_text(fixture.data.path());
    assert!(saved.contains("/second"));
    assert!(!saved.contains("hunter22"), "{saved}");
}

impl Fixture {
    fn panel_is_open(&self, cx: &mut VisualTestContext) -> bool {
        self.workspace.read_with(cx, |workspace, cx| {
            workspace
                .bottom_dock()
                .read(cx)
                .visible_panel()
                .is_some_and(|panel| panel.panel_id() == self.panel.entity_id())
        })
    }
}

fn all_text(folder: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            text.push_str(&all_text(&path));
        } else {
            text.push_str(&String::from_utf8_lossy(&std::fs::read(path).unwrap()));
        }
    }
    text
}

#[gpui::test]
async fn a_button_runs_its_own_request_after_edits_above_it(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!("GET {0}/a\n\n###\nGET {0}/b\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    put_caret(&editor, 0, 0, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.insert(&format!("GET {}/new\n\n###\n", server.url), window, cx);
    });
    // The buttons were not computed again yet.
    click_run_button(&editor, 1, cx);
    fixture.wait_for_responses(1, cx);
    assert_eq!(server.seen(), ["GET /b HTTP/1.1"]);
    assert_eq!(tooltips(&editor, cx).len(), 3);
}

#[gpui::test]
async fn the_chosen_environment_fills_in_the_variables(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let environments = format!(
        r#"{{"dev": {{"host": "{0}/dev"}}, "prod": {{"host": "{0}/prod", "token": "t"}}}}"#,
        server.url
    );
    let (fixture, cx) = Fixture::new(
        &[
            ("api.http", "GET {{host}}/x?token={{token}}&id={{$uuid}}\n"),
            ("http-client.env.json", &environments),
        ],
        true,
        cx,
    )
    .await;
    let editor = fixture.open("api.http", cx).await;
    let file = request_file(&editor, cx);
    let toolbar = cx.new(|_| HttpClientToolbar::new());
    let location = toolbar.update_in(cx, |toolbar, window, cx| {
        toolbar.set_active_pane_item(Some(&editor), window, cx)
    });
    assert_eq!(location, ToolbarItemLocation::Secondary);
    fixture.wait_until("the environments are read", cx, |_, cx| {
        file.read_with(cx, |file, _| file.environments() == ["dev", "prod"])
    });
    let unresolved = |cx: &mut VisualTestContext| {
        file.read_with(cx, |file, _| {
            file.unresolved()
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(unresolved(cx), ["host", "token"]);

    // Without an environment the variables have no value: nothing is sent and the user is told.
    put_caret(&editor, 0, 0, cx);
    cx.dispatch_action(RunRequest);
    fixture.wait_until("the user is told", cx, |this, cx| this.has_notification(cx));
    assert!(server.seen().is_empty());

    file.update(cx, |file, cx| {
        file.set_environment(Some("dev".to_owned()), cx)
    });
    fixture.wait_until("the environment is read", cx, |_, cx| {
        unresolved(cx) == ["token"]
    });
    file.update(cx, |file, cx| {
        file.set_environment(Some("prod".to_owned()), cx)
    });
    fixture.wait_until("the environment is read", cx, |_, cx| {
        unresolved(cx).is_empty()
    });
    cx.dispatch_action(RunRequest);
    fixture.wait_for_responses(1, cx);
    let seen = server.seen();
    assert!(
        seen.len() == 1 && seen[0].starts_with("GET /prod/x?token=t&id="),
        "{seen:?}"
    );

    // An environment that is gone is not used.
    std::fs::write(
        fixture.folder.join("http-client.env.json"),
        r#"{"dev": {}}"#,
    )
    .unwrap();
    file.update(cx, |file, cx| file.load_environments(cx));
    fixture.wait_until("the environments are read", cx, |_, cx| {
        file.read_with(cx, |file, _| file.environments() == ["dev"])
    });
    assert_eq!(file.update(cx, |file, cx| file.environment(cx)), None);
}

#[gpui::test]
async fn all_requests_of_a_file_are_sent(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!("GET {0}/a\n\n###\nGET {0}/b\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.rest", &text)], true, cx).await;
    let editor = fixture.open("api.rest", cx).await;
    put_caret(&editor, 0, 0, cx);
    cx.dispatch_action(RunAllRequests);
    fixture.wait_for_responses(2, cx);
    assert_eq!(server.seen(), ["GET /a HTTP/1.1", "GET /b HTTP/1.1"]);
    let urls = fixture.client.read_with(cx, |client, _| {
        client
            .entries()
            .iter()
            .map(|entry| entry.url.clone())
            .collect::<Vec<_>>()
    });
    assert!(urls[0].ends_with("/b"), "newest first: {urls:?}");

    // The older one is read back from the history once it is selected.
    fixture.client.update(cx, |client, cx| {
        let id = client.entries()[1].id.clone();
        client.select(&id, cx);
    });
    assert_eq!(fixture.shown(cx), "ok");
    fixture
        .client
        .update(cx, |client, cx| client.clear_history(cx));
    fixture.wait_until("the history is cleared", cx, |this, _| {
        !all_text(this.data.path()).contains("/a")
    });
    fixture
        .client
        .update(cx, |client, cx| client.reload_history(cx));
    settle(cx);
    assert!(
        fixture
            .client
            .read_with(cx, |client, _| client.entries().is_empty())
    );
    assert_eq!(fixture.shown(cx), "");
}

#[gpui::test]
async fn a_request_can_be_stopped(cx: &mut TestAppContext) {
    let (closed_sender, closed) = mpsc::channel();
    let server = Server::new(move |_, stream| {
        // Returns when the client closes the connection, as nothing is answered.
        let result = stream.read(&mut [0; 16]);
        closed_sender.send(matches!(result, Ok(0) | Err(_))).ok();
    });
    let text = format!("GET {0}/slow\n\n###\nGET {0}/next\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    put_caret(&editor, 0, 0, cx);
    cx.dispatch_action(RunAllRequests);
    let first = server
        .requests
        .recv_timeout(Duration::from_secs(10))
        .unwrap();
    assert!(first.starts_with("GET /slow"));
    settle(cx);
    assert!(cx.debug_bounds("http-client-running").is_some());

    cx.dispatch_action(StopRequest);
    assert!(closed.recv_timeout(Duration::from_secs(10)).unwrap());
    settle(cx);
    assert!(fixture.client.read_with(cx, |client, _| {
        client.running().is_none() && client.entries().is_empty()
    }));
    assert!(cx.debug_bounds("http-client-running").is_none());
    assert!(!fixture.has_notification(cx), "stopping is not an error");
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.seen().is_empty(), "the next request is not sent");
}

#[gpui::test]
async fn nothing_is_sent_from_a_project_without_trust(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!("GET {}/a\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], false, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    settle(cx);
    std::thread::sleep(Duration::from_millis(100));
    settle(cx);
    assert!(server.seen().is_empty());
    assert!(fixture.has_notification(cx));

    let worktree_store = fixture
        .project
        .read_with(cx, |project, _| project.worktree_store());
    cx.update(|_, cx| {
        TrustedWorktrees::try_get_global(cx)
            .unwrap()
            .update(cx, |trusted, cx| {
                trusted.trust(
                    &worktree_store,
                    [PathTrust::AbsPath(fixture.folder.clone())]
                        .into_iter()
                        .collect(),
                    cx,
                )
            });
    });
    settle(cx);
    assert!(
        server.seen().is_empty(),
        "trust alone does not send the request"
    );
    click_run_button(&editor, 0, cx);
    fixture.wait_for_responses(1, cx);
    assert_eq!(server.seen().len(), 1);
}

#[gpui::test]
async fn nothing_is_sent_from_a_shared_project(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!("GET {}/a\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    fixture
        .project
        .update(cx, |project, _| project.mark_as_collab_for_testing());
    click_run_button(&editor, 0, cx);
    fixture.wait_until("the user is told", cx, |this, cx| this.has_notification(cx));
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.seen().is_empty());
}

#[gpui::test]
async fn the_parts_of_a_response_are_shown(cx: &mut TestAppContext) {
    let server = Server::responding("application/json", br#"{"a":[1,2]}"#);
    let text = format!(
        "POST {}/items\nX-Extra: yes\n\n{{\"b\": 1}}\n\n> {{%\nclient.log(1)\n%}}\n",
        server.url
    );
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    fixture.wait_for_responses(1, cx);
    assert_eq!(fixture.shown(cx), "{\n  \"a\": [\n    1,\n    2\n  ]\n}");
    fixture.panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.tests_label_for_test(cx).as_deref(), Some("Tests"));
        let notices = panel.notices_for_test(cx);
        assert!(
            !notices.iter().any(|notice| notice.contains("script")),
            "{notices:?}"
        );
    });

    cx.focus(&fixture.panel);
    cx.dispatch_action(crate::panel::ToggleRawResponse);
    assert_eq!(fixture.shown(cx), r#"{"a":[1,2]}"#);
    cx.dispatch_action(crate::panel::CopyResponse);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(r#"{"a":[1,2]}"#));

    cx.dispatch_action(search::buffer_search::Deploy::find());
    settle(cx);
    assert!(
        fixture
            .panel
            .read_with(cx, |panel, cx| panel.is_searching_for_test(cx))
    );

    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.show_headers_for_test(window, cx)
    });
    assert!(
        fixture
            .shown(cx)
            .to_lowercase()
            .contains("content-type: application/json\n")
    );
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.show_request_for_test(window, cx)
    });
    let request = fixture.shown(cx);
    assert!(request.starts_with("POST http://127.0.0.1:"), "{request}");
    assert!(request.contains("X-Extra: yes\n"), "{request}");
    assert!(request.ends_with("\n{\"b\": 1}"), "{request}");
}

#[gpui::test]
async fn bodies_that_are_not_text_are_named(cx: &mut TestAppContext) {
    let server = Server::responding("application/octet-stream", &[0, 159, 146, 150]);
    let text = format!("GET {}/file\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    fixture.wait_for_responses(1, cx);
    assert_eq!(
        fixture.shown(cx),
        "Binary response: application/octet-stream, 4 B"
    );

    let target = fixture.data.path().join("saved.bin");
    cx.focus(&fixture.panel);
    cx.dispatch_action(crate::panel::SaveResponse);
    cx.simulate_new_path_selection(|_| Some(target.clone()));
    fixture.wait_until("the body is saved", cx, |_, _| {
        std::fs::read(&target).is_ok_and(|bytes| bytes == [0, 159, 146, 150])
    });
}

#[gpui::test]
async fn an_image_is_shown_as_one(cx: &mut TestAppContext) {
    // One transparent pixel.
    const PIXEL: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
    let server = Server::responding("image/gif", PIXEL);
    let text = format!("GET {}/pixel\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    fixture.wait_for_responses(1, cx);
    assert_eq!(fixture.shown(cx), "<image>");
}

#[gpui::test]
async fn responses_stay_in_memory_when_the_history_is_off(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!("GET {}/a\n", server.url);
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.http_client.get_or_insert_default().save_history = Some(false);
            });
        });
    });
    let editor = fixture.open("api.http", cx).await;
    for count in 1..=6 {
        click_run_button(&editor, 0, cx);
        fixture.wait_until("the response arrived", cx, |this, cx| {
            this.client.read_with(cx, |client, _| {
                client.running().is_none() && client.entries().len() == count.min(4)
            })
        });
        assert_eq!(server.requests.recv().unwrap().lines().count(), 5);
    }
    assert_eq!(fixture.shown(cx), "ok");
    assert_eq!(all_text(fixture.data.path()), "");
}

#[gpui::test]
async fn an_unsaved_file_uses_the_project_folder(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let environments = format!(r#"{{"dev": {{"host": "{}"}}}}"#, server.url);
    let (fixture, cx) = Fixture::new(&[("http-client.env.json", &environments)], true, cx).await;
    cx.dispatch_action(NewRequest);
    settle(cx);
    let editor = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx).unwrap()
    });
    assert_eq!(
        tooltips(&editor, cx),
        ["Run 'Example request'"],
        "the template is one request"
    );
    let file = request_file(&editor, cx);
    fixture.wait_until("the environments are read", cx, |_, cx| {
        file.read_with(cx, |file, _| file.environments() == ["dev"])
    });
    file.update(cx, |file, cx| {
        file.set_environment(Some("dev".to_owned()), cx)
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("GET {{host}}/unsaved\n", window, cx)
    });
    settle(cx);
    file.update(cx, |file, cx| file.run(Target::All, cx));
    fixture.wait_for_responses(1, cx);
    assert_eq!(server.seen(), ["GET /unsaved HTTP/1.1"]);

    // There is no folder for an environment file yet.
    cx.dispatch_action(AddPublicEnvironment);
    fixture.wait_until("the user is told", cx, |this, cx| this.has_notification(cx));
}

#[gpui::test]
async fn curl_commands_are_pasted_and_copied(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(&[("api.http", ""), ("notes.txt", "")], true, cx).await;
    let command = "curl -H 'Accept: text/plain' 'http://127.0.0.1:1/a?b=c'";
    let paste = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.to_owned()));
        editor.update_in(cx, |editor, window, cx| {
            window.focus(&editor.focus_handle(cx), cx);
            editor.paste(&Default::default(), window, cx);
        });
        settle(cx);
        editor.read_with(cx, |editor, cx| editor.text(cx))
    };
    let notes = fixture.open("notes.txt", cx).await;
    assert_eq!(paste(&notes, cx), command);

    let editor = fixture.open("api.http", cx).await;
    let text = paste(&editor, cx);
    assert!(
        text.contains("GET http://127.0.0.1:1/a?b=c\nAccept: text/plain"),
        "{text}"
    );
    cx.dispatch_action(CopyAsCurl);
    fixture.wait_until("the command is copied", cx, |_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .is_some_and(|copied| {
                copied != command
                    && copied.starts_with("curl ")
                    && copied.contains("Accept: text/plain")
                    && copied.contains("127.0.0.1:1/a?b=c")
            })
    });
}

#[gpui::test]
async fn request_files_are_colored_completed_and_formatted(cx: &mut TestAppContext) {
    let text = "@name = x\nPOST http://127.0.0.1:1/{{name}}\nAcc\n\n{\"a\":{{missing}}}\n";
    let (fixture, cx) = Fixture::new(
        &[
            ("api.http", text),
            ("body.json", "{}"),
            ("http-client.env.json", "{\n  \"dev\": {\"missing\": 1}\n}"),
        ],
        true,
        cx,
    )
    .await;
    let editor = fixture.open("api.http", cx).await;
    let highlighted = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, cx| {
            (0..20)
                .filter_map(|key| editor.text_highlights(HighlightKey::RequestFile(key), cx))
                .map(|(_, ranges)| ranges.len())
                .sum::<usize>()
        })
    };
    assert!(highlighted(&editor, cx) > 8);

    put_caret(&editor, 2, 3, cx);
    let provider = editor
        .read_with(cx, |editor, _| editor.completion_provider())
        .unwrap();
    let complete = async |cx: &mut VisualTestContext| {
        let task = editor.update_in(cx, |editor, window, cx| {
            let buffer = editor.buffer().read(cx).as_singleton().unwrap();
            let point = editor
                .selections
                .newest::<Point>(&editor.display_snapshot(cx))
                .head();
            let position = buffer.read(cx).anchor_before(point);
            let context = editor::CompletionContext {
                trigger_kind: lsp::CompletionTriggerKind::INVOKED,
                trigger_character: None,
            };
            provider.completions(&buffer, position, context, window, cx)
        });
        task.await
            .unwrap()
            .into_iter()
            .flat_map(|response| response.completions)
            .map(|completion| completion.new_text)
            .collect::<Vec<_>>()
    };
    assert!(complete(cx).await.contains(&"Accept: ".to_owned()));
    put_caret(&editor, 4, 7, cx);
    assert!(complete(cx).await.contains(&"name".to_owned()));

    cx.dispatch_action(editor::actions::Format);
    settle(cx);
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        "@name = x\nPOST http://127.0.0.1:1/{{name}}\nAcc\n\n{\n    \"a\": {{missing}}\n}\n"
    );

    // From a variable to its definition, in the file and in an environment file.
    put_caret(&editor, 1, 26, cx);
    editor
        .update_in(cx, |editor, window, cx| {
            editor.go_to_definition(&Default::default(), window, cx)
        })
        .await
        .unwrap();
    settle(cx);
    let row = editor.update(cx, |editor, cx| {
        editor
            .selections
            .newest::<Point>(&editor.display_snapshot(cx))
            .start
    });
    assert_eq!(row, Point::new(0, 1));
    put_caret(&editor, 5, 14, cx);
    editor
        .update_in(cx, |editor, window, cx| {
            editor.go_to_definition(&Default::default(), window, cx)
        })
        .await
        .unwrap();
    settle(cx);
    let opened = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item(cx).unwrap().tab_content_text(0, cx)
    });
    assert_eq!(opened, "http-client.env.json");

    // A plain text file has none of it.
    let other = fixture.open("body.json", cx).await;
    assert_eq!(highlighted(&other, cx), 0);
    assert!(cx.update(|_, cx| RequestFile::of(&other, cx)).is_none());
}

#[gpui::test]
async fn the_results_of_scripts_are_shown(cx: &mut TestAppContext) {
    let server = Server::responding("application/json", br#"{"id":7}"#);
    let text = format!(
        r#"< {{%
client.log("signing");
%}}
GET {url}/a

> {{%
client.test("the status", () => client.assert(response.status === 200));
client.test("the id", () => client.assert(response.body.id === 8, "it is " + response.body.id));
client.log("read");
%}}
###
GET {url}/b

> {{% throw new Error("no such field"); %}}
###
GET {url}/c
"#,
        url = server.url
    );
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    fixture.wait_for_responses(1, cx);
    fixture.panel.update_in(cx, |panel, window, cx| {
        assert_eq!(
            panel.tests_label_for_test(cx).as_deref(),
            Some("Tests (1/2)")
        );
        let notices = panel.notices_for_test(cx);
        assert!(
            notices.iter().any(|notice| notice == "1 test failed"),
            "{notices:?}"
        );
        panel.show_tests_for_test(window, cx)
    });
    assert_eq!(
        fixture.shown(cx),
        "Pre-request script\nsigning\n\nTests\nPassed  the status\nFailed  the id: it is 7\n\nLog\nread\n"
    );

    click_run_button(&editor, 1, cx);
    fixture.wait_for_responses(2, cx);
    fixture.panel.read_with(cx, |panel, cx| {
        let notices = panel.notices_for_test(cx);
        assert!(
            notices
                .iter()
                .any(|notice| notice == "Response handler error: no such field"),
            "{notices:?}"
        );
    });

    click_run_button(&editor, 2, cx);
    fixture.wait_for_responses(3, cx);
    fixture.panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.tests_label_for_test(cx), None);
    });
}

#[gpui::test]
async fn a_token_from_a_response_is_used_by_the_next_request(cx: &mut TestAppContext) {
    let server = Server::responding("application/json", br#"{"token":"secret-1"}"#);
    let login = format!(
        "POST {}/login\n\n> {{%\nconst name = \"token\";\nclient.global.set(name, response.body.token);\n%}}\n",
        server.url
    );
    let items = format!("GET {}/items?t={{{{token}}}}\n", server.url);
    let (fixture, cx) =
        Fixture::new(&[("login.http", &login), ("items.http", &items)], true, cx).await;
    let items = fixture.open("items.http", cx).await;
    let file = request_file(&items, cx);
    fixture.wait_until("the variable is unknown", cx, |_, cx| {
        file.read_with(cx, |file, _| !file.unresolved().is_empty())
    });
    let login = fixture.open("login.http", cx).await;
    click_run_button(&login, 0, cx);
    fixture.wait_for_responses(1, cx);
    fixture.wait_until("the variable is known", cx, |_, cx| {
        file.read_with(cx, |file, _| file.unresolved().is_empty())
    });
    let items = fixture.open("items.http", cx).await;
    click_run_button(&items, 0, cx);
    fixture.wait_for_responses(2, cx);
    assert_eq!(
        server.seen(),
        ["POST /login HTTP/1.1", "GET /items?t=secret-1 HTTP/1.1"]
    );
}

#[gpui::test]
async fn no_script_runs_in_a_project_without_trust(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!(
        "< {{% client.global.set(\"ran\", \"yes\"); %}}\nGET {}/a\n",
        server.url
    );
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], false, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    settle(cx);
    std::thread::sleep(Duration::from_millis(100));
    settle(cx);
    assert!(server.seen().is_empty());
    fixture.client.read_with(cx, |client, _| {
        assert!(client.running().is_none());
        assert!(client.globals().snapshot().is_empty());
    });
}

#[gpui::test]
async fn a_failed_script_sends_nothing_and_says_why(cx: &mut TestAppContext) {
    let server = Server::responding("text/plain", b"ok");
    let text = format!(
        "< {{% throw new Error(\"no key\"); %}}\nGET {}/a\n",
        server.url
    );
    let (fixture, cx) = Fixture::new(&[("api.http", &text)], true, cx).await;
    let editor = fixture.open("api.http", cx).await;
    click_run_button(&editor, 0, cx);
    fixture.wait_until("the script failed", cx, |this, cx| {
        this.has_notification(cx)
    });
    assert!(server.seen().is_empty());
}
