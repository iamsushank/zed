//! Tests of the views. The databases are SQLite files of the test; the only server is a socket
//! of the test that counts who connects.

use crate::{
    DatabasePanel,
    panel::{Node, NodeId},
    source_dialog::SourceDialog,
    store::{DatabaseStore, SourceKey},
};
use credentials_provider::test_support::FakeCredentialsProvider;
use database::{CancellationToken, DataSource, DbDriver, DbSslMode, Limits, Session};
use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, UpdateGlobal as _, VisualTestContext,
    WindowHandle,
};
use project::{
    Project,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use settings::SettingsStore;
use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use workspace::{MultiWorkspace, Workspace, dock::Panel as _};
use zed_credentials_provider::ZedCredentialsProvider;

const SCHEMA: &[&str] = &[
    "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT, price REAL, \
     author_id INTEGER REFERENCES authors (id))",
    "CREATE INDEX books_by_title ON books (title)",
    "CREATE VIEW cheap_books AS SELECT * FROM books WHERE price < 10",
    "CREATE TRIGGER no_empty_title AFTER INSERT ON books WHEN new.title = '' \
     BEGIN SELECT RAISE(ABORT, 'empty title'); END",
    "INSERT INTO authors VALUES (1, 'Ada'), (2, 'Grace')",
    "INSERT INTO books VALUES (1, 'Notes', 9.5, 1), (2, 'Compilers', 30, 2), (3, NULL, NULL, NULL)",
];

/// Runs statements on a database file, outside of the views.
fn run_script(path: &Path, statements: &[&str]) {
    if !path.exists() {
        std::fs::write(path, "").unwrap();
    }
    let source = sqlite_source("script", path);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut session = Session::open(&source, None, None).await.unwrap();
        for statement in statements {
            session
                .execute(statement, LIMITS, &CancellationToken::new())
                .await
                .unwrap();
        }
        session.close().await;
    });
}

/// The cells of the rows that `query` gives.
fn read_rows(path: &Path, query: &str) -> Vec<Vec<Option<String>>> {
    let source = sqlite_source("script", path);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut session = Session::open(&source, None, None).await.unwrap();
        let result = session
            .execute(query, LIMITS, &CancellationToken::new())
            .await
            .unwrap();
        session.close().await;
        result.rows
    })
}

const LIMITS: Limits = Limits {
    rows: 1000,
    bytes: 1 << 20,
};

fn sqlite_source(id: &str, path: &Path) -> DataSource {
    DataSource {
        id: id.into(),
        name: id.into(),
        driver: DbDriver::Sqlite,
        file: Some(path.to_path_buf()),
        ..DataSource::default()
    }
}

/// A socket of the test that closes each connection and counts them.
struct Server {
    port: u16,
    connections: Arc<AtomicUsize>,
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        std::thread::spawn({
            let connections = connections.clone();
            move || {
                while listener.accept().is_ok() {
                    connections.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        Self { port, connections }
    }

    fn source(&self, id: &str) -> DataSource {
        DataSource {
            id: id.into(),
            name: id.into(),
            driver: DbDriver::Postgres,
            host: "127.0.0.1".into(),
            port: Some(self.port),
            user: "ada".into(),
            ssl: DbSslMode::Disable,
            ..DataSource::default()
        }
    }

    fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

struct Fixture {
    folder: PathBuf,
    data: PathBuf,
    workspace: Entity<Workspace>,
    panel: Entity<DatabasePanel>,
    store: Entity<DatabaseStore>,
    credentials: Arc<FakeCredentialsProvider>,
    _folders: [tempfile::TempDir; 2],
}

impl Fixture {
    async fn new<'a>(
        is_trusted: bool,
        cx: &'a mut TestAppContext,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().canonicalize().unwrap();
        let data = tempfile::tempdir().unwrap();
        let credentials = Arc::new(FakeCredentialsProvider::default());
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            gpui_tokio::init(cx);
            editor::init(cx);
            crate::init(cx);
            cx.set_global(ZedCredentialsProvider(credentials.clone()));
            trusted_worktrees::init(Default::default(), cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.session.get_or_insert_default().trust_all_worktrees = Some(is_trusted);
                });
            });
        });
        let fs = fs::RealFs::new(None, cx.executor());
        let project = Project::test_with_worktree_trust(fs, [folder.as_path()], cx).await;
        let window: WindowHandle<MultiWorkspace> =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let store = cx.update(|cx| DatabaseStore::for_project(&project, cx));
        store.update(cx, |store, _| {
            store.set_data_directory(data.path().to_path_buf())
        });
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = DatabasePanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        (
            Self {
                folder,
                data: data.path().to_path_buf(),
                workspace,
                panel,
                store,
                credentials,
                _folders: [temporary, data],
            },
            cx,
        )
    }

    /// With an example database whose source is called `library`.
    async fn with_library<'a>(cx: &'a mut TestAppContext) -> (Self, &'a mut VisualTestContext) {
        let (this, cx) = Self::new(true, cx).await;
        run_script(&this.library(), SCHEMA);
        this.write_sources(&[sqlite_source("library", &this.library())]);
        this.activate(cx);
        (this, cx)
    }

    fn library(&self) -> PathBuf {
        self.data.join("library.db")
    }

    fn write_sources(&self, sources: &[DataSource]) {
        database::source::save(&self.data.join("data-sources.json"), sources).unwrap();
    }

    fn activate(&self, cx: &mut VisualTestContext) {
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_panel::<DatabasePanel>(window, cx);
        });
        self.wait_until("the sources are read", cx, |this, cx| {
            this.store.read_with(cx, |store, _| store.is_loaded())
        });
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
        panic!("timed out waiting until {what}: {:?}", self.rows(cx));
    }

    fn rows(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.panel.read_with(cx, |panel, _| panel.rows_for_test())
    }

    fn expand(&self, label: &str, cx: &mut VisualTestContext) {
        self.panel.update(cx, |panel, cx| {
            let id = panel.row_for_test(label).id;
            panel.set_expanded(id, true, cx);
        });
        self.wait_until("the level is read", cx, |this, cx| {
            !this.rows(cx).iter().any(|row| row.contains("Loading…"))
        });
    }

    fn dialog(&self, cx: &mut VisualTestContext) -> Entity<SourceDialog> {
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .active_modal::<SourceDialog>(cx)
                .unwrap_or_else(|| {
                    SourceDialog::open(workspace, None, window, cx);
                    workspace.active_modal(cx).unwrap()
                })
        })
    }

    fn has_dialog(&self, cx: &mut VisualTestContext) -> bool {
        self.workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<SourceDialog>(cx).is_some()
        })
    }

    fn password(&self, source: &DataSource) -> Option<String> {
        let state = self.credentials.state.lock();
        let password = state.keys.get(&source.credentials_url())?;
        Some(String::from_utf8(password.clone()).unwrap())
    }
}

