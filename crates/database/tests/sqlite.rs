//! Introspection, statements, transactions and table edits against real SQLite files.

use database::{
    CancellationToken, CellValue, ColumnInfo, DataSource, DbDriver, DbKeyKind, DbObjectKind,
    DbProperty, DbRowEdit, DbTableKind, ErrorKind, Limits, QueryResult, Result, SchemaObjects,
    Session, SortKey, TablePageRequest, TransactionMode, Truncation, split,
};
use std::{path::Path, time::Duration};

const LIMITS: Limits = Limits {
    rows: 100,
    bytes: 1 << 20,
};
const COUNT: &str = "SELECT count(*) FROM users";
/// Longer than any test waits, unless it is stopped.
const SLOW: &str =
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n";

fn source() -> DataSource {
    DataSource {
        id: "s1".into(),
        name: "app".into(),
        driver: DbDriver::Sqlite,
        file: Some("app.db".into()),
        ..Default::default()
    }
}

async fn open(root: &Path) -> Session {
    Session::open(&source(), None, Some(root)).await.unwrap()
}

async fn run(session: &mut Session, text: &str) -> Result<QueryResult> {
    session
        .execute(text, LIMITS, &CancellationToken::new())
        .await
}

async fn run_all(session: &mut Session, script: &[&str]) -> Result<()> {
    for text in script {
        run(session, text).await?;
    }
    Ok(())
}

async fn count(session: &mut Session) -> String {
    run(session, COUNT).await.unwrap().rows[0][0]
        .clone()
        .unwrap()
}

async fn setup() -> (tempfile::TempDir, Session) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::File::create(folder.path().join("app.db")).unwrap();
    let mut session = open(folder.path()).await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT, avatar BLOB)",
            "CREATE UNIQUE INDEX users_name ON users (name)",
            "CREATE VIEW named AS SELECT name FROM users",
            "INSERT INTO users (name, note, avatar) VALUES ('ann', NULL, x'CAFE'), ('bob', 'hi', NULL), ('cy', 'x', NULL)",
        ],
    )
    .await
    .unwrap();
    (folder, session)
}

#[tokio::test]
async fn introspects_schemas_tables_columns_and_indexes() -> Result<()> {
    let (_folder, mut session) = setup().await;
    assert_eq!(session.schemas(false).await?, ["main"]);
    assert_eq!(session.current_schema().await?.as_deref(), Some("main"));
    let tables = session.tables("main").await?;
    let names: Vec<_> = tables
        .iter()
        .map(|table| (table.name.as_str(), table.kind))
        .collect();
    assert_eq!(
        names,
        [("named", DbTableKind::View), ("users", DbTableKind::Table)]
    );
    let details = session.table_details("main", "users").await?;
    let columns: Vec<_> = details
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.primary_key, column.nullable))
        .collect();
    assert_eq!(
        columns,
        [
            ("id", true, true),
            ("name", false, false),
            ("note", false, true),
            ("avatar", false, true)
        ]
    );
    assert_eq!(details.indexes.len(), 1);
    assert_eq!(details.indexes[0].name, "users_name");
    assert!(details.indexes[0].unique);
    assert_eq!(details.indexes[0].columns, ["name"]);
    assert_eq!(
        details.indexes[0].key, None,
        "a unique index is not a constraint"
    );
    Ok(())
}

