//! The engine against real MySQL servers. Each test starts an empty server of its own in a
//! temporary folder and stops it at the end, so no other database can be reached by mistake.
//!
//! `ONEIDE_MYSQL_BIN=<folder with mysqld> cargo test -p database --test mysql -- --ignored`

#![allow(clippy::disallowed_methods, reason = "doesn't run in the main binary")]

use database::{
    CancellationToken, CellValue, ColumnInfo, DataSource, DbDriver, DbKeyKind, DbObject,
    DbObjectKind, DbProperty, DbRowEdit, DbSslMode, DbTableKind, ErrorKind, Limits, QueryResult,
    Result, Session, SortKey, TablePageRequest, TransactionMode, Truncation, sql,
};
use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const LIMITS: Limits = Limits {
    rows: 100,
    bytes: 1 << 20,
};
const PASSWORD: &str = "only for this test";

struct Server {
    folder: tempfile::TempDir,
    process: Child,
    port: u16,
}

fn program() -> PathBuf {
    let folder = std::env::var_os("ONEIDE_MYSQL_BIN")
        .expect("ONEIDE_MYSQL_BIN names the folder with the MySQL programs");
    Path::new(&folder).join("mysqld")
}

fn check(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn temporary_folder() -> tempfile::TempDir {
    // The path of a socket has to be short.
    tempfile::Builder::new()
        .prefix("my")
        .tempdir_in("/tmp")
        .unwrap()
}

impl Server {
    async fn start() -> Self {
        let folder = temporary_folder();
        let path = |name: &str| folder.path().join(name);
        check(
            Command::new(program())
                .args(["--no-defaults", "--initialize-insecure"])
                .arg(format!("--datadir={}", path("data").display())),
        );
        std::fs::write(
            path("users.sql"),
            format!(
                "CREATE USER tester@'%' IDENTIFIED BY '{PASSWORD}';\n\
                 GRANT ALL ON *.* TO tester@'%';\nDROP USER root@localhost;\nCREATE DATABASE app;\n"
            ),
        )
        .unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = std::fs::File::create(path("log")).unwrap();
        let process = Command::new(program())
            .arg("--no-defaults")
            .arg(format!("--datadir={}", path("data").display()))
            .arg(format!("--socket={}", path("socket").display()))
            .arg(format!("--pid-file={}", path("pid").display()))
            .arg(format!("--init-file={}", path("users.sql").display()))
            .arg(format!("--port={port}"))
            .args(["--bind-address=127.0.0.1", "--mysqlx=OFF"])
            .args(["--skip-log-bin", "--performance-schema=OFF"])
            .args(["--innodb-buffer-pool-size=32M", "--max-connections=20"])
            .args(["--innodb-flush-log-at-trx-commit=0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let server = Self {
            folder,
            process,
            port,
        };
        let started = Instant::now();
        loop {
            match open(&server.source()).await {
                Ok(session) => {
                    session.close().await;
                    return server;
                }
                Err(error) => assert!(
                    started.elapsed() < Duration::from_secs(40),
                    "{error}: {}",
                    std::fs::read_to_string(server.folder.path().join("log")).unwrap()
                ),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn source(&self) -> DataSource {
        DataSource {
            id: "s1".into(),
            name: "app".into(),
            driver: DbDriver::Mysql,
            host: "127.0.0.1".into(),
            port: Some(self.port),
            database: "app".into(),
            user: "tester".into(),
            ssl: DbSslMode::Disable,
            ..Default::default()
        }
    }

    async fn open(&self) -> Session {
        open(&self.source()).await.unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        check(Command::new("kill").args(["-TERM", &self.process.id().to_string()]));
        for _ in 0..200 {
            if self.process.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }
}

async fn open(source: &DataSource) -> Result<Session> {
    Session::open(source, Some(PASSWORD), None).await
}

async fn run(session: &mut Session, text: &str) -> Result<QueryResult> {
    session
        .execute(text, LIMITS, &CancellationToken::new())
        .await
}

async fn run_all(session: &mut Session, script: &[&str]) {
    for text in script {
        if let Err(error) = run(session, text).await {
            panic!("{text}: {error}");
        }
    }
}

async fn value(session: &mut Session, text: &str) -> Option<String> {
    match run(session, text).await {
        Ok(result) => result.rows[0][0].clone(),
        Err(error) => panic!("{text}: {error}"),
    }
}

fn cell(column: &str, value: Option<&str>) -> CellValue {
    CellValue {
        column: column.into(),
        value: value.map(Into::into),
    }
}

async fn page(session: &mut Session, table: &str, columns: &[ColumnInfo]) -> Result<QueryResult> {
    let request = TablePageRequest {
        table: table.into(),
        filter: None,
        sort: Vec::new(),
        offset: 0,
        limits: LIMITS,
    };
    session
        .table_page("app", &request, columns, &CancellationToken::new())
        .await
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn connects_and_tells_what_went_wrong() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let info = session.server_info().await?;
    assert!(info.version.starts_with("MySQL 8."), "{info:?}");
    assert_eq!(info.is_encrypted, Some(false));
    assert_eq!(session.current_schema().await?.as_deref(), Some("app"));
    for name in ["sql_mode", "time_zone"] {
        let ours = value(&mut session, &format!("SELECT @@SESSION.{name}")).await;
        let default = value(&mut session, &format!("SELECT @@GLOBAL.{name}")).await;
        // The driver asks for IGNORE_SPACE when it connects, and has no setting for it.
        let ours = ours.map(|value| value.replace("IGNORE_SPACE,", ""));
        assert_eq!(ours, default);
    }

    let refused = Session::open(&server.source(), Some("wrong"), None).await;
    let error = refused.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Authentication, "{error}");
    let error = Session::open(&server.source(), None, None)
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::Authentication, "{error}");
    let missing = DataSource {
        database: "missing".into(),
        ..server.source()
    };
    let error = open(&missing).await.err().unwrap();
    assert!(error.message.contains("missing"), "{error}");

    let authority = server.folder.path().join("data/ca.pem");
    let with_mode = |ssl, has_authority: bool| DataSource {
        ssl,
        ssl_ca_file: if has_authority {
            authority.to_string_lossy().into_owned()
        } else {
            String::new()
        },
        ..server.source()
    };
    for ssl in [DbSslMode::Prefer, DbSslMode::Require] {
        let session = open(&with_mode(ssl, false)).await;
        let mut session = session.unwrap_or_else(|error| panic!("{ssl:?}: {error}"));
        assert_eq!(
            session.server_info().await?.is_encrypted,
            Some(true),
            "{ssl:?}"
        );
    }
    for (ssl, has_authority) in [
        (DbSslMode::VerifyFull, true),
        (DbSslMode::VerifyFull, false),
        (DbSslMode::VerifyCa, false),
    ] {
        let refused = open(&with_mode(ssl, has_authority)).await;
        assert!(refused.is_err(), "{ssl:?} {has_authority}");
    }

    let socket = DataSource {
        host: server
            .folder
            .path()
            .join("socket")
            .to_string_lossy()
            .into_owned(),
        ..server.source()
    };
    for ssl in [DbSslMode::Disable, DbSslMode::Prefer, DbSslMode::Require] {
        let session = open(&DataSource {
            ssl,
            ..socket.clone()
        })
        .await;
        let mut session = session.unwrap_or_else(|error| panic!("socket, {ssl:?}: {error}"));
        assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn introspects_every_kind_of_object() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE DATABASE `Sales ``EU```",
            "CREATE TABLE users (id int unsigned AUTO_INCREMENT PRIMARY KEY, name varchar(20) NOT NULL UNIQUE COMMENT 'full; name', \
             feeling enum('sad','o''k') DEFAULT 'sad', price decimal(10,2) DEFAULT 1.50, flag tinyint(1), \
             twice decimal(12,2) AS (price * 2) STORED, KEY users_price (price DESC, feeling), KEY users_lower ((lower(name)))) COMMENT 'people'",
            "CREATE TABLE `Sales ``EU```.`Order's` (a int, b int, `user` int unsigned, PRIMARY KEY (b, a), FOREIGN KEY (`user`) REFERENCES app.users (id))",
            "CREATE TABLE `lines` (x int, y int, FOREIGN KEY (y, x) REFERENCES `Sales ``EU```.`Order's` (b, a))",
            "CREATE VIEW names AS SELECT name FROM users",
            "CREATE FUNCTION plus_one(a int, b varchar(5)) RETURNS int DETERMINISTIC RETURN a + 1",
            "CREATE PROCEDURE tidy(IN a int, OUT b int) BEGIN DELETE FROM `lines`; SET b = a; END",
            "CREATE TRIGGER touched BEFORE UPDATE ON users FOR EACH ROW BEGIN SET NEW.name = trim(NEW.name); END",
        ],
    )
    .await;
    assert_eq!(session.schemas(false).await?, ["app", "Sales `EU`"]);
    assert!(
        session
            .schemas(true)
            .await?
            .contains(&"information_schema".into())
    );
    let tables = session.tables("app").await?;
    let kinds: Vec<_> = tables
        .iter()
        .map(|table| (table.name.as_str(), table.kind, table.comment.as_deref()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("lines", DbTableKind::Table, None),
            ("names", DbTableKind::View, None),
            ("users", DbTableKind::Table, Some("people")),
        ]
    );
    let users = session.table_details("app", "users").await?;
    let columns: Vec<_> = users
        .columns
        .iter()
        .map(|column| {
            (
                column.name.as_str(),
                column.data_type.as_str(),
                column.nullable,
                column.primary_key,
                column.default.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        columns,
        [
            ("id", "int unsigned", false, true, None),
            ("name", "varchar(20)", false, false, None),
            ("feeling", "enum('sad','o''k')", true, false, Some("sad")),
            ("price", "decimal(10,2)", true, false, Some("1.50")),
            ("flag", "tinyint(1)", true, false, None),
            ("twice", "decimal(12,2)", true, false, None),
        ]
    );
    assert_eq!(users.columns[1].comment.as_deref(), Some("full; name"));
    let indexes: Vec<_> = users
        .indexes
        .iter()
        .map(|index| {
            (
                index.name.as_str(),
                index.columns.len(),
                index.unique,
                index.key,
            )
        })
        .collect();
    assert_eq!(
        indexes,
        [
            ("name", 1, true, Some(DbKeyKind::Unique)),
            ("PRIMARY", 1, true, Some(DbKeyKind::Primary)),
            ("users_lower", 1, false, None),
            ("users_price", 2, false, None),
        ]
    );
    assert_eq!(users.triggers.len(), 1);
    assert_eq!(users.triggers[0].timing, "before");
    assert_eq!(users.triggers[0].events, "update");

    let keys = session.table_details("app", "lines").await?.foreign_keys;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].columns, ["y", "x"]);
    assert_eq!(keys[0].ref_schema, "Sales `EU`");
    assert_eq!(keys[0].ref_table, "Order's");
    assert_eq!(keys[0].ref_columns, ["b", "a"]);
    let orders = session.columns("Sales `EU`", "Order's").await?;
    let keys: Vec<_> = orders.iter().map(|column| column.primary_key).collect();
    assert_eq!(keys, [true, true, false]);

    let routines: Vec<_> = session
        .schema_objects("app")
        .await?
        .routines
        .into_iter()
        .map(|routine| (routine.name, routine.kind, routine.arguments))
        .collect();
    assert_eq!(
        routines,
        [
            (
                "plus_one".into(),
                DbObjectKind::Function,
                "a int, b varchar(5)".into()
            ),
            (
                "tidy".into(),
                DbObjectKind::Procedure,
                "a int, b int".to_owned()
            ),
        ]
    );
    for (kind, name) in [
        (DbObjectKind::Function, "plus_one"),
        (DbObjectKind::Procedure, "tidy"),
        (DbObjectKind::Trigger, "touched"),
    ] {
        let definition = session.object_ddl("app", kind, name).await?;
        assert!(definition.starts_with("CREATE "), "{definition}");
        assert!(definition.contains(name), "{definition}");
    }

    let mut script = String::new();
    for table in ["users", "names"] {
        script.push_str(&session.table_ddl("app", table).await?);
        script.push('\n');
    }
    run(&mut session, "CREATE DATABASE again").await?;
    let mut again = open(&DataSource {
        database: "again".into(),
        ..server.source()
    })
    .await?;
    for statement in database::split::split(&script, DbDriver::Mysql) {
        if let Err(error) = run(&mut again, &statement.text).await {
            panic!("{}: {error}", statement.text);
        }
    }
    let mut copy = again.table_details("again", "users").await?;
    copy.triggers = users.triggers.clone();
    assert_eq!(copy, users);
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn shows_values_of_every_type_as_the_server_writes_them() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    for (data_type, literal, expected) in [
        ("tinyint(1)", "1", "1"),
        (
            "bigint unsigned",
            "18446744073709551615",
            "18446744073709551615",
        ),
        (
            "decimal(30,9)",
            "12345678901234567890.123456789",
            "12345678901234567890.123456789",
        ),
        ("double", "0.1", "0.1"),
        ("char(4)", "'ab'", "ab"),
        ("varchar(30)", "'héllo 世界 🙂'", "héllo 世界 🙂"),
        ("varchar(30) COLLATE utf8mb4_bin", "'é'", "é"),
        ("longtext", "'it''s \\\\ \"x\"'", "it's \\ \"x\""),
        ("binary(3)", "x'0061'", "0x006100"),
        ("varbinary(9)", "x'CAFE'", "0xCAFE"),
        ("blob", "'text'", "text"),
        ("date", "'2026-12-31'", "2026-12-31"),
        (
            "datetime(6)",
            "'2026-12-31 23:59:59.123456'",
            "2026-12-31 23:59:59.123456",
        ),
        ("timestamp", "'2026-12-31 23:59:59'", "2026-12-31 23:59:59"),
        ("time", "'-838:59:59'", "-838:59:59"),
        ("year", "2026", "2026"),
        ("json", "'{\"b\": [1, null]}'", "{\"b\": [1, null]}"),
        ("enum('a','b')", "'b'", "b"),
        ("set('a','b','c')", "'a,c'", "a,c"),
        ("bit(3)", "b'101'", "0x05"),
        ("bit(16)", "b'100000101000001'", "0x4141"),
        (
            "point",
            "ST_GeomFromText('POINT(1 2)')",
            "0x000000000101000000000000000000F03F0000000000000040",
        ),
    ] {
        run_all(
            &mut session,
            &[
                "DROP TABLE IF EXISTS v",
                &format!("CREATE TABLE v (value {data_type}, nothing {data_type})"),
                &format!("INSERT INTO v VALUES ({literal}, NULL)"),
            ],
        )
        .await;
        let result = run(&mut session, "SELECT * FROM v").await?;
        assert_eq!(
            result.rows,
            [[Some(expected.to_owned()), None]],
            "{data_type}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn queries_stop_at_the_limits_and_keep_the_connection() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE digits (d int)",
            "INSERT INTO digits VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)",
        ],
    )
    .await;
    // A gigabyte: reading it to the end would take longer than the test allows.
    let endless = "SELECT a.d, repeat('x', 1000) AS t FROM digits a, digits b, digits c, digits d, digits e, \
                   digits f";
    let cancel = CancellationToken::new();
    let started = Instant::now();
    let result = session.execute(endless, LIMITS, &cancel).await?;
    assert_eq!(result.rows.len(), 100);
    assert_eq!(result.truncation, Some(Truncation::Rows));
    let few_bytes = Limits {
        rows: 1000,
        bytes: 5000,
    };
    let result = session.execute(endless, few_bytes, &cancel).await?;
    assert_eq!(result.truncation, Some(Truncation::Bytes));
    assert!(session.is_open());
    assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );

    let empty = run(
        &mut session,
        "SELECT 1 AS a, 'x' AS b FROM digits WHERE false;",
    )
    .await?;
    let names: Vec<_> = empty
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!((empty.rows.len(), empty.affected), (0, None));
    let shown = run(&mut session, "SHOW TABLES").await?;
    assert_eq!(shown.rows, [[Some("digits".to_owned())]]);
    let plan = run(&mut session, "EXPLAIN SELECT 1").await?;
    assert_eq!(plan.columns[0].name, "id");
    let changed = run(&mut session, "DELETE FROM digits WHERE d < 3").await?;
    assert_eq!(changed.affected, Some(3));
    let error = run(&mut session, "SELECT nothing FROM digits")
        .await
        .unwrap_err();
    assert!(error.message.contains("[42S22]"), "{error}");
    assert_eq!(
        value(&mut session, "SELECT 'a' '\\'' \"b\"")
            .await
            .as_deref(),
        Some("a'b")
    );

    run(
        &mut session,
        "CREATE PROCEDURE two() BEGIN SELECT 1 AS a; SELECT 'x' AS b, 'y' AS c; END",
    )
    .await?;
    let called = run(&mut session, "CALL two()").await?;
    assert_eq!(called.truncation, Some(Truncation::Results));
    assert_eq!(called.columns.len(), 1);
    assert!(called.rows.iter().all(|row| row.len() == 1), "{called:?}");
    assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn a_cut_result_does_not_stop_the_procedure_that_made_it() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE digits (d int)",
            "INSERT INTO digits VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)",
            "CREATE TABLE done (a int)",
            "CREATE PROCEDURE work() BEGIN SELECT a.d, repeat('x', 1000) FROM digits a, digits b, digits c, digits d; \
             INSERT INTO done VALUES (1); SELECT 'second' AS other; END",
        ],
    )
    .await;
    let result = run(&mut session, "CALL work()").await?;
    assert_eq!(result.rows.len(), 100);
    assert_eq!(result.truncation, Some(Truncation::Rows));
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM done")
            .await
            .as_deref(),
        Some("1")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn cancelling_stops_the_statement_on_the_server() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &["CREATE PROCEDURE slow() BEGIN DECLARE i bigint DEFAULT 0; WHILE i < 100000000000 DO SET i = i + 1; END WHILE; END"],
    )
    .await;
    for text in [
        "SELECT SLEEP(60)",
        "CALL slow()",
        "SELECT BENCHMARK(100000000000, SHA2('x', 512))",
        "DO SLEEP(60)",
    ] {
        let cancel = CancellationToken::new();
        let started = Instant::now();
        let (outcome, ()) = tokio::join!(session.execute(text, LIMITS, &cancel), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.cancel();
        });
        match outcome {
            Err(error) => assert_eq!(error.kind, ErrorKind::Cancelled, "{text}: {error}"),
            Ok(result) => panic!("{text}: {result:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{text}");
        assert!(session.is_open(), "{text}");
        assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    }
    let mut other = server.open().await;
    let running = "SELECT count(*) FROM information_schema.processlist WHERE command = 'Query' AND id <> CONNECTION_ID()";
    assert_eq!(value(&mut other, running).await.as_deref(), Some("0"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn manual_transactions() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let mut other = server.open().await;
    const COUNT: &str = "SELECT count(*) FROM t";
    run(&mut session, "CREATE TABLE t (a int PRIMARY KEY)").await?;
    session
        .set_transaction_mode(TransactionMode::Manual)
        .await?;
    run(&mut session, "INSERT INTO t VALUES (1)").await?;
    assert!(session.is_in_transaction());
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("0"));
    let error = run(&mut session, "INSERT INTO t VALUES (1)")
        .await
        .unwrap_err();
    assert!(error.message.contains("[23000]"), "{error}");
    assert!(session.is_in_transaction());
    session.finish_transaction(true).await?;
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("1"));

    run(&mut session, "INSERT INTO t VALUES (2)").await?;
    session.finish_transaction(false).await?;
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("1"));
    run(&mut session, "INSERT INTO t VALUES (3)").await?;
    run(&mut session, "CREATE TABLE committed (a int)").await?;
    assert!(!session.is_in_transaction());
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("2"));

    // A deadlock: the server rolls back the transaction of one of the two.
    run_all(&mut session, &["UPDATE t SET a = 10 WHERE a = 1"]).await;
    run_all(
        &mut other,
        &[
            "BEGIN",
            "UPDATE t SET a = 30 WHERE a = 3",
            "INSERT INTO committed VALUES (1),(2),(3)",
        ],
    )
    .await;
    let (first, second) = tokio::join!(
        run(&mut session, "UPDATE t SET a = 31 WHERE a = 3"),
        async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            run(&mut other, "UPDATE t SET a = 11 WHERE a = 1").await
        }
    );
    let error = first.unwrap_err();
    assert!(error.message.contains("rolled back"), "{error}");
    assert!(!session.is_in_transaction());
    second?;
    run(&mut other, "ROLLBACK").await?;
    assert!(!other.is_in_transaction());

    session.set_transaction_mode(TransactionMode::Auto).await?;
    run(&mut session, "INSERT INTO t VALUES (5)").await?;
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("3"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn edits_values_of_every_type() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE t (id int PRIMARY KEY)",
            "INSERT INTO t VALUES (1), (2)",
        ],
    )
    .await;
    for (index, (data_type, value)) in [
        ("tinyint(1)", "1"),
        ("smallint", "-5"),
        ("bigint unsigned", "18446744073709551615"),
        ("decimal(10,2)", "12.50"),
        ("double", "1.5"),
        ("text", "it's; \\ \"é🙂\" -- ? \n x"),
        ("varchar(5)", "abcde"),
        ("char(4)", "ab"),
        ("blob", "0xCAFE"),
        ("binary(2)", "0x0061"),
        ("varbinary(5)", "0x61"),
        ("date", "2026-12-31"),
        ("datetime(3)", "2026-12-31 23:59:59.123"),
        ("timestamp NULL", "2026-12-31 23:59:59"),
        ("time", "12:30:00"),
        ("year", "2026"),
        ("json", "{\"a\": 1}"),
        ("enum('a','b')", "b"),
        ("set('a','b','c')", "a,c"),
        ("bit(3)", "0x05"),
        ("bit(16)", "0x4141"),
    ]
    .into_iter()
    .enumerate()
    {
        let column = format!("c{index}");
        run(
            &mut session,
            &format!("ALTER TABLE t ADD COLUMN {column} {data_type}"),
        )
        .await?;
        let columns = session.columns("app", "t").await?;
        let key = vec![cell("id", Some("1"))];
        for new in [Some(value), Some(value), None] {
            let edit = DbRowEdit::Update {
                key: key.clone(),
                values: vec![cell(&column, new)],
            };
            if let Err(error) = session.submit("app", "t", &[edit], &columns).await {
                panic!("{data_type}: {error}");
            }
            let rows = page(&mut session, "t", &columns).await?.rows;
            let shown: Vec<_> = rows
                .iter()
                .map(|row| row.last().cloned().flatten())
                .collect();
            assert_eq!(shown, [new.map(str::to_owned), None], "{data_type}");
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn finds_rows_by_keys_of_every_type_and_saves_all_or_nothing() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    for (data_type, literal) in [
        ("decimal(10,2)", "1.10"),
        ("char(4)", "ab"),
        ("varchar(9)", "é"),
        ("datetime(6)", "2026-12-31 23:59:59.123456"),
        ("timestamp", "2026-12-31 23:59:59"),
        ("double", "0.30000000000000004"),
        ("binary(2)", "a"),
        ("varbinary(16)", "text"),
        ("enum('a','b')", "b"),
        ("bit(3)", "\u{5}"),
    ] {
        run_all(
            &mut session,
            &[
                "DROP TABLE IF EXISTS k",
                &format!("CREATE TABLE k (id {data_type} PRIMARY KEY, note text)"),
                &format!("INSERT INTO k VALUES ('{literal}', 'old')"),
            ],
        )
        .await;
        let columns = session.columns("app", "k").await?;
        let shown = page(&mut session, "k", &columns).await?.rows[0][0].clone();
        let key = vec![CellValue {
            column: "id".into(),
            value: shown,
        }];
        let edits = [
            DbRowEdit::Update {
                key: key.clone(),
                values: vec![cell("note", Some("new"))],
            },
            DbRowEdit::Delete { key },
        ];
        match session.submit("app", "k", &edits, &columns).await {
            Ok(changed) => assert_eq!(changed, 2, "{data_type}"),
            Err(error) => panic!("{data_type}: {error}"),
        }
    }

    run(
        &mut session,
        "CREATE TABLE u (id int AUTO_INCREMENT PRIMARY KEY, name varchar(3) DEFAULT 'x' UNIQUE)",
    )
    .await?;
    let columns = session.columns("app", "u").await?;
    let insert = |value: &str| DbRowEdit::Insert {
        values: vec![cell("name", Some(value))],
    };
    let empty = DbRowEdit::Insert { values: Vec::new() };
    assert_eq!(
        session
            .submit("app", "u", &[empty, insert("a")], &columns)
            .await?,
        2
    );
    for (bad, expected) in [("a", "[23000]"), ("abcd", "[22001]")] {
        let edits = [insert("b"), insert(bad)];
        let error = session
            .submit("app", "u", &edits, &columns)
            .await
            .unwrap_err();
        assert!(error.message.contains(expected), "{error}");
        assert_eq!(
            value(&mut session, "SELECT count(*) FROM u")
                .await
                .as_deref(),
            Some("2")
        );
    }
    let gone = DbRowEdit::Delete {
        key: vec![cell("id", Some("99"))],
    };
    let error = session
        .submit("app", "u", &[insert("b"), gone], &columns)
        .await
        .unwrap_err();
    assert!(error.message.contains("0 rows"), "{error}");
    let request = TablePageRequest {
        table: "u".into(),
        filter: Some("where name like '%'".into()),
        sort: vec![SortKey {
            column: "name".into(),
            descending: true,
        }],
        offset: 1,
        limits: Limits { rows: 1, ..LIMITS },
    };
    let result = session
        .table_page("app", &request, &columns, &CancellationToken::new())
        .await?;
    assert_eq!(result.rows, [[Some("2".to_owned()), Some("a".to_owned())]]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn a_read_only_source_changes_nothing() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE t (a int)",
            "INSERT INTO t VALUES (1)",
            "CREATE FUNCTION sneak() RETURNS int MODIFIES SQL DATA DETERMINISTIC BEGIN INSERT INTO t VALUES (2); RETURN 1; END",
        ],
    )
    .await;
    let mut reader = open(&DataSource {
        read_only: true,
        ..server.source()
    })
    .await?;
    assert_eq!(
        value(&mut reader, "SELECT count(*) FROM t")
            .await
            .as_deref(),
        Some("1")
    );
    let file = server.folder.path().join("written");
    for text in [
        "INSERT INTO t VALUES (3)",
        "DROP TABLE t",
        "SELECT sneak()",
        "EXPLAIN ANALYZE DELETE FROM t",
        "SET SESSION TRANSACTION READ WRITE",
        "START TRANSACTION READ WRITE",
        "SELECT 1 /*!50000 INTO @a */",
        "/*!50000 DELETE FROM t */",
        "SELECT 1; DELETE FROM t",
        &format!("SELECT 1 INTO OUTFILE '{}'", file.display()),
        "CALL missing()",
        "LOCK TABLES t WRITE",
    ] {
        assert!(run(&mut reader, text).await.is_err(), "{text}");
        assert!(reader.is_open(), "{text}");
    }
    assert!(!file.exists());
    let edit = DbRowEdit::Insert { values: Vec::new() };
    assert!(reader.submit("app", "t", &[edit], &[]).await.is_err());
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM t")
            .await
            .as_deref(),
        Some("1")
    );
    assert_eq!(reader.tables("app").await?.len(), 1);
    assert_eq!(reader.columns("app", "t").await?.len(), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn renames_empties_and_drops_objects() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE `My ``Table` (id int PRIMARY KEY, a int, KEY `An Index` (a))",
            "INSERT INTO `My ``Table` VALUES (1, 1)",
            "CREATE VIEW seen AS SELECT 1 AS a",
            "CREATE FUNCTION f(a int) RETURNS int DETERMINISTIC RETURN 1",
            "CREATE PROCEDURE p(INOUT a int) SET a = 1",
            "CREATE TRIGGER touched AFTER UPDATE ON `My ``Table` FOR EACH ROW SET @a = 1",
        ],
    )
    .await;
    let driver = DbDriver::Mysql;
    let table = |name: &str, kind| DbObject::Table {
        name: name.into(),
        kind,
    };
    let owner = "New Name";
    // MySQL renames no table with triggers into another database, but it does within one.
    for (object, to) in [
        (table("My `Table", DbTableKind::Table), owner),
        (table("seen", DbTableKind::View), "seen 2"),
    ] {
        let statement = sql::rename_statement(driver, "app", &object, to).unwrap();
        run(&mut session, &statement).await?;
    }
    run(&mut session, &sql::truncate_statement(driver, "app", owner)).await?;
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM `New Name`")
            .await
            .as_deref(),
        Some("0")
    );
    let mut objects = vec![
        DbObject::Trigger {
            table: owner.into(),
            name: "touched".into(),
        },
        DbObject::Index {
            table: owner.into(),
            name: "An Index".into(),
        },
        table(owner, DbTableKind::Table),
        table("seen 2", DbTableKind::View),
    ];
    let found = session.schema_objects("app").await?;
    objects.extend(found.routines.into_iter().map(|routine| DbObject::Other {
        name: routine.name,
        kind: routine.kind,
        arguments: routine.arguments,
    }));
    assert_eq!(objects.len(), 6);
    for object in &objects {
        let statement = sql::drop_statement(driver, "app", object);
        if let Err(error) = run(&mut session, &statement).await {
            panic!("{statement}: {error}");
        }
    }
    assert!(session.tables("app").await?.is_empty());
    assert!(session.schema_objects("app").await?.routines.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn applies_the_settings_of_the_source() -> Result<()> {
    let server = Server::start().await;
    let property = |name: &str, value: &str| DbProperty {
        name: name.into(),
        value: value.into(),
    };
    let mut session = open(&DataSource {
        time_zone: "+05:30".into(),
        properties: vec![
            property("max_execution_time", "300"),
            property("sql_mode", "ANSI_QUOTES,PIPES_AS_CONCAT"),
        ],
        startup_script: "CREATE TABLE IF NOT EXISTS t (a int); SET @x = 'a;b'".into(),
        ..server.source()
    })
    .await?;
    for (query, expected) in [
        ("SELECT @@time_zone", "+05:30"),
        ("SELECT @x || 'c'", "a;bc"),
        ("SELECT count(*) FROM \"t\"", "0"),
        ("SELECT FROM_UNIXTIME(0)", "1970-01-01 05:30:00"),
    ] {
        assert_eq!(
            value(&mut session, query).await.as_deref(),
            Some(expected),
            "{query}"
        );
    }
    let slow = "SELECT count(*) FROM information_schema.columns a, information_schema.columns b, \
                information_schema.columns c";
    let error = run(&mut session, slow).await.unwrap_err();
    assert!(
        error.message.contains("maximum statement execution time"),
        "{error}"
    );
    run(&mut session, "CREATE DATABASE other").await?;
    session.use_schema("other").await?;
    assert_eq!(session.current_schema().await?.as_deref(), Some("other"));

    // A backslash is an ordinary character in this mode, so values keep it.
    let mut session = open(&DataSource {
        properties: vec![property("sql_mode", "NO_BACKSLASH_ESCAPES")],
        ..server.source()
    })
    .await?;
    run(&mut session, "CREATE TABLE plain (a varchar(9))").await?;
    let columns = session.columns("app", "plain").await?;
    assert_eq!(columns.len(), 1);
    let edit = DbRowEdit::Insert {
        values: vec![cell("a", Some("x\\y"))],
    };
    session.submit("app", "plain", &[edit], &columns).await?;
    assert_eq!(
        value(&mut session, "SELECT * FROM plain").await.as_deref(),
        Some("x\\y")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs MySQL"]
async fn a_lost_server_closes_the_session() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let mut victim = server.open().await;
    let identifier = value(&mut victim, "SELECT CONNECTION_ID()").await.unwrap();
    run(&mut session, &format!("KILL {identifier}")).await?;
    let error = run(&mut victim, "SELECT 1").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Connection, "{error}");
    assert!(!victim.is_open());
    drop(server);
    let error = run(&mut session, "SELECT 1").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Connection, "{error}");
    assert!(!session.is_open());
    Ok(())
}
