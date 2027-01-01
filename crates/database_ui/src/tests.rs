//! Tests of the views. The databases are SQLite files of the test; the only server is a socket
//! of the test that counts who connects.

use crate::{
    DatabasePanel,
    console::Console,
    grid::{Cell, Grid},
    history::HistoryPicker,
    operations::{Operations, RenameDialog},
    panel::{Node, NodeId},
    source_dialog::SourceDialog,
    store::{DatabaseStore, SourceKey},
    table_view::TableView,
};
use credentials_provider::test_support::FakeCredentialsProvider;
use database::{
    CancellationToken, DataSource, DbDriver, DbObject, DbSslMode, DbTableKind, Limits, Session,
    TransactionMode, export::ExportFormat,
};
use editor::{Editor, MultiBufferOffset};
use gpui::{
    Entity, Focusable as _, TestAppContext, UpdateGlobal as _, VisualTestContext, WindowHandle, px,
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
use workspace::{Item as _, MultiWorkspace, Workspace, dock::Panel as _};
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
    async fn new(is_trusted: bool, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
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
    async fn with_library(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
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

    let file = std::fs::read_to_string(fixture.folder.join(".oneide/data-sources.json")).unwrap();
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

    fixture.store.update(cx, |store, cx| {
        store.add_to_history(&key, "select 'kept'".into(), cx)
    });
    let has_history = |this: &Fixture| {
        std::fs::read_to_string(this.data.join("history.json"))
            .is_ok_and(|text| text.contains("select 'kept'"))
    };
    fixture.wait_until("the statement is saved", cx, |this, _| has_history(this));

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
    assert!(!has_history(&fixture));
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
async fn test_dialog_fits_a_low_window(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(true, cx).await;
    fixture.activate(cx);
    let dialog = fixture.dialog(cx);
    cx.run_until_parked();
    let height_of_drivers = |height: f32, cx: &mut VisualTestContext| {
        cx.simulate_resize(gpui::size(px(1200.), px(height)));
        cx.run_until_parked();
        let frame = cx.debug_bounds("database-source-dialog").unwrap();
        assert!(frame.size.height <= px(height * 0.85));
        let port = cx.debug_bounds("database-port").unwrap();
        assert!(port.right() < frame.right(), "{port:?} in {frame:?}");
        let save = cx.debug_bounds("database-save").unwrap();
        assert!(save.bottom() < frame.bottom(), "{save:?} in {frame:?}");
        cx.debug_bounds("database-driver").unwrap().size.height
    };
    let height = height_of_drivers(1600., cx);
    assert!(height > px(15.));
    assert_eq!(height_of_drivers(500., cx), height);

    dialog.update(cx, |dialog, cx| dialog.set_driver(DbDriver::Sqlite, cx));
    let library = fixture.library();
    run_script(&library, SCHEMA);
    type_into(
        &dialog,
        |dialog| &dialog.file,
        &library.display().to_string(),
        cx,
    );
    cx.dispatch_action(menu::Confirm);
    fixture.wait_until("the dialog is closed", cx, |this, cx| !this.has_dialog(cx));
    fixture.store.read_with(cx, |store, _| {
        assert_eq!(store.entries()[0].source.name, "library.db");
    });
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

fn text(value: &str) -> Option<String> {
    Some(value.to_owned())
}

fn values(rows: &[&[Option<&str>]]) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|row| row.iter().map(|cell| cell.map(str::to_owned)).collect())
        .collect()
}

impl Fixture {
    fn console(&self, cx: &mut VisualTestContext) -> Entity<Console> {
        let source = self
            .store
            .read_with(cx, |store, _| store.entries()[0].key.clone());
        let console = self.workspace.update_in(cx, |workspace, window, cx| {
            Console::open(workspace, source, window, cx).unwrap()
        });
        settle(cx);
        console
    }

    fn write(&self, console: &Entity<Console>, text: &str, cx: &mut VisualTestContext) {
        let editor = console.read_with(cx, |console, _| console.editor().clone());
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text(text, window, cx);
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.run_until_parked();
    }

    fn put_caret(
        &self,
        console: &Entity<Console>,
        range: std::ops::Range<usize>,
        cx: &mut VisualTestContext,
    ) {
        let editor = console.read_with(cx, |console, _| console.editor().clone());
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferOffset(range.start)..MultiBufferOffset(range.end)]);
            });
        });
    }

    fn wait_for_console(&self, console: &Entity<Console>, cx: &mut VisualTestContext) {
        self.wait_until("the statements ended", cx, |_, cx| {
            console.read_with(cx, |console, cx| {
                !console.is_running() && !console.connection().read(cx).is_busy()
            })
        });
    }

    /// Replaces the text of the console with `text` and runs all of it.
    fn run(&self, console: &Entity<Console>, text: &str, cx: &mut VisualTestContext) {
        self.write(console, text, cx);
        self.put_caret(console, 0..text.len(), cx);
        cx.dispatch_action(crate::RunStatement);
        self.wait_for_console(console, cx);
    }

    fn table(&self, table: &str, cx: &mut VisualTestContext) -> Entity<TableView> {
        let source = self
            .store
            .read_with(cx, |store, _| store.entries()[0].key.clone());
        let kind = if table.starts_with("cheap") {
            DbTableKind::View
        } else {
            DbTableKind::Table
        };
        let view = self.workspace.update_in(cx, |workspace, window, cx| {
            let table = table.to_owned();
            TableView::open(workspace, source, "main".into(), table, kind, window, cx).unwrap()
        });
        self.wait_for_table(&view, cx);
        view
    }

    fn wait_for_table(&self, view: &Entity<TableView>, cx: &mut VisualTestContext) {
        self.wait_until("the rows are read", cx, |_, cx| {
            view.read_with(cx, |view, _| !view.is_busy())
        });
    }

    fn change(&self, statement: DbObject, cx: &mut VisualTestContext) {
        let operations = self.operations(cx);
        cx.update(|window, cx| operations.drop_object("main".into(), statement, window, cx));
        cx.run_until_parked();
    }

    fn operations(&self, cx: &mut VisualTestContext) -> Operations {
        Operations {
            workspace: self.workspace.downgrade(),
            store: self.store.clone(),
            source: self
                .store
                .read_with(cx, |store, _| store.entries()[0].key.clone()),
        }
    }

    fn tables(&self) -> Vec<String> {
        read_rows(
            &self.library(),
            "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
        )
        .into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .collect()
    }
}