#[tokio::test]
async fn tells_key_indexes_from_plain_ones() -> Result<()> {
    let (_folder, mut session) = setup().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE codes (region TEXT, code TEXT, label TEXT, PRIMARY KEY (region, code), UNIQUE (label))",
            "CREATE INDEX codes_label ON codes (label, code)",
        ],
    )
    .await?;
    let details = session.table_details("main", "codes").await?;
    let mut keys: Vec<_> = details
        .indexes
        .iter()
        .map(|index| (index.columns.join(","), index.unique, index.key))
        .collect();
    keys.sort_by(|first, second| first.0.cmp(&second.0));
    assert_eq!(
        keys,
        [
            ("label".into(), true, Some(DbKeyKind::Unique)),
            ("label,code".into(), false, None),
            ("region,code".into(), true, Some(DbKeyKind::Primary)),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn reads_foreign_keys_that_name_no_columns() -> Result<()> {
    let (_folder, mut session) = setup().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE notes (user_id INTEGER REFERENCES users, a INT, b INT, \
             FOREIGN KEY (a, b) REFERENCES pairs (x, y))",
            "CREATE TABLE pairs (x INT, y INT, PRIMARY KEY (x, y))",
        ],
    )
    .await?;
    let details = session.table_details("main", "notes").await?;
    let keys: Vec<_> = details
        .foreign_keys
        .iter()
        .map(|key| {
            (
                key.columns.join(","),
                key.ref_table.as_str(),
                key.ref_columns.join(","),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("a,b".into(), "pairs", "x,y".into()),
            ("user_id".into(), "users", "id".into())
        ]
    );
    Ok(())
}

#[tokio::test]
async fn queries_with_limits_nulls_and_blobs() -> Result<()> {
    let (_folder, mut session) = setup().await;
    let cancel = CancellationToken::new();
    let query = "SELECT id, name, note, avatar FROM users ORDER BY id";
    let result = session
        .execute(query, Limits { rows: 2, ..LIMITS }, &cancel)
        .await?;
    let names: Vec<_> = result
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(names, ["id", "name", "note", "avatar"]);
    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.truncation, Some(Truncation::Rows));
    assert_eq!(
        result.rows[0],
        [
            Some("1".into()),
            Some("ann".into()),
            None,
            Some("0xCAFE".into())
        ]
    );
    assert_eq!(result.affected, None);

    let exact = session
        .execute(query, Limits { rows: 3, ..LIMITS }, &cancel)
        .await?;
    assert_eq!((exact.rows.len(), exact.truncation), (3, None));
    let small = session
        .execute(
            query,
            Limits {
                rows: 100,
                bytes: 5,
            },
            &cancel,
        )
        .await?;
    assert_eq!(
        (small.rows.len(), small.truncation),
        (1, Some(Truncation::Bytes))
    );

    let empty = run(&mut session, "SELECT name FROM users WHERE id < 0").await?;
    assert!(empty.rows.is_empty() && empty.affected.is_none());
    assert_eq!(
        empty.columns.len(),
        1,
        "columns of an empty result come from the prepared statement"
    );

    let update = run(&mut session, "UPDATE users SET note = 'n' WHERE id > 1").await?;
    assert_eq!(update.affected, Some(2));

    let error = run(&mut session, "SELECT nope FROM users")
        .await
        .unwrap_err();
    assert!(error.message.contains("nope"), "{}", error.message);
    assert_eq!(
        count(&mut session).await,
        "3",
        "an error leaves the connection usable"
    );
    Ok(())
}

#[tokio::test]
async fn one_statement_at_a_time() -> Result<()> {
    let (_folder, mut session) = setup().await;
    assert!(
        run(&mut session, "SELECT 1; DELETE FROM users")
            .await
            .is_err()
    );
    assert!(run(&mut session, " -- nothing").await.is_err());
    assert!(run(&mut session, "SELECT 1\0").await.is_err());
    assert_eq!(count(&mut session).await, "3");
    Ok(())
}

fn cell(column: &str, value: &str) -> CellValue {
    CellValue {
        column: column.into(),
        value: Some(value.into()),
    }
}

fn page(table: &str, rows: usize) -> TablePageRequest {
    TablePageRequest {
        table: table.into(),
        filter: None,
        sort: Vec::new(),
        offset: 0,
        limits: Limits { rows, ..LIMITS },
    }
}

async fn columns(session: &mut Session, table: &str) -> Vec<ColumnInfo> {
    session.columns("main", table).await.unwrap()
}