/// Lets what is due happen, without the time after which idle connections are closed.
fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
}

fn type_into(
    dialog: &Entity<SourceDialog>,
    field: impl Fn(&SourceDialog) -> &Entity<ui_input::InputField>,
    text: &str,
    cx: &mut VisualTestContext,
) {
    dialog.update_in(cx, |dialog, window, cx| {
        field(dialog)
            .clone()
            .update(cx, |field, cx| field.set_text(text, window, cx));
    });
    cx.run_until_parked();
}

fn field_text(
    dialog: &Entity<SourceDialog>,
    field: impl Fn(&SourceDialog) -> &Entity<ui_input::InputField>,
    cx: &mut VisualTestContext,
) -> String {
    dialog.read_with(cx, |dialog, cx| field(dialog).read(cx).text(cx))
}

#[gpui::test]
async fn test_tree_reads_a_level_when_it_is_opened(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let connection = fixture
        .panel
        .read_with(cx, |panel, cx| panel.connection_for_test(cx));
    assert_eq!(fixture.rows(cx).len(), 1);
    assert!(!connection.read_with(cx, |connection, _| connection.is_open()));

    fixture.expand("library", cx);
    assert!(connection.read_with(cx, |connection, _| connection.is_open()));
    assert_eq!(fixture.rows(cx)[1..], ["  main default"]);
    fixture.store.read_with(cx, |store, _| {
        assert!(store.entries()[0].contents.is_empty(), "not opened yet");
    });

    fixture.expand("main", cx);
    assert_eq!(
        fixture.rows(cx)[1..],
        [
            "  main default",
            "    Tables 2",
            "      authors",
            "      books",
            "    Views 1",
        ]
    );
    fixture.expand("Views", cx);
    fixture.expand("books", cx);
    for label in ["Foreign Keys", "Indexes", "Triggers"] {
        fixture.expand(label, cx);
    }
    let rows = fixture.rows(cx);
    for expected in [
        "        Columns 4",
        "          title TEXT",
        "          (author_id) → authors (id)",
        "          books_by_title (title)",
        "          no_empty_title after insert",
        "      cheap_books",
    ] {
        assert!(
            rows.iter().any(|row| row == expected),
            "{expected}: {rows:#?}"
        );
    }

    // The drawn tree, and its keys.
    assert!(cx.debug_bounds("database-row-books").is_some());
    fixture.panel.update_in(cx, |panel, window, cx| {
        window.focus(&panel.focus_handle(cx), cx);
    });
    cx.dispatch_action(menu::SelectFirst);
    cx.dispatch_action(menu::SelectParent);
    assert_eq!(fixture.rows(cx).len(), 1);

    cx.dispatch_action(crate::Disconnect);
    assert!(!connection.read_with(cx, |connection, _| connection.is_open()));
    fixture.store.read_with(cx, |store, _| {
        assert!(store.entries()[0].schemas.is_none());
    });
}

