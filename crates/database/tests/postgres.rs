//! The engine against real PostgreSQL servers. Each test starts an empty server of its own in a
//! temporary folder and stops it at the end, so no other database can be reached by mistake.
//!
//! `ONEIDE_POSTGRES_BIN=<folder with initdb and postgres> cargo test -p database --test postgres -- --ignored`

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

fn program(name: &str) -> PathBuf {
    let folder = std::env::var_os("ONEIDE_POSTGRES_BIN")
        .expect("ONEIDE_POSTGRES_BIN names the folder with the PostgreSQL programs");
    Path::new(&folder).join(name)
}

fn check(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Server {
    async fn start() -> Self {
        Self::start_with(false).await
    }

    async fn start_with(has_tls: bool) -> Self {
        let folder = tempfile::Builder::new()
            .prefix("pg")
            .tempdir_in("/tmp")
            .unwrap();
        let data = folder.path().join("data");
        let password_file = folder.path().join("password");
        std::fs::write(&password_file, PASSWORD).unwrap();
        check(
            Command::new(program("initdb"))
                .args(["-U", "tester", "-A", "scram-sha-256", "-E", "UTF8"])
                .args(["--locale=C", "--no-sync", "--pwfile"])
                .arg(&password_file)
                .arg("-D")
                .arg(&data),
        );
        if has_tls {
            make_certificates(&data);
        }
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut command = Command::new(program("postgres"));
        command
            .arg("-D")
            .arg(&data)
            .arg("-k")
            .arg(folder.path())
            .args(["-h", "127.0.0.1", "-p", &port.to_string()])
            .args(["-c", "fsync=off", "-c", "max_connections=20"])
            .args(["-c", "shared_buffers=16MB"]);
        if has_tls {
            command.args(["-c", "ssl=on"]);
        }
        let log = std::fs::File::create(folder.path().join("log")).unwrap();
        let process = command
            .stdout(Stdio::null())
            .stderr(log)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let server = Self {
            folder,
            process,
            port,
        };
        let started = Instant::now();
        loop {
            match Session::open(&server.source(), Some(PASSWORD), None).await {
                Ok(session) => {
                    session.close().await;
                    return server;
                }
                Err(error) => assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "{error}: {}",
                    std::fs::read_to_string(server.folder.path().join("log")).unwrap()
                ),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn source(&self) -> DataSource {
        DataSource {
            id: "s1".into(),
            name: "app".into(),
            driver: DbDriver::Postgres,
            host: "127.0.0.1".into(),
            port: Some(self.port),
            database: "postgres".into(),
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
        // Killed at once, it would leave a shared memory segment behind, of which macOS has 32.
        check(Command::new("kill").args(["-INT", &self.process.id().to_string()]));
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

/// A certificate authority, and a certificate of it for `localhost` only.
fn make_certificates(data: &Path) {
    let openssl = |arguments: &[&str]| {
        check(
            Command::new("openssl")
                .current_dir(data)
                .args(arguments)
                .stdin(Stdio::null()),
        )
    };
    std::fs::write(
        data.join("extensions"),
        "subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\n",
    )
    .unwrap();
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "2",
        "-subj",
        "/CN=test ca",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
        "-addext",
        "keyUsage=critical,keyCertSign",
    ]);
    openssl(&[
        "req",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=localhost",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
    ]);
    openssl(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.crt",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "2",
        "-extfile",
        "extensions",
        "-out",
        "server.crt",
    ]);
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
        .table_page("public", &request, columns, &CancellationToken::new())
        .await
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn connects_and_tells_what_went_wrong() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let info = session.server_info().await?;
    assert!(info.version.starts_with("PostgreSQL "), "{info:?}");
    assert_eq!(info.is_encrypted, Some(false));
    assert_eq!(session.current_schema().await?.as_deref(), Some("public"));
    session.close().await;

    let refused = Session::open(&server.source(), Some("wrong"), None).await;
    let error = refused.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Authentication, "{error}");
    assert!(!error.message.contains("wrong"));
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

    let verified = DataSource {
        ssl: DbSslMode::VerifyFull,
        ..server.source()
    };
    assert!(open(&verified).await.is_err(), "the server has no TLS");
    let preferred = DataSource {
        ssl: DbSslMode::Prefer,
        ..server.source()
    };
    open(&preferred).await?.close().await;

    let socket = DataSource {
        host: server.folder.path().to_string_lossy().into_owned(),
        ..server.source()
    };
    let mut session = open(&socket).await?;
    assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn checks_certificates_as_the_mode_says() -> Result<()> {
    let server = Server::start_with(true).await;
    let authority = server.folder.path().join("data/ca.crt");
    let source = |host: &str, ssl, has_authority: bool| DataSource {
        host: host.into(),
        ssl,
        ssl_ca_file: if has_authority {
            authority.to_string_lossy().into_owned()
        } else {
            String::new()
        },
        ..server.source()
    };
    let mut session = open(&source("127.0.0.1", DbSslMode::Require, false)).await?;
    assert_eq!(session.server_info().await?.is_encrypted, Some(true));
    open(&source("localhost", DbSslMode::VerifyFull, true)).await?;
    open(&source("localhost", DbSslMode::VerifyCa, true)).await?;
    let other_host = open(&source("127.0.0.1", DbSslMode::VerifyCa, true)).await;
    let error = other_host.err().unwrap();
    assert!(
        error.message.contains("host that the certificate names"),
        "{error}"
    );
    for (host, ssl, has_authority) in [
        ("127.0.0.1", DbSslMode::VerifyFull, true),
        ("localhost", DbSslMode::VerifyFull, false),
        ("localhost", DbSslMode::VerifyCa, false),
    ] {
        let refused = open(&source(host, ssl, has_authority)).await;
        assert!(refused.is_err(), "{host} {ssl:?} {has_authority}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn introspects_every_kind_of_object() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE SCHEMA \"Sales \"\"EU\"\"\"",
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE TABLE users (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name varchar(20) NOT NULL UNIQUE, \
             tags text[], feeling mood DEFAULT 'ok', price numeric(10, 2))",
            "COMMENT ON TABLE users IS 'people'",
            "COMMENT ON COLUMN users.name IS 'full name'",
            "CREATE INDEX users_lower ON users (lower(name), price)",
            "CREATE INDEX users_price ON users (price) INCLUDE (feeling)",
            "CREATE TABLE \"Sales \"\"EU\"\"\".\"Order's\" (a int, b int, \"user\" int REFERENCES users, PRIMARY KEY (b, a))",
            "CREATE TABLE lines (x int, y int, FOREIGN KEY (y, x) REFERENCES \"Sales \"\"EU\"\"\".\"Order's\" (b, a))",
            "CREATE TABLE codes (code text, label text, PRIMARY KEY (code) INCLUDE (label))",
            "CREATE VIEW names AS SELECT name FROM users",
            "CREATE MATERIALIZED VIEW moods AS SELECT feeling, count(*) AS total FROM users GROUP BY 1",
            "CREATE TABLE events (at date NOT NULL, note text) PARTITION BY RANGE (at)",
            "CREATE TABLE events_2026 PARTITION OF events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
            "CREATE FUNCTION add(a int, b int DEFAULT 1) RETURNS int LANGUAGE sql AS 'SELECT a + b'",
            "CREATE FUNCTION add(a text) RETURNS text LANGUAGE sql AS 'SELECT a'",
            "CREATE PROCEDURE tidy() LANGUAGE sql AS 'DELETE FROM lines'",
            "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.name := NEW.name; RETURN NEW; END $$",
            "CREATE TRIGGER touched BEFORE INSERT OR UPDATE ON users FOR EACH ROW EXECUTE FUNCTION touch()",
            "CREATE SEQUENCE numbers AS smallint START 5",
        ],
    )
    .await;

    assert_eq!(session.schemas(false).await?, ["Sales \"EU\"", "public"]);
    assert!(session.schemas(true).await?.contains(&"pg_catalog".into()));
    let tables = session.tables("public").await?;
    let kinds: Vec<_> = tables
        .iter()
        .map(|table| (table.name.as_str(), table.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("codes", DbTableKind::Table),
            ("events", DbTableKind::Table),
            ("events_2026", DbTableKind::Table),
            ("lines", DbTableKind::Table),
            ("moods", DbTableKind::MaterializedView),
            ("names", DbTableKind::View),
            ("users", DbTableKind::Table),
        ]
    );
    assert_eq!(tables[6].comment.as_deref(), Some("people"));

    let users = session.table_details("public", "users").await?;
    let columns: Vec<_> = users
        .columns
        .iter()
        .map(|column| {
            (
                column.name.as_str(),
                column.data_type.as_str(),
                column.nullable,
                column.primary_key,
            )
        })
        .collect();
    assert_eq!(
        columns,
        [
            ("id", "integer", false, true),
            ("name", "character varying(20)", false, false),
            ("tags", "text[]", true, false),
            ("feeling", "mood", true, false),
            ("price", "numeric(10,2)", true, false),
        ]
    );
    assert_eq!(users.columns[1].comment.as_deref(), Some("full name"));
    assert_eq!(users.columns[3].default.as_deref(), Some("'ok'::mood"));
    let indexes: Vec<_> = users
        .indexes
        .iter()
        .map(|index| {
            (
                index.name.as_str(),
                index.columns.join("|"),
                index.unique,
                index.key,
            )
        })
        .collect();
    assert_eq!(
        indexes,
        [
            ("users_lower", "lower(name::text)|price".into(), false, None),
            (
                "users_name_key",
                "name".into(),
                true,
                Some(DbKeyKind::Unique)
            ),
            ("users_pkey", "id".into(), true, Some(DbKeyKind::Primary)),
            ("users_price", "price|feeling".into(), false, None),
        ]
    );
    assert_eq!(users.triggers.len(), 1);
    assert_eq!(users.triggers[0].timing, "before");
    assert_eq!(users.triggers[0].events, "insert or update");

    let keys = session.table_details("public", "lines").await?.foreign_keys;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].columns, ["y", "x"]);
    assert_eq!(keys[0].ref_schema, "Sales \"EU\"");
    assert_eq!(keys[0].ref_table, "Order's");
    assert_eq!(keys[0].ref_columns, ["b", "a"]);
    let orders = session.columns("Sales \"EU\"", "Order's").await?;
    assert_eq!(
        orders
            .iter()
            .map(|column| column.primary_key)
            .collect::<Vec<_>>(),
        [true, true, false]
    );
    let codes = session.columns("public", "codes").await?;
    assert!(codes[0].primary_key && !codes[1].primary_key);
    for (table, expected) in [("names", vec!["name"]), ("moods", vec!["feeling", "total"])] {
        let columns = session.columns("public", table).await?;
        let names: Vec<_> = columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(names, expected, "{table}");
    }

    let objects = session.schema_objects("public").await?;
    let routines: Vec<_> = objects
        .routines
        .iter()
        .map(|routine| {
            (
                routine.name.as_str(),
                routine.kind,
                routine.arguments.as_str(),
            )
        })
        .collect();
    assert_eq!(
        routines,
        [
            ("add", DbObjectKind::Function, "a integer, b integer"),
            ("add", DbObjectKind::Function, "a text"),
            ("tidy", DbObjectKind::Procedure, ""),
            ("touch", DbObjectKind::Function, ""),
        ]
    );
    let sequences: Vec<_> = objects
        .sequences
        .iter()
        .map(|sequence| (sequence.name.as_str(), sequence.data_type.as_str()))
        .collect();
    assert!(
        sequences.contains(&("numbers", "smallint")),
        "{sequences:?}"
    );
    for (kind, name) in [
        (DbObjectKind::Function, "add"),
        (DbObjectKind::Procedure, "tidy"),
        (DbObjectKind::Trigger, "touched"),
        (DbObjectKind::Sequence, "numbers"),
    ] {
        let definition = session.object_ddl("public", kind, name).await?;
        assert!(definition.to_lowercase().contains("create"), "{definition}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn ddl_creates_the_same_tables_again() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE TABLE users (id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name varchar(20) NOT NULL UNIQUE, \
             tags text[] DEFAULT '{}', feeling mood DEFAULT 'ok', price numeric(10, 2) CHECK (price > 0), \
             twice numeric GENERATED ALWAYS AS (price * 2) STORED)",
            "COMMENT ON TABLE users IS 'it''s people'",
            "COMMENT ON COLUMN users.name IS 'full; name'",
            "CREATE INDEX users_lower ON users (lower(name)) WHERE price > 5",
            "CREATE TABLE \"Odd Name\" (\"select\" int REFERENCES users ON DELETE CASCADE, b char(3), PRIMARY KEY (\"select\", b))",
            "CREATE TABLE events (at date NOT NULL, note text) PARTITION BY RANGE (at)",
            "CREATE TABLE events_2026 PARTITION OF events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
            "CREATE VIEW names AS SELECT name, price FROM users WHERE price > 1",
        ],
    )
    .await;
    const TABLES: [&str; 5] = ["users", "Odd Name", "events", "events_2026", "names"];
    let mut script = String::new();
    let mut before = Vec::new();
    for table in TABLES {
        let definition = session.table_ddl("public", table).await?;
        script.push_str(&definition);
        before.push((definition, session.table_details("public", table).await?));
    }
    run(&mut session, "CREATE DATABASE again").await?;
    let mut again = open(&DataSource {
        database: "again".into(),
        ..server.source()
    })
    .await?;
    run(&mut again, "CREATE TYPE mood AS ENUM ('sad', 'ok')").await?;
    for statement in database::split::split(&script, DbDriver::Postgres) {
        if let Err(error) = run(&mut again, &statement.text).await {
            panic!("{}: {error}", statement.text);
        }
    }
    for (table, before) in TABLES.into_iter().zip(before) {
        let after = (
            again.table_ddl("public", table).await?,
            again.table_details("public", table).await?,
        );
        assert_eq!(after, before);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn shows_values_of_every_type_as_the_server_writes_them() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE TYPE pair AS (a int, b text)",
            "CREATE DOMAIN positive AS int CHECK (VALUE > 0)",
        ],
    )
    .await;
    for (expression, expected) in [
        ("true", "t"),
        ("9223372036854775807::bigint", "9223372036854775807"),
        ("0.1::float8 + 0.2::float8", "0.30000000000000004"),
        ("'NaN'::float4", "NaN"),
        (
            "12345678901234567890.123456789::numeric",
            "12345678901234567890.123456789",
        ),
        ("'ab'::char(4)", "ab  "),
        ("'héllo 世界 🙂'::text", "héllo 世界 🙂"),
        ("''::text", ""),
        ("'\\xCAFE'::bytea", "\\xcafe"),
        ("'2026-12-31'::date", "2026-12-31"),
        (
            "'2026-12-31 23:59:59.123456'::timestamp",
            "2026-12-31 23:59:59.123456",
        ),
        ("'infinity'::timestamptz", "infinity"),
        (
            "'1 year 2 days 03:04:05'::interval",
            "1 year 2 days 03:04:05",
        ),
        ("'{\"a\": [1, null]}'::json", "{\"a\": [1, null]}"),
        ("'{\"b\":1,\"a\":2}'::jsonb", "{\"a\": 2, \"b\": 1}"),
        ("ARRAY['a,b', NULL, 'c']", "{\"a,b\",NULL,c}"),
        ("ARRAY[ARRAY[1,2],ARRAY[3,4]]", "{{1,2},{3,4}}"),
        ("'ok'::mood", "ok"),
        ("ROW(1, 'x y')::pair", "(1,\"x y\")"),
        ("5::positive", "5"),
        ("int4range(1, 5)", "[1,5)"),
        ("'10.0.0.0/8'::cidr", "10.0.0.0/8"),
        (
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
        ),
        ("B'101'", "101"),
        ("point(1.5, 2)", "(1.5,2)"),
        ("'a & b'::tsquery", "'a' & 'b'"),
        ("'pg_class'::regclass", "pg_class"),
    ] {
        let result = run(&mut session, &format!("SELECT {expression} AS value, NULL")).await?;
        assert_eq!(
            result.rows,
            [[Some(expected.to_owned()), None]],
            "{expression}"
        );
        assert_eq!(result.columns[0].name, "value");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn queries_stop_at_the_limits_and_keep_the_connection() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let cancel = CancellationToken::new();
    let endless = "SELECT i, repeat('x', 1000) AS t FROM (SELECT generate_series(1, 2000000000) AS i) AS n -- end";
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

    let empty = run(&mut session, "SELECT 1 AS a, 'x' AS b WHERE false;").await?;
    let names: Vec<_> = empty
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!((empty.rows.len(), empty.affected), (0, None));
    let shown = run(&mut session, "SHOW server_encoding").await?;
    assert_eq!(shown.rows, [[Some("UTF8".to_owned())]]);
    let twice = run(&mut session, "SELECT 1 AS a, 2 AS a").await?;
    assert_eq!(twice.rows, [[Some("1".to_owned()), Some("2".to_owned())]]);
    let plan = run(&mut session, "EXPLAIN SELECT 1").await?;
    assert_eq!(plan.columns[0].name, "QUERY PLAN");

    run(&mut session, "CREATE TABLE t (a int)").await?;
    let inserted = run(&mut session, "INSERT INTO t SELECT generate_series(1, 7)").await?;
    assert_eq!(inserted.affected, Some(7));
    let returned = run(&mut session, "DELETE FROM t WHERE a < 3 RETURNING a").await?;
    assert_eq!(returned.rows.len(), 2);
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM t")
            .await
            .as_deref(),
        Some("5")
    );

    let error = run(&mut session, "SELECT nothing FROM t")
        .await
        .unwrap_err();
    assert!(error.message.contains("[42703]"), "{error}");
    assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    let body = "DO $$ BEGIN PERFORM 1; PERFORM 2; END $$;";
    run(&mut session, body).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn a_cut_result_does_not_undo_the_change_that_made_it() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run(&mut session, "CREATE TABLE t (a int, b text)").await?;
    let insert =
        "INSERT INTO t SELECT i, repeat('x', 1000) FROM generate_series(1, 50000) AS i RETURNING *";
    let result = run(&mut session, insert).await?;
    assert_eq!(result.rows.len(), 100);
    assert_eq!(result.truncation, Some(Truncation::Rows));
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM t")
            .await
            .as_deref(),
        Some("50000")
    );
    session
        .set_transaction_mode(TransactionMode::Manual)
        .await?;
    run(&mut session, "DELETE FROM t WHERE a <= 40000 RETURNING *").await?;
    session.finish_transaction(true).await?;
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM t")
            .await
            .as_deref(),
        Some("10000")
    );
    session.finish_transaction(false).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn cancelling_stops_the_statement_on_the_server() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run(&mut session, "CREATE TABLE t (a int)").await?;
    for text in [
        "SELECT pg_sleep(60)",
        "CALL slow()",
        "SELECT count(*) FROM generate_series(1, 100000000000)",
    ] {
        if text.starts_with("CALL") {
            let procedure = "CREATE PROCEDURE slow() LANGUAGE sql AS 'SELECT pg_sleep(60)'";
            run(&mut session, procedure).await?;
        }
        let cancel = CancellationToken::new();
        let started = Instant::now();
        let (outcome, ()) = tokio::join!(session.execute(text, LIMITS, &cancel), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.cancel();
        });
        assert_eq!(outcome.unwrap_err().kind, ErrorKind::Cancelled, "{text}");
        assert!(started.elapsed() < Duration::from_secs(5), "{text}");
        assert!(session.is_open(), "{text}");
        assert_eq!(value(&mut session, "SELECT 1").await.as_deref(), Some("1"));
    }
    let mut other = server.open().await;
    let running =
        "SELECT count(*) FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid()";
    assert_eq!(value(&mut other, running).await.as_deref(), Some("0"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn manual_transactions() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let mut other = server.open().await;
    const COUNT: &str = "SELECT count(*) FROM t";
    run(&mut session, "CREATE TABLE t (a int)").await?;
    session
        .set_transaction_mode(TransactionMode::Manual)
        .await?;
    run(&mut session, "INSERT INTO t VALUES (1)").await?;
    assert!(session.is_in_transaction());
    assert_eq!(value(&mut session, COUNT).await.as_deref(), Some("1"));
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("0"));
    let cut = Limits { rows: 3, ..LIMITS };
    let many = "SELECT generate_series(1, 1000000)";
    session
        .execute(many, cut, &CancellationToken::new())
        .await?;
    assert_eq!(value(&mut session, COUNT).await.as_deref(), Some("1"));
    session.finish_transaction(true).await?;
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("1"));

    run(&mut session, "INSERT INTO t VALUES (2)").await?;
    let error = run(&mut session, "SELECT 1 / 0").await.unwrap_err();
    assert!(error.message.contains("division by zero"), "{error}");
    assert!(session.is_in_transaction());
    let error = run(&mut session, COUNT).await.unwrap_err();
    assert!(error.message.contains("[25P02]"), "{error}");
    session.finish_transaction(false).await?;
    assert_eq!(value(&mut session, COUNT).await.as_deref(), Some("1"));
    session.finish_transaction(false).await?;

    // COMMIT of a failed transaction rolls back, and the server only says so in its answer.
    run(&mut session, "INSERT INTO t VALUES (3)").await?;
    assert!(run(&mut session, "SELECT 1 / 0").await.is_err());
    let committed = session.finish_transaction(true).await;
    assert!(!session.is_in_transaction());
    assert_eq!(value(&mut other, COUNT).await.as_deref(), Some("1"));
    assert!(committed.is_err(), "nothing was committed");

    session.set_transaction_mode(TransactionMode::Auto).await?;
    run_all(&mut session, &["BEGIN", "INSERT INTO t VALUES (4)"]).await;
    assert!(run(&mut session, "SELECT 1 / 0").await.is_err());
    let error = run(&mut session, "COMMIT").await.unwrap_err();
    assert!(error.message.contains("rolled back"), "{error}");
    assert!(!session.is_in_transaction());
    run_all(&mut session, &["BEGIN", "SAVEPOINT a"]).await;
    run(&mut session, "INSERT INTO t VALUES (5)").await?;
    assert!(run(&mut session, "SELECT 1 / 0").await.is_err());
    run_all(&mut session, &["ROLLBACK TO a", "COMMIT"]).await;
    run_all(&mut session, &["BEGIN", "INSERT INTO t VALUES (4)"]).await;
    assert!(session.is_in_transaction());
    run(&mut session, "ROLLBACK").await?;
    assert!(!session.is_in_transaction());
    assert_eq!(value(&mut session, COUNT).await.as_deref(), Some("1"));
    session.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn edits_values_of_every_type() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE SCHEMA other",
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE TYPE other.\"Odd Type\" AS ENUM ('one', 'two')",
            "CREATE DOMAIN positive AS int CHECK (VALUE > 0)",
            "CREATE TABLE t (id int PRIMARY KEY)",
            "INSERT INTO t VALUES (1), (2)",
        ],
    )
    .await;
    for (index, (data_type, value)) in [
        ("smallint", "-5"),
        ("bigint", "9223372036854775807"),
        ("numeric(10,2)", "12.50"),
        ("double precision", "1.5"),
        ("boolean", "t"),
        ("text", "it's; \\ \"é🙂\" -- $1"),
        ("varchar(5)", "abcde"),
        ("char(4)", "ab  "),
        ("bytea", "\\xcafe"),
        ("date", "2026-12-31"),
        ("timestamp(3)", "2026-12-31 23:59:59.123"),
        ("timestamptz", "2026-12-31 23:59:59+00"),
        ("interval", "1 day 02:03:04"),
        ("json", "{\"a\": 1}"),
        ("jsonb", "{\"a\": 1}"),
        ("uuid", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
        ("inet", "10.0.0.1"),
        ("int[]", "{1,NULL,3}"),
        ("text[]", "{\"a,b\",c}"),
        ("varchar(3)[]", "{abc}"),
        ("mood", "sad"),
        ("mood[]", "{sad,ok}"),
        ("other.\"Odd Type\"", "two"),
        ("positive", "5"),
        ("int4range", "[1,5)"),
        ("bit(3)", "101"),
        ("bit varying(5)", "10"),
        ("money", "$1.50"),
        ("xml", "<a/>"),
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
        let columns = session.columns("public", "t").await?;
        let key = vec![cell("id", Some("1"))];
        let edit = DbRowEdit::Update {
            key: key.clone(),
            values: vec![cell(&column, Some(value))],
        };
        if let Err(error) = session.submit("public", "t", &[edit], &columns).await {
            panic!("{data_type}: {error}");
        }
        let query = format!("SELECT {column} FROM t ORDER BY id");
        let rows = run(&mut session, &query).await?.rows;
        assert_eq!(rows, [[Some(value.to_owned())], [None]], "{data_type}");
        let clear = DbRowEdit::Update {
            key,
            values: vec![cell(&column, None)],
        };
        session.submit("public", "t", &[clear], &columns).await?;
        assert_eq!(run(&mut session, &query).await?.rows, [[None], [None]]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn finds_rows_by_keys_of_every_type_and_saves_all_or_nothing() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run(&mut session, "CREATE TYPE mood AS ENUM ('sad', 'ok')").await?;
    for (data_type, literal) in [
        ("numeric", "1.10"),
        ("char(4)", "ab"),
        ("timestamptz", "2026-12-31 23:59:59.123456+00"),
        ("float8", "0.30000000000000004"),
        ("bytea", "\\xcafe"),
        ("mood", "ok"),
        ("int[]", "{1,2}"),
        ("uuid", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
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
        let columns = session.columns("public", "k").await?;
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
        match session.submit("public", "k", &edits, &columns).await {
            Ok(changed) => assert_eq!(changed, 2, "{data_type}"),
            Err(error) => panic!("{data_type}: {error}"),
        }
    }

    run_all(
        &mut session,
        &[
            "CREATE TABLE u (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name varchar(3) DEFAULT 'x' UNIQUE)",
        ],
    )
    .await;
    let columns = session.columns("public", "u").await?;
    let insert = |value: &str| DbRowEdit::Insert {
        values: vec![cell("name", Some(value))],
    };
    let empty = DbRowEdit::Insert { values: Vec::new() };
    assert_eq!(
        session
            .submit("public", "u", &[empty, insert("a")], &columns)
            .await?,
        2
    );
    for (bad, expected) in [("a", "[23505]"), ("abcd", "[22001]")] {
        let edits = [insert("b"), insert(bad)];
        let error = session
            .submit("public", "u", &edits, &columns)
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
        .submit("public", "u", &[insert("b"), gone], &columns)
        .await
        .unwrap_err();
    assert!(error.message.contains("0 rows"), "{error}");
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM u")
            .await
            .as_deref(),
        Some("2")
    );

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
        .table_page("public", &request, &columns, &CancellationToken::new())
        .await?;
    assert_eq!(result.rows, [[Some("2".to_owned()), Some("a".to_owned())]]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn a_read_only_source_changes_nothing() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE t (a int)",
            "INSERT INTO t VALUES (1)",
            "CREATE FUNCTION sneak() RETURNS int LANGUAGE sql AS 'INSERT INTO t VALUES (2) RETURNING a'",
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
    for text in [
        "INSERT INTO t VALUES (3)",
        "WITH gone AS (DELETE FROM t RETURNING a) SELECT * FROM gone",
        "SELECT * INTO copy FROM t",
        "DROP TABLE t",
        "SELECT sneak()",
        "EXPLAIN ANALYZE DELETE FROM t",
        "SET transaction_read_only = off",
        "BEGIN READ WRITE",
        "SELECT set_config('transaction_read_only', 'off', false), sneak()",
        "SELECT nextval('missing')",
        "DO $$ BEGIN DELETE FROM t; END $$",
        "CALL missing()",
        "COPY t TO PROGRAM 'cat'",
    ] {
        assert!(run(&mut reader, text).await.is_err(), "{text}");
        assert!(reader.is_open(), "{text}");
    }
    let edit = DbRowEdit::Insert { values: Vec::new() };
    assert!(reader.submit("public", "t", &[edit], &[]).await.is_err());
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM t")
            .await
            .as_deref(),
        Some("1")
    );
    assert_eq!(session.tables("public").await?.len(), 1);
    assert_eq!(reader.tables("public").await?.len(), 1);
    assert_eq!(reader.columns("public", "t").await?.len(), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn renames_empties_and_drops_objects() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE TABLE \"My \"\"Table\" (id int PRIMARY KEY, a int)",
            "CREATE INDEX \"An Index\" ON \"My \"\"Table\" (a)",
            "INSERT INTO \"My \"\"Table\" VALUES (1, 1)",
            "CREATE VIEW seen AS SELECT 1 AS a",
            "CREATE MATERIALIZED VIEW kept AS SELECT 1 AS a",
            "CREATE FUNCTION f(a int, b text DEFAULT 'x') RETURNS int LANGUAGE sql AS 'SELECT 1'",
            "CREATE FUNCTION f(VARIADIC a int[]) RETURNS int LANGUAGE sql AS 'SELECT 1'",
            "CREATE PROCEDURE p(INOUT a int) LANGUAGE sql AS 'SELECT 1'",
            "CREATE SEQUENCE s",
            "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
            "CREATE TRIGGER touched AFTER UPDATE ON \"My \"\"Table\" EXECUTE FUNCTION touch()",
        ],
    )
    .await;
    let driver = DbDriver::Postgres;
    let table = |name: &str, kind| DbObject::Table {
        name: name.into(),
        kind,
    };
    let owner = "New Name";
    for (object, to) in [
        (table("My \"Table", DbTableKind::Table), owner),
        (table("seen", DbTableKind::View), "seen 2"),
        (table("kept", DbTableKind::MaterializedView), "kept 2"),
    ] {
        let statement = sql::rename_statement(driver, "public", &object, to).unwrap();
        run(&mut session, &statement).await?;
    }
    run(
        &mut session,
        &sql::truncate_statement(driver, "public", owner),
    )
    .await?;
    assert_eq!(
        value(&mut session, "SELECT count(*) FROM \"New Name\"")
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
        table("kept 2", DbTableKind::MaterializedView),
    ];
    let found = session.schema_objects("public").await?;
    objects.extend(found.routines.into_iter().map(|routine| DbObject::Other {
        name: routine.name,
        kind: routine.kind,
        arguments: routine.arguments,
    }));
    objects.extend(found.sequences.into_iter().map(|sequence| DbObject::Other {
        name: sequence.name,
        kind: DbObjectKind::Sequence,
        arguments: String::new(),
    }));
    assert_eq!(objects.len(), 10);
    for object in &objects {
        let statement = sql::drop_statement(driver, "public", object);
        if let Err(error) = run(&mut session, &statement).await {
            panic!("{statement}: {error}");
        }
    }
    assert!(session.tables("public").await?.is_empty());
    let left = session.schema_objects("public").await?;
    assert!(left.routines.is_empty() && left.sequences.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn applies_the_settings_of_the_source() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    run_all(
        &mut session,
        &[
            "CREATE SCHEMA app",
            "CREATE TABLE app.t (a int)",
            "CREATE ROLE reader",
        ],
    )
    .await;
    let property = |name: &str, value: &str| DbProperty {
        name: name.into(),
        value: value.into(),
    };
    let mut session = open(&DataSource {
        default_schema: "app, public".into(),
        time_zone: "Asia/Kolkata".into(),
        properties: vec![
            property("statement_timeout", "300"),
            property("application_name", "my tool"),
        ],
        startup_script: "SET ROLE reader; RESET ROLE; SET lock_timeout = '2s'".into(),
        ..server.source()
    })
    .await?;
    for (query, expected) in [
        ("SELECT current_schema()", "app"),
        ("SELECT count(*) FROM t", "0"),
        ("SHOW TimeZone", "Asia/Kolkata"),
        ("SHOW application_name", "my tool"),
        ("SHOW lock_timeout", "2s"),
        (
            "SELECT '2026-12-31 00:00+00'::timestamptz",
            "2026-12-31 05:30:00+05:30",
        ),
    ] {
        assert_eq!(
            value(&mut session, query).await.as_deref(),
            Some(expected),
            "{query}"
        );
    }
    let error = run(&mut session, "SELECT pg_sleep(5)").await.unwrap_err();
    assert!(error.message.contains("[57014]"), "{error}");
    session.use_schema("public").await?;
    assert_eq!(session.current_schema().await?.as_deref(), Some("public"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn a_lost_server_closes_the_session() -> Result<()> {
    let server = Server::start().await;
    let mut session = server.open().await;
    let mut victim = server.open().await;
    let pid = value(&mut victim, "SELECT pg_backend_pid()").await.unwrap();
    run(&mut session, &format!("SELECT pg_terminate_backend({pid})")).await?;
    let error = run(&mut victim, "SELECT 1").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Connection, "{error}");
    assert!(!victim.is_open());
    drop(server);
    let error = run(&mut session, "SELECT 1").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Connection, "{error}");
    assert!(!session.is_open());
    Ok(())
}