#[tokio::test]
async fn pages_sorts_filters_and_edits_in_a_transaction() -> Result<()> {
    let (_folder, mut session) = setup().await;
    let cancel = CancellationToken::new();
    let users = columns(&mut session, "users").await;
    let sort = vec![SortKey {
        column: "name".into(),
        descending: true,
    }];
    let first = TablePageRequest {
        filter: Some("id > 0".into()),
        sort: sort.clone(),
        ..page("users", 2)
    };
    let result = session.table_page("main", &first, &users, &cancel).await?;
    assert_eq!(
        (result.rows.len(), result.truncation),
        (2, Some(Truncation::Rows))
    );
    assert_eq!(result.rows[0][1].as_deref(), Some("cy"));
    let last = TablePageRequest {
        sort,
        offset: 2,
        ..page("users", 2)
    };
    let result = session.table_page("main", &last, &users, &cancel).await?;
    assert_eq!((result.rows.len(), result.truncation), (1, None));
    let none = TablePageRequest {
        filter: Some("id < 0".into()),
        ..page("users", 2)
    };
    assert_eq!(
        session
            .table_page("main", &none, &users, &cancel)
            .await?
            .columns
            .len(),
        4
    );
    let several = TablePageRequest {
        filter: Some("1 = 1); DELETE FROM users --".into()),
        ..page("users", 2)
    };
    assert!(
        session
            .table_page("main", &several, &users, &cancel)
            .await
            .is_err()
    );

    let key = |id: &str| vec![cell("id", id)];
    let edits = [
        DbRowEdit::Update {
            key: key("1"),
            values: vec![cell("note", "it's")],
        },
        DbRowEdit::Delete { key: key("2") },
        DbRowEdit::Insert {
            values: vec![cell("name", "dee")],
        },
    ];
    assert_eq!(session.submit("main", "users", &edits, &users).await?, 3);
    let result = run(&mut session, "SELECT name, note FROM users ORDER BY id").await?;
    let text = |value: &str| Some(value.to_owned());
    assert_eq!(
        result.rows,
        [
            [text("ann"), text("it's")],
            [text("cy"), text("x")],
            [text("dee"), None]
        ]
    );

    // A failing edit, and one that finds no row, roll back the whole batch.
    for second in [
        DbRowEdit::Insert {
            values: vec![cell("name", "cy")],
        },
        DbRowEdit::Update {
            key: key("99"),
            values: vec![cell("note", "x")],
        },
    ] {
        let edits = [DbRowEdit::Delete { key: key("1") }, second];
        let error = session
            .submit("main", "users", &edits, &users)
            .await
            .unwrap_err();
        assert!(
            error.message.starts_with("Nothing was saved"),
            "{}",
            error.message
        );
        assert_eq!(count(&mut session).await, "3");
    }
    Ok(())
}