fn grid_rows(grid: &Entity<Grid>, cx: &mut VisualTestContext) -> Vec<Vec<Option<String>>> {
    grid.read_with(cx, |grid, _| grid.result().rows.clone())
}

fn last_message(console: &Entity<Console>, cx: &mut VisualTestContext) -> String {
    console.read_with(cx, |console, _| {
        console.messages().last().unwrap().text.clone()
    })
}

#[gpui::test]
async fn test_console_runs_the_statement_at_the_caret_or_the_selection(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    let connection = console.read_with(cx, |console, _| console.connection().clone());
    assert!(
        !connection.read_with(cx, |connection, _| connection.is_open()),
        "opening a console does not connect"
    );

    let script = "select name from authors order by id;\nselect 1 as one, null as two;\n";
    fixture.write(&console, script, cx);
    fixture.put_caret(&console, 45..45, cx);
    cx.dispatch_action(crate::RunStatement);
    fixture.wait_for_console(&console, cx);
    let grids = console.read_with(cx, |console, _| console.grids());
    assert_eq!(grids.len(), 1);
    assert_eq!(grid_rows(&grids[0], cx), values(&[&[Some("1"), None]]));
    assert!(cx.debug_bounds("database-cell-0-1").is_some());

    fixture.put_caret(&console, 0..script.len(), cx);
    cx.dispatch_action(crate::RunStatement);
    fixture.wait_for_console(&console, cx);
    let grids = console.read_with(cx, |console, _| console.grids());
    assert_eq!(grids.len(), 2, "both results are kept");
    assert_eq!(
        grid_rows(&grids[0], cx),
        values(&[&[Some("Ada")], &[Some("Grace")]])
    );
    assert!(last_message(&console, cx).contains("1 row · "));

    // The rest of a script is not run after an error.
    fixture.run(
        &console,
        "select * from nowhere; insert into authors values (9, 'Never');",
        cx,
    );
    console.read_with(cx, |console, _| {
        let message = console.messages().last().unwrap();
        assert!(message.is_error && message.text.contains("nowhere"));
        assert!(console.grids().is_empty());
    });
    assert!(cx.debug_bounds("database-messages").is_some());
    assert_eq!(
        read_rows(&fixture.library(), "SELECT count(*) FROM authors"),
        values(&[&[Some("2")]])
    );

    // There is one console for a source.
    assert_eq!(fixture.console(cx), console);
}