#[gpui::test]
async fn test_idle_connections_are_closed(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    fixture.expand("library", cx);
    let connection = fixture
        .panel
        .read_with(cx, |panel, cx| panel.connection_for_test(cx));
    cx.executor()
        .advance_clock(crate::connection::IDLE_TIME - Duration::from_secs(10));
    cx.run_until_parked();
    assert!(connection.read_with(cx, |connection, _| connection.is_open()));
    cx.executor().advance_clock(Duration::from_secs(20));
    cx.run_until_parked();
    assert!(!connection.read_with(cx, |connection, _| connection.is_open()));

    // What was read stays, and the next level connects again.
    fixture.expand("main", cx);
    assert!(fixture.rows(cx).iter().any(|row| row.trim() == "authors"));
    assert!(connection.read_with(cx, |connection, _| connection.is_open()));
}

#[gpui::test]
async fn test_nothing_connects_before_the_user_opens_a_trusted_source(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(false, cx).await;
    let server = Server::new();
    fixture.write_sources(&[server.source("mine")]);
    let project_file = fixture.folder.join(".zed/data-sources.json");
    database::source::save(&project_file, &[server.source("theirs")]).unwrap();
    fixture.activate(cx);
    settle(cx);
    assert_eq!(fixture.rows(cx).len(), 2);
    assert_eq!(server.count(), 0, "showing the sources does not connect");

    for source in ["mine", "theirs"] {
        fixture.expand(source, cx);
    }
    let rows = fixture.rows(cx);
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Trust this project"))
            .count(),
        2,
        "{rows:?}"
    );
    assert_eq!(server.count(), 0, "the project is not trusted");
    assert!(
        fixture
            .workspace
            .read_with(cx, |workspace, _| !workspace.notification_ids().is_empty())
    );

    cx.update(|_, cx| {
        let trusted_worktrees = TrustedWorktrees::try_get_global(cx).unwrap();
        let worktree_store = fixture
            .workspace
            .read(cx)
            .project()
            .read(cx)
            .worktree_store();
        trusted_worktrees.update(cx, |trusted_worktrees, cx| {
            trusted_worktrees.trust(
                &worktree_store,
                [PathTrust::AbsPath(fixture.folder.clone())]
                    .into_iter()
                    .collect(),
                cx,
            );
        });
    });
    fixture.panel.update(cx, |panel, cx| {
        let id = panel.row_for_test("mine").id;
        panel.set_expanded(id.clone(), false, cx);
        panel.set_expanded(id, true, cx);
    });
    fixture.wait_until("it connected", cx, |_, _| server.count() == 1);
}

#[gpui::test]
async fn test_a_password_in_a_url_goes_to_the_keychain(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(true, cx).await;
    fixture.activate(cx);
    let server = Server::new();
    let dialog = fixture.dialog(cx);
    cx.run_until_parked();
    let url = format!(
        "postgresql://ada:s3cret%21@127.0.0.1:{}/library?sslmode=disable",
        server.port
    );
    type_into(&dialog, |dialog| &dialog.url, &url, cx);
    assert_eq!(field_text(&dialog, |dialog| &dialog.url, cx), "");
    assert_eq!(field_text(&dialog, |dialog| &dialog.user, cx), "ada");
    assert_eq!(
        field_text(&dialog, |dialog| &dialog.database, cx),
        "library"
    );
    assert_eq!(
        field_text(&dialog, |dialog| &dialog.password, cx),
        "s3cret!"
    );
    type_into(&dialog, |dialog| &dialog.name, "Library", cx);
    dialog.update(cx, |dialog, _| dialog.store_in_project_for_test());
    assert_eq!(server.count(), 0);
    cx.dispatch_action(menu::Confirm);
    fixture.wait_until("the dialog is closed", cx, |this, cx| !this.has_dialog(cx));

    let file = std::fs::read_to_string(fixture.folder.join(".zed/data-sources.json")).unwrap();
    assert!(file.contains("\"Library\""), "{file}");
    assert!(!file.contains("s3cret"), "{file}");
    let (key, source) = fixture.store.read_with(cx, |store, _| {
        let entry = &store.entries()[0];
        (entry.key.clone(), entry.source.clone())
    });
    assert_eq!(source.ssl, DbSslMode::Disable);
    assert_eq!(fixture.password(&source).as_deref(), Some("s3cret!"));

    // A file that names another server does not get the password.
    let elsewhere = DataSource {
        host: "attacker.invalid".into(),
        ..source.clone()
    };
    assert_eq!(fixture.password(&elsewhere), None);

    // Editing shows that there is a password, not the password.
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        SourceDialog::open(workspace, Some(key.clone()), window, cx);
    });
    cx.run_until_parked();
    let dialog = fixture.dialog(cx);
    assert_eq!(field_text(&dialog, |dialog| &dialog.password, cx), "");
    type_into(&dialog, |dialog| &dialog.user, "grace", cx);
    cx.dispatch_action(menu::Confirm);
    fixture.wait_until("the dialog is closed", cx, |this, cx| !this.has_dialog(cx));
    assert_eq!(
        fixture.password(&source),
        None,
        "the password of the user that is no longer used is removed"
    );

    // Removing asks, and Cancel changes nothing.
    let changed = fixture
        .store
        .read_with(cx, |store, _| store.entries()[0].source.clone());
    let remove = |cx: &mut VisualTestContext| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            panel.remove_source(key.clone(), window, cx)
        });
        cx.run_until_parked();
    };
    remove(cx);
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert_eq!(fixture.rows(cx).len(), 1);
    remove(cx);
    cx.simulate_prompt_answer("Remove");
    fixture.wait_until("it is removed", cx, |this, cx| this.rows(cx).is_empty());
    assert_eq!(fixture.password(&changed), None);
    assert_eq!(server.count(), 0);
}