/// Edits made from what the grid shows: a binary cell is `0x…` hex.
#[tokio::test]
async fn submits_binary_keys_and_values_as_bytes() -> Result<()> {
    let (_folder, mut session) = setup().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE files (id BLOB PRIMARY KEY, name TEXT, data BLOB, size INTEGER)",
            "INSERT INTO files VALUES (x'0102', 'a', x'CAFE', 1), (x'0304', 'b', NULL, 2)",
        ],
    )
    .await?;
    let files = columns(&mut session, "files").await;
    let result = session
        .table_page(
            "main",
            &page("files", 10),
            &files,
            &CancellationToken::new(),
        )
        .await?;
    let shown: Vec<_> = result
        .rows
        .iter()
        .map(|row| row[0].clone().unwrap())
        .collect();
    assert_eq!(shown, ["0x0102", "0x0304"]);
    let edits = [
        DbRowEdit::Update {
            key: vec![cell("id", "0x0102")],
            values: vec![
                cell("name", "'; DROP TABLE files --"),
                cell("data", "0xCAFF"),
                cell("size", "7"),
            ],
        },
        DbRowEdit::Delete {
            key: vec![cell("id", "0x0304")],
        },
        DbRowEdit::Insert {
            values: vec![cell("id", "0x05"), cell("name", "0x0A"), cell("data", "0x")],
        },
    ];
    assert_eq!(session.submit("main", "files", &edits, &files).await?, 3);
    let query =
        "SELECT hex(id), name, typeof(data), hex(data), typeof(size) FROM files ORDER BY id";
    let result = run(&mut session, query).await?;
    let cells = |row: &[&str]| {
        row.iter()
            .map(|value| Some(value.to_string()))
            .collect::<Vec<_>>()
    };
    // A hex-looking value of a text column stays text.
    assert_eq!(
        result.rows,
        [
            cells(&["0102", "'; DROP TABLE files --", "blob", "CAFF", "integer"]),
            cells(&["05", "0x0A", "blob", "", "null"])
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_missing_file_is_not_created() {
    let folder = tempfile::tempdir().unwrap();
    let error = Session::open(&source(), None, Some(folder.path()))
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert!(!folder.path().join("app.db").exists());
}

#[tokio::test]
async fn tells_the_server_and_closes() -> Result<()> {
    let (_folder, mut session) = setup().await;
    let info = session.server_info().await?;
    assert!(info.version.starts_with("SQLite 3") && info.is_encrypted.is_none());
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_read_only_source_changes_nothing() -> Result<()> {
    let (folder, session) = setup().await;
    session.close().await;
    let before = std::fs::read(folder.path().join("app.db")).unwrap();
    let read_only = DataSource {
        read_only: true,
        ..source()
    };
    let mut session = Session::open(&read_only, None, Some(folder.path())).await?;
    assert_eq!(count(&mut session).await, "3");
    for text in [
        "DELETE FROM users WHERE id = 1",
        "PRAGMA query_only = OFF",
        "ATTACH 'x' AS x",
        "BEGIN",
        "VACUUM",
    ] {
        assert_eq!(
            run(&mut session, text).await.unwrap_err().kind,
            ErrorKind::ReadOnly,
            "{text}"
        );
    }
    let users = columns(&mut session, "users").await;
    let edits = [DbRowEdit::Delete {
        key: vec![cell("id", "1")],
    }];
    assert_eq!(
        session
            .submit("main", "users", &edits, &users)
            .await
            .unwrap_err()
            .kind,
        ErrorKind::ReadOnly
    );
    assert!(
        session
            .set_transaction_mode(TransactionMode::Manual)
            .await
            .is_err()
    );
    session.close().await;
    assert_eq!(std::fs::read(folder.path().join("app.db")).unwrap(), before);
    Ok(())
}

#[tokio::test]
async fn manual_commit_keeps_a_transaction_until_commit_or_rollback() -> Result<()> {
    let (folder, mut session) = setup().await;
    let mut other = open(folder.path()).await;
    session
        .set_transaction_mode(TransactionMode::Manual)
        .await?;
    run(&mut session, "INSERT INTO users (name) VALUES ('dee')").await?;
    assert!(session.is_in_transaction());
    assert_eq!(count(&mut session).await, "4");
    assert_eq!(
        count(&mut other).await,
        "3",
        "another connection reads committed rows"
    );
    session.finish_transaction(false).await?;
    assert_eq!(count(&mut session).await, "3");
    session.finish_transaction(true).await?;

    run(&mut session, "INSERT INTO users (name) VALUES ('eve')").await?;
    assert!(
        session
            .set_transaction_mode(TransactionMode::Auto)
            .await
            .is_err()
    );
    session.finish_transaction(true).await?;
    assert_eq!(count(&mut other).await, "4");
    session.set_transaction_mode(TransactionMode::Auto).await?;
    run(&mut session, "DELETE FROM users WHERE name = 'eve'").await?;
    assert_eq!(count(&mut other).await, "3");
    Ok(())
}

#[tokio::test]
async fn transactions_written_as_statements_are_seen() -> Result<()> {
    let (folder, mut session) = setup().await;
    let mut other = open(folder.path()).await;
    run_all(
        &mut session,
        &["-- comment first\nBEGIN IMMEDIATE", "DELETE FROM users"],
    )
    .await?;
    assert!(session.is_in_transaction());
    assert_eq!(
        (count(&mut session).await, count(&mut other).await),
        ("0".into(), "3".into())
    );
    run(&mut session, "ROLLBACK").await?;
    assert!(!session.is_in_transaction());
    run_all(
        &mut session,
        &["SAVEPOINT a", "DELETE FROM users WHERE id = 1"],
    )
    .await?;
    assert!(session.is_in_transaction());
    run(&mut session, "RELEASE a").await?;
    assert!(!session.is_in_transaction());
    assert_eq!(count(&mut other).await, "2");
    // An error that ends the transaction in SQLite says so.
    run_all(&mut session, &["BEGIN", "DELETE FROM users WHERE id = 2"]).await?;
    let error = run(
        &mut session,
        "INSERT OR ROLLBACK INTO users (id, name) VALUES (3, 'x')",
    )
    .await
    .unwrap_err();
    assert!(
        error
            .message
            .ends_with("The open transaction was rolled back."),
        "{}",
        error.message
    );
    assert!(!session.is_in_transaction());
    assert_eq!(count(&mut session).await, "2");
    Ok(())
}

#[tokio::test]
async fn closing_rolls_back_and_frees_the_file() -> Result<()> {
    let (folder, mut session) = setup().await;
    run_all(
        &mut session,
        &[
            "CREATE TEMP TABLE work (id INTEGER)",
            "BEGIN",
            "DELETE FROM users",
        ],
    )
    .await?;
    session.close().await;
    let mut other = open(folder.path()).await;
    assert_eq!(count(&mut other).await, "3");
    assert!(
        run(&mut other, "SELECT * FROM work").await.is_err(),
        "a temporary table belongs to its connection"
    );
    let users = columns(&mut other, "users").await;
    let edits = [DbRowEdit::Insert {
        values: vec![cell("name", "dee")],
    }];
    assert_eq!(other.submit("main", "users", &edits, &users).await?, 1);
    Ok(())
}

#[tokio::test]
async fn cancelling_stops_a_statement_and_keeps_the_connection() -> Result<()> {
    let (_folder, mut session) = setup().await;
    run_all(
        &mut session,
        &[
            "CREATE TEMP TABLE work (id INTEGER)",
            "BEGIN",
            "DELETE FROM users WHERE id = 1",
        ],
    )
    .await?;
    let cancel = CancellationToken::new();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let (stopped, ()) = tokio::join!(session.execute(SLOW, LIMITS, &cancel), stop);
    assert_eq!(stopped.unwrap_err().kind, ErrorKind::Cancelled);
    assert!(session.is_open() && session.is_in_transaction());
    assert_eq!(
        count(&mut session).await,
        "2",
        "the transaction is still open"
    );
    run(&mut session, "SELECT * FROM work").await?;
    run(&mut session, "ROLLBACK").await?;
    assert_eq!(count(&mut session).await, "3");
    Ok(())
}

#[tokio::test]
async fn a_statement_cut_at_the_limit_is_stopped() -> Result<()> {
    let (_folder, mut session) = setup().await;
    let endless = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT i FROM n";
    let result = run(&mut session, endless).await?;
    assert_eq!(
        (result.rows.len(), result.truncation),
        (100, Some(Truncation::Rows))
    );
    assert_eq!(count(&mut session).await, "3");
    Ok(())
}

#[tokio::test]
async fn ddl_of_tables_views_and_triggers() -> Result<()> {
    let (_folder, mut session) = setup().await;
    assert_eq!(
        session.table_ddl("main", "users").await?,
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT, avatar BLOB);\n\n\
         CREATE UNIQUE INDEX users_name ON users (name);\n"
    );
    assert_eq!(
        session.table_ddl("main", "named").await?,
        "CREATE VIEW named AS SELECT name FROM users;\n"
    );
    assert_eq!(
        session.table_ddl("main", "nope").await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    run(
        &mut session,
        "CREATE TRIGGER users_touch AFTER UPDATE ON users BEGIN SELECT 1; END",
    )
    .await?;
    let details = session.table_details("main", "users").await?;
    let triggers: Vec<_> = details
        .triggers
        .iter()
        .map(|trigger| {
            (
                trigger.name.as_str(),
                trigger.timing.as_str(),
                trigger.events.as_str(),
            )
        })
        .collect();
    assert_eq!(triggers, [("users_touch", "after", "update")]);
    let definition = session
        .object_ddl("main", DbObjectKind::Trigger, "users_touch")
        .await?;
    assert!(
        definition.starts_with("CREATE TRIGGER users_touch"),
        "{definition}"
    );
    assert_eq!(
        session.schema_objects("main").await?,
        SchemaObjects::default()
    );
    Ok(())
}

#[tokio::test]
async fn scripts_and_the_statement_at_the_caret_keep_trigger_bodies_whole() -> Result<()> {
    let (_folder, mut session) = setup().await;
    let script = "CREATE TABLE log (msg TEXT);\nCREATE TRIGGER users_added AFTER INSERT ON users BEGIN\n  \
                  INSERT INTO log VALUES ('added ' || NEW.name);\n  UPDATE users SET note = 'logged' WHERE id = NEW.id;\nEND;\n\
                  INSERT INTO users (name) VALUES ('dee');";
    for statement in split::split(script, DbDriver::Sqlite) {
        run(&mut session, &statement.text).await?;
    }
    let query =
        "SELECT (SELECT group_concat(msg) FROM log), (SELECT note FROM users WHERE name = 'dee')";
    assert_eq!(
        run(&mut session, query).await?.rows,
        [[Some("added dee".into()), Some("logged".into())]]
    );
    // Running the statement at the caret on the body's DELETE creates the trigger and deletes nothing.
    let console = "CREATE TRIGGER users_gone AFTER DELETE ON users BEGIN\n  DELETE FROM log;\nEND;";
    let caret = console.find("FROM log").unwrap();
    let statement = split::statement_at(console, caret, DbDriver::Sqlite).unwrap();
    run(&mut session, &statement.text).await?;
    assert_eq!(
        run(&mut session, "SELECT count(*) FROM log").await?.rows,
        [[Some("1".into())]]
    );
    Ok(())
}

#[tokio::test]
async fn applies_properties_and_the_startup_script_on_connect() -> Result<()> {
    let (folder, _session) = setup().await;
    let source = DataSource {
        properties: vec![DbProperty {
            name: "cache_size".into(),
            value: "-1234".into(),
        }],
        startup_script: "CREATE TEMP TABLE boot (x); INSERT INTO boot VALUES (7);".into(),
        ..source()
    };
    let mut session = Session::open(&source, None, Some(folder.path())).await?;
    let query = "SELECT (SELECT x FROM boot), (SELECT cache_size FROM pragma_cache_size)";
    assert_eq!(
        run(&mut session, query).await?.rows,
        [[Some("7".into()), Some("-1234".into())]]
    );
    Ok(())
}

/// What a connection and a large result take: `cargo test -p database -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "measures memory"]
async fn memory_of_connections_and_results() -> Result<()> {
    #[allow(
        clippy::disallowed_methods,
        reason = "a test may wait for a short program"
    )]
    fn resident_kilobytes() -> i64 {
        let process = std::process::id().to_string();
        let output = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &process])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    let (folder, mut session) = setup().await;
    let before = resident_kilobytes();
    let mut sessions = Vec::new();
    for _ in 0..20 {
        let mut session = open(folder.path()).await;
        session.tables("main").await?;
        sessions.push(session);
    }
    println!(
        "one SQLite connection: {} KB",
        (resident_kilobytes() - before) / 20
    );
    let before = resident_kilobytes();
    let rows = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) \
                SELECT i, 'name ' || i, 'some longer text of a row ' || i, NULL, i * 1.5 FROM n";
    let limits = Limits {
        rows: 100_000,
        bytes: usize::MAX,
    };
    let result = session
        .execute(rows, limits, &CancellationToken::new())
        .await?;
    let text: usize = result
        .rows
        .iter()
        .flatten()
        .flatten()
        .map(String::len)
        .sum();
    println!(
        "100,000 rows of 5 columns, {} KB of text: {} KB in {:?}",
        text / 1024,
        resident_kilobytes() - before,
        result.elapsed
    );
    Ok(())
}