#[gpui::test]
async fn test_console_stops_a_statement_and_goes_on(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    let slow = "with recursive n(i) as (select 1 union all select i + 1 from n) \
                select count(*) from n";
    fixture.write(&console, slow, cx);
    cx.dispatch_action(crate::RunStatement);
    fixture.wait_until("it connected", cx, |_, cx| {
        console.read_with(cx, |console, cx| console.connection().read(cx).is_busy())
    });
    assert!(console.read_with(cx, |console, _| console.is_running()));
    cx.dispatch_action(crate::StopStatement);
    fixture.wait_for_console(&console, cx);
    assert!(last_message(&console, cx).ends_with("Cancelled"));

    fixture.run(&console, "select 7", cx);
    let grids = console.read_with(cx, |console, _| console.grids());
    assert_eq!(grid_rows(&grids[0], cx), values(&[&[Some("7")]]));
}

#[gpui::test]
async fn test_console_asks_before_dangerous_statements(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    let run = |text: &str, answer: &str, cx: &mut VisualTestContext| {
        fixture.write(&console, text, cx);
        fixture.put_caret(&console, 0..text.len(), cx);
        cx.dispatch_action(crate::RunStatement);
        cx.run_until_parked();
        let (title, detail) = cx.pending_prompt().expect("a question");
        cx.simulate_prompt_answer(answer);
        fixture.wait_for_console(&console, cx);
        format!("{title}\n{detail}")
    };
    for text in ["delete from books", "update books set price = 0"] {
        let question = run(text, "Cancel", cx);
        for part in ["library", "Schema: main", "Object: books", text] {
            assert!(question.contains(part), "{part}: {question}");
        }
    }
    let question = run("drop table books", "Cancel", cx);
    assert!(question.contains("Object: books"), "{question}");
    assert_eq!(fixture.tables(), ["authors", "books"]);
    assert_eq!(
        read_rows(&fixture.library(), "SELECT sum(price) FROM books"),
        values(&[&[Some("39.5")]])
    );

    run("delete from books", "Run", cx);
    assert_eq!(
        read_rows(&fixture.library(), "SELECT count(*) FROM books"),
        values(&[&[Some("0")]])
    );
    // A condition makes a question needless.
    fixture.run(&console, "delete from authors where id = 1", cx);
    assert!(!cx.has_pending_prompt());
    assert!(last_message(&console, cx).contains("1 row changed"));
}