#[gpui::test]
async fn test_a_password_that_is_not_saved_stays_in_memory(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(true, cx).await;
    fixture.activate(cx);
    let dialog = fixture.dialog(cx);
    cx.run_until_parked();
    let url = "mysql://ada:s3cret@127.0.0.1:1/library?ssl-mode=DISABLED";
    type_into(&dialog, |dialog| &dialog.url, url, cx);
    dialog.update(cx, |dialog, _| dialog.keep_password_in_memory_for_test());
    cx.dispatch_action(menu::Confirm);
    fixture.wait_until("the dialog is closed", cx, |this, cx| !this.has_dialog(cx));
    let (key, source) = fixture.store.read_with(cx, |store, _| {
        let entry = &store.entries()[0];
        (entry.key.clone(), entry.source.clone())
    });
    assert_eq!(fixture.password(&source), None);
    let target = fixture
        .store
        .update(cx, |store, cx| store.target(&key, cx))
        .await
        .unwrap();
    assert_eq!(target.password.as_deref(), Some("s3cret"));
}

#[gpui::test]
async fn test_connection_test_reports_and_saves_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(true, cx).await;
    fixture.activate(cx);
    run_script(&fixture.library(), SCHEMA);
    let dialog = fixture.dialog(cx);
    cx.run_until_parked();
    let result = |fixture: &Fixture, cx: &mut VisualTestContext| {
        dialog.update_in(cx, |dialog, window, cx| dialog.test_for_test(window, cx));
        fixture.wait_until("the test ended", cx, |_, cx| {
            dialog.read_with(cx, |dialog, _| {
                dialog.test_result().is_some() || dialog.error().is_some()
            })
        });
        dialog.read_with(cx, |dialog, _| dialog.test_result())
    };
    dialog.update(cx, |dialog, cx| dialog.set_driver(DbDriver::Sqlite, cx));
    assert_eq!(result(&fixture, cx), None);
    dialog.read_with(cx, |dialog, _| {
        assert_eq!(dialog.error(), Some("Choose the database file"));
    });

    let missing = fixture.data.join("missing.db");
    type_into(
        &dialog,
        |dialog| &dialog.file,
        &missing.display().to_string(),
        cx,
    );
    assert!(result(&fixture, cx).unwrap().is_err());
    assert!(!missing.exists(), "a test does not create the file");

    let library = fixture.library().display().to_string();
    type_into(&dialog, |dialog| &dialog.file, &library, cx);
    let text = result(&fixture, cx).unwrap().unwrap();
    assert!(text.starts_with("Connected to SQLite"), "{text}");
    assert!(fixture.rows(cx).is_empty());
    assert!(!fixture.data.join("data-sources.json").exists());
}

#[gpui::test]
async fn test_panel_describes_itself(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(true, cx).await;
    fixture.activate(cx);
    fixture.panel.update_in(cx, |panel, window, cx| {
        assert_eq!(panel.activation_priority(), 19);
        assert_eq!(
            panel.position(window, cx),
            workspace::dock::DockPosition::Right
        );
        assert!(panel.icon(window, cx).is_some());
    });
    assert!(cx.debug_bounds("database-panel").is_some());
    let id = NodeId {
        source: SourceKey {
            folder: None,
            id: "gone".into(),
        },
        node: Node::Source,
    };
    // A source that was removed meanwhile.
    fixture
        .panel
        .update(cx, |panel, cx| panel.set_expanded(id, true, cx));
    assert!(fixture.rows(cx).is_empty());
}