#[gpui::test]
async fn test_console_transactions_are_finished_by_the_user(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    console.update(cx, |console, cx| {
        console.set_mode_for_test(TransactionMode::Manual, cx)
    });
    let count = "SELECT count(*) FROM authors";
    fixture.run(&console, "insert into authors values (3, 'Edsger')", cx);
    assert_eq!(
        read_rows(&fixture.library(), count),
        values(&[&[Some("2")]])
    );
    assert!(console.read_with(cx, |console, cx| console.is_dirty(cx)));

    // An open transaction keeps the connection open.
    cx.executor()
        .advance_clock(crate::connection::IDLE_TIME * 2);
    cx.run_until_parked();
    cx.dispatch_action(crate::Rollback);
    fixture.wait_for_console(&console, cx);
    assert!(!console.read_with(cx, |console, cx| console.is_dirty(cx)));

    fixture.run(&console, "insert into authors values (4, 'Barbara')", cx);
    cx.dispatch_action(crate::Commit);
    fixture.wait_for_console(&console, cx);
    assert_eq!(
        read_rows(&fixture.library(), "SELECT max(id) FROM authors"),
        values(&[&[Some("4")]])
    );
}

#[gpui::test]
async fn test_disconnect_asks_when_a_transaction_is_open(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    console.update(cx, |console, cx| {
        console.set_mode_for_test(TransactionMode::Manual, cx)
    });
    fixture.run(&console, "insert into authors values (3, 'Edsger')", cx);
    let disconnect = |cx: &mut VisualTestContext| {
        fixture.panel.update_in(cx, |panel, window, cx| {
            window.focus(&panel.focus_handle(cx), cx);
        });
        cx.dispatch_action(menu::SelectFirst);
        cx.dispatch_action(crate::Disconnect);
        cx.run_until_parked();
    };
    disconnect(cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(console.read_with(cx, |console, cx| console.is_dirty(cx)));

    disconnect(cx);
    cx.simulate_prompt_answer("Disconnect");
    cx.run_until_parked();
    let connection = console.read_with(cx, |console, _| console.connection().clone());
    assert!(!connection.read_with(cx, |connection, _| connection.is_open()));

    disconnect(cx);
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn test_read_only_sources_refuse_changes(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(true, cx).await;
    run_script(&fixture.library(), SCHEMA);
    fixture.write_sources(&[DataSource {
        read_only: true,
        ..sqlite_source("library", &fixture.library())
    }]);
    fixture.activate(cx);
    let console = fixture.console(cx);
    fixture.run(&console, "delete from books", cx);
    assert!(!cx.has_pending_prompt());
    assert!(last_message(&console, cx).contains("read-only"));

    let view = fixture.table("books", cx);
    let grid = view.read_with(cx, |view, _| view.grid().clone());
    grid.update(cx, |grid, cx| {
        grid.set_value(Cell { row: 0, column: 1 }, text("changed"), cx);
        assert!(grid.edits().is_empty());
    });
    let operations = fixture.operations(cx);
    cx.update(|window, cx| operations.truncate("main".into(), "books".into(), window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Truncate");
    settle(cx);
    assert_eq!(
        read_rows(&fixture.library(), "SELECT count(*) FROM books"),
        values(&[&[Some("3")]])
    );
}

#[gpui::test]
async fn test_console_text_and_history_keep_no_passwords(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    fixture.run(&console, "select 'kept'", cx);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let path = fixture.store.read_with(cx, |store, cx| {
        store.console_path(&store.entries()[0].key.clone(), cx)
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "select 'kept'");

    fixture.run(&console, "alter user ada password 's3cret'", cx);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "select 'kept'");
    let history = std::fs::read_to_string(fixture.data.join("history.json")).unwrap();
    assert!(
        history.contains("kept") && !history.contains("s3cret"),
        "{history}"
    );

    fixture.write(&console, "select 2", cx);
    cx.dispatch_action(crate::ShowHistory);
    fixture.wait_until("the history is read", cx, |this, cx| {
        this.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<HistoryPicker>(cx)
                .is_some_and(|picker| picker.read(cx).shown_for_test() == ["select 'kept'"])
        })
    });
    cx.dispatch_action(menu::Confirm);
    settle(cx);
    let editor = console.read_with(cx, |console, _| console.editor().clone());
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        "select 2;\n\nselect 'kept'"
    );
}

#[gpui::test]
async fn test_console_completes_what_the_tree_read(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    fixture.expand("library", cx);
    fixture.expand("main", cx);
    fixture.expand("books", cx);
    let console = fixture.console(cx);
    let editor = console.read_with(cx, |console, _| console.editor().clone());
    let complete = |text: &str, cx: &mut VisualTestContext| {
        fixture.write(&console, text, cx);
        fixture.put_caret(&console, text.len()..text.len(), cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.show_completions(&Default::default(), window, cx);
        });
        settle(cx);
        editor.read_with(cx, |editor, _| {
            editor
                .current_completions()
                .map(|completions| {
                    completions
                        .iter()
                        .map(|completion| completion.new_text.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    };
    assert!(complete("select * from bo", cx).contains(&"books".to_owned()));
    let columns = complete("select * from books b where b.pr", cx);
    assert!(columns.contains(&"price".to_owned()), "{columns:?}");
}

#[gpui::test]
async fn test_table_is_paged_sorted_and_filtered(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    run_script(
        &fixture.library(),
        &[
            "CREATE TABLE numbers (n INTEGER PRIMARY KEY)",
            "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1200) \
             INSERT INTO numbers SELECT i FROM s",
        ],
    );
    let view = fixture.table("numbers", cx);
    let grid = view.read_with(cx, |view, _| view.grid().clone());
    let ends = |cx: &mut VisualTestContext| {
        let rows = grid_rows(&grid, cx);
        let cell = |row: &Vec<Option<String>>| row[0].clone().unwrap();
        (rows.len(), cell(&rows[0]), cell(rows.last().unwrap()))
    };
    let expect = |count, first: &str, last: &str| (count, first.to_owned(), last.to_owned());
    assert_eq!(ends(cx), expect(500, "1", "500"));
    for page in [expect(500, "501", "1000"), expect(200, "1001", "1200")] {
        view.update(cx, |view, cx| view.next_page_for_test(cx));
        fixture.wait_for_table(&view, cx);
        assert_eq!(ends(cx), page);
    }

    // The heading sorts: ascending, then descending, from the first page.
    for _ in 0..2 {
        let heading = cx.debug_bounds("database-column-n").unwrap().center();
        cx.simulate_click(heading, Default::default());
        fixture.wait_for_table(&view, cx);
    }
    assert_eq!(ends(cx), expect(500, "1200", "701"));
    view.update_in(cx, |view, window, cx| {
        view.filter_for_test("n between 10 and 12", window, cx)
    });
    fixture.wait_for_table(&view, cx);
    assert_eq!(ends(cx), expect(3, "12", "10"));

    // A condition cannot end the statement and start another one.
    view.update_in(cx, |view, window, cx| {
        view.filter_for_test("1 = 1); delete from numbers; --", window, cx)
    });
    fixture.wait_for_table(&view, cx);
    assert!(view.read_with(cx, |view, _| view.error().is_some()));
    assert_eq!(
        read_rows(&fixture.library(), "SELECT count(*) FROM numbers"),
        values(&[&[Some("1200")]])
    );
}

#[gpui::test]
async fn test_table_changes_are_previewed_and_submitted_together(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let view = fixture.table("books", cx);
    let grid = view.read_with(cx, |view, _| view.grid().clone());

    // Typed into the cell.
    let cell = cx.debug_bounds("database-cell-0-1").unwrap().center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: cell,
        button: gpui::MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(grid.read_with(cx, |grid, _| grid.editor_for_test().is_some()));
    cx.simulate_input("O'Notes");
    cx.dispatch_action(menu::Confirm);
    grid.update_in(cx, |grid, window, cx| {
        assert!(grid.editor_for_test().is_none());
        grid.set_value(Cell { row: 1, column: 2 }, None, cx);
        grid.select(Cell { row: 2, column: 0 }, false, cx);
        grid.delete_selected(cx);
        grid.add_row(window, cx);
        grid.set_value(Cell { row: 3, column: 1 }, text("New"), cx);
    });
    cx.run_until_parked();
    let expected = [
        r#"DELETE FROM "main"."books" WHERE "id" = '3';"#,
        r#"UPDATE "main"."books" SET "title" = 'O''Notes' WHERE "id" = '1';"#,
        r#"UPDATE "main"."books" SET "price" = NULL WHERE "id" = '2';"#,
        r#"INSERT INTO "main"."books" ("title") VALUES ('New');"#,
    ];
    view.update_in(cx, |view, window, cx| view.toggle_preview(window, cx));
    cx.run_until_parked();
    let preview = view.read_with(cx, |view, cx| {
        view.preview_for_test().unwrap().read(cx).text(cx)
    });
    assert_eq!(preview.lines().collect::<Vec<_>>(), expected);
    assert!(cx.debug_bounds("database-preview").is_some());

    // Nothing is sent before Submit, and other rows do not take the changes away.
    let titles = "SELECT id, title, price FROM books ORDER BY id";
    let before = values(&[
        &[Some("1"), Some("Notes"), Some("9.5")],
        &[Some("2"), Some("Compilers"), Some("30.0")],
        &[Some("3"), None, None],
    ]);
    assert_eq!(read_rows(&fixture.library(), titles), before);
    view.update(cx, |view, cx| view.sort_for_test("title", cx));
    view.read_with(cx, |view, cx| {
        assert_eq!(view.error(), Some("Submit or revert the changes first"));
        assert!(view.is_dirty(cx));
    });

    cx.dispatch_action(crate::SubmitChanges);
    fixture.wait_for_table(&view, cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.error().map(str::to_owned)),
        None
    );
    let after = values(&[
        &[Some("1"), Some("O'Notes"), Some("9.5")],
        &[Some("2"), Some("Compilers"), None],
        &[Some("3"), Some("New"), None],
    ]);
    assert_eq!(read_rows(&fixture.library(), titles), after);
    assert_eq!(grid_rows(&grid, cx).len(), 3);
    assert!(!view.read_with(cx, |view, cx| view.is_dirty(cx)));

    // The trigger refuses the second change, so the first one is not made either.
    grid.update_in(cx, |grid, window, cx| {
        grid.set_value(Cell { row: 0, column: 1 }, text("lost"), cx);
        grid.add_row(window, cx);
        grid.set_value(Cell { row: 3, column: 1 }, text(""), cx);
    });
    cx.dispatch_action(crate::SubmitChanges);
    fixture.wait_for_table(&view, cx);
    view.read_with(cx, |view, cx| {
        let error = view.error().unwrap();
        assert!(error.starts_with("Nothing was changed") && error.contains("empty title"));
        assert!(view.is_dirty(cx), "the changes can be corrected");
    });
    assert_eq!(read_rows(&fixture.library(), titles), after);
    cx.dispatch_action(crate::RevertChanges);
    assert!(!view.read_with(cx, |view, cx| view.is_dirty(cx)));
}

#[gpui::test]
async fn test_tables_without_a_key_and_views_are_not_changed(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    run_script(
        &fixture.library(),
        &[
            "CREATE TABLE plain (a TEXT)",
            "INSERT INTO plain VALUES ('x')",
        ],
    );
    for (table, can_insert) in [("plain", true), ("cheap_books", false)] {
        let view = fixture.table(table, cx);
        let grid = view.read_with(cx, |view, _| view.grid().clone());
        grid.update_in(cx, |grid, window, cx| {
            grid.select(Cell { row: 0, column: 0 }, false, cx);
            grid.set_value(Cell { row: 0, column: 0 }, text("changed"), cx);
            grid.delete_selected(cx);
            assert!(grid.edits().is_empty(), "{table}");
            grid.add_row(window, cx);
            assert_eq!(!grid.edits().is_empty(), can_insert, "{table}");
        });
    }
}

#[gpui::test]
async fn test_grid_draws_only_what_is_in_sight_and_copies(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    let columns: Vec<String> = (0..300)
        .map(|index| format!("i * {index} as c{index}"))
        .collect();
    let query = format!(
        "with recursive s(i) as (select 1 union all select i + 1 from s where i < 2000) \
         select {} from s",
        columns.join(", ")
    );
    fixture.run(&console, &query, cx);
    let grid = console.read_with(cx, |console, _| console.grids()[0].clone());
    assert_eq!(grid_rows(&grid, cx).len(), 2000);
    let drawn = grid.read_with(cx, |grid, _| grid.drawn_columns_for_test());
    assert!(drawn.start == 0 && drawn.len() < 60, "{drawn:?}");
    assert!(cx.debug_bounds("database-cell-0-1").is_some());
    assert!(cx.debug_bounds("database-cell-1500-1").is_none());

    let far = Cell {
        row: 1500,
        column: 250,
    };
    grid.update(cx, |grid, cx| {
        grid.select(far, false, cx);
        grid.scroll_for_test(far, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("database-cell-1500-250").is_some());
    assert!(cx.debug_bounds("database-cell-0-1").is_none());

    grid.update_in(cx, |grid, window, cx| {
        window.focus(&grid.focus_handle(cx), cx);
        grid.select(Cell { row: 0, column: 1 }, false, cx);
        grid.select(Cell { row: 1, column: 2 }, true, cx);
    });
    cx.dispatch_action(crate::CopyCells);
    let clipboard = |cx: &mut VisualTestContext| cx.read_from_clipboard().unwrap().text().unwrap();
    assert_eq!(clipboard(cx), "1\t2\n2\t4");
    grid.update(cx, |grid, cx| grid.copy_as(ExportFormat::Json, cx));
    let json = clipboard(cx);
    assert!(
        json.contains("\"c1\"") && !json.contains("\"c3\""),
        "{json}"
    );
}

#[gpui::test]
async fn test_results_say_when_they_are_cut(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    fixture.run(
        &console,
        "with recursive s(i) as (select 1 union all select i + 1 from s where i < 20000) \
         select i from s",
        cx,
    );
    let grid = console.read_with(cx, |console, _| console.grids()[0].clone());
    assert_eq!(grid_rows(&grid, cx).len(), 10_000);
    assert!(last_message(&console, cx).contains("cut at 10000 rows"));
}

#[gpui::test]
async fn test_results_share_a_limit(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    let large = "select printf('%.*c', 40000000, 'x') as a union all select 'next';";
    fixture.run(&console, &format!("{}select 1;", large.repeat(4)), cx);
    let messages: Vec<_> = console.read_with(cx, |console, _| {
        console
            .messages()
            .iter()
            .map(|message| message.text.clone())
            .collect()
    });
    let count = |part: &str| messages.iter().filter(|text| text.contains(part)).count();
    assert_eq!(count("cut at 32 MB"), 3, "{messages:?}");
    assert_eq!(count("cut at 13 MB"), 1, "{messages:?}");
    assert_eq!(count("already take 128 MB"), 1, "{messages:?}");
    assert_eq!(console.read_with(cx, |console, _| console.grids().len()), 4);

    // The next run starts without the results of the last one.
    fixture.run(&console, "select 1", cx);
    assert_eq!(console.read_with(cx, |console, _| console.grids().len()), 1);
}

#[gpui::test]
async fn test_table_is_exported_whole(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let view = fixture.table("authors", cx);
    let path = fixture.folder.join("authors.sql");
    view.update_in(cx, |view, window, cx| {
        view.export(ExportFormat::SqlInserts, window, cx)
    });
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    fixture.wait_until("the file is written", cx, |_, _| path.exists());
    settle(cx);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(r#"INSERT INTO "main"."authors""#) && text.contains("'Grace'"),
        "{text}"
    );
}

#[gpui::test]
async fn test_objects_are_shown_renamed_and_dropped_after_a_question(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    fixture.expand("library", cx);
    fixture.expand("main", cx);
    let operations = fixture.operations(cx);
    let books = DbObject::Table {
        name: "books".into(),
        kind: DbTableKind::Table,
    };

    cx.update(|window, cx| {
        operations.show_ddl("main".into(), books.clone(), window, cx);
    });
    fixture.wait_until("the definition is shown", cx, |this, cx| {
        this.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .is_some_and(|item| item.tab_content_text(0, cx) == "books [DDL]")
        })
    });
    let editor = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx).unwrap()
    });
    editor.read_with(cx, |editor, cx| {
        assert!(editor.text(cx).contains("CREATE TABLE books"));
        assert!(editor.read_only(cx));
    });

    fixture.change(books.clone(), cx);
    let (title, detail) = cx.pending_prompt().unwrap();
    assert_eq!(title, "Drop the table “books”?");
    for part in ["Source: library", "Schema: main", "Object: books"] {
        assert!(detail.contains(part), "{detail}");
    }
    cx.simulate_prompt_answer("Cancel");
    settle(cx);
    assert_eq!(fixture.tables(), ["authors", "books"]);

    cx.update(|window, cx| operations.rename_dialog("main".into(), books, window, cx));
    cx.run_until_parked();
    let dialog = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<RenameDialog>(cx).unwrap()
    });
    dialog.update_in(cx, |dialog, window, cx| {
        dialog
            .field
            .clone()
            .update(cx, |field, cx| field.set_text("old \"books\"", window, cx));
    });
    cx.dispatch_action(menu::Confirm);
    fixture.wait_until("the tree shows the new name", cx, |this, cx| {
        this.rows(cx)
            .iter()
            .any(|row| row.trim() == "old \"books\"")
    });

    cx.update(|window, cx| {
        operations.truncate("main".into(), "old \"books\"".into(), window, cx);
    });
    cx.run_until_parked();
    cx.simulate_prompt_answer("Truncate");
    fixture.wait_until("it is empty", cx, |this, _| {
        read_rows(
            &this.library(),
            "SELECT count(*) FROM \"old \"\"books\"\"\"",
        ) == values(&[&[Some("0")]])
    });
    fixture.change(
        DbObject::Table {
            name: "old \"books\"".into(),
            kind: DbTableKind::Table,
        },
        cx,
    );
    cx.simulate_prompt_answer("Drop");
    fixture.wait_until("it is dropped", cx, |this, cx| {
        !this.rows(cx).iter().any(|row| row.contains("books\"")) && this.tables() == ["authors"]
    });
}

#[gpui::test]
async fn test_views_close_their_connections(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::with_library(cx).await;
    let console = fixture.console(cx);
    fixture.run(&console, "select 1", cx);
    let connection = console.read_with(cx, |console, _| console.connection().clone());
    let key = fixture
        .store
        .read_with(cx, |store, _| store.entries()[0].key.clone());
    fixture
        .store
        .update(cx, |store, cx| store.disconnect(&key, cx));
    cx.run_until_parked();
    assert!(!connection.read_with(cx, |connection, _| connection.is_open()));

    fixture.run(&console, "select 1", cx);
    let weak = connection.downgrade();
    drop(connection);
    let id = console.entity_id();
    drop(console);
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.active_pane().clone().update(cx, |pane, cx| {
            pane.remove_item(id, false, true, window, cx);
        });
    });
    fixture.wait_until("the connection is gone", cx, |_, _| {
        weak.upgrade().is_none()
    });
}
