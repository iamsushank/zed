//! One connection to a database, and running statements on it.
//!
//! Statements run through `raw_sql` (PostgreSQL's simple query protocol, MySQL's text protocol),
//! so every value arrives as text and is shown as it is, whatever its type. The values of edited
//! rows are bound.

use crate::{
    CancellationToken, DataSource, DbDriver, DbRowEdit, DbSslMode, Error, ErrorKind, Result, guard,
    setup::{self, Setup},
    split, sql,
    sql::BoundValue,
};
use futures::{Stream, StreamExt as _};
use sqlx::{
    Column as _, ColumnIndex, ConnectOptions as _, Connection as _, Decode, Either, Executor as _,
    Row, Statement, TypeInfo as _, ValueRef as _,
    mysql::{MySqlConnectOptions, MySqlConnection},
    postgres::{PgConnectOptions, PgConnection},
    sqlite::SqliteConnection,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a server gets to stop a statement before its connection is given up.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// SQLite asks whether to go on after this many steps of its virtual machine.
const SQLITE_PROGRESS_STEPS: i32 = 10_000;
const CURSOR: &str = "oneide_result";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultColumn {
    pub name: String,
    pub type_name: String,
}

/// How much of a result is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub rows: usize,
    pub bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncation {
    Rows,
    Bytes,
    /// A procedure gave more results, of which only the first is kept.
    Results,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<ResultColumn>,
    /// Cell text; `None` is SQL NULL. Binary values are `0x…` hex.
    pub rows: Vec<Vec<Option<String>>>,
    /// Rows changed by the statement (`None` for queries).
    pub affected: Option<u64>,
    /// Why there are more rows than these.
    pub truncation: Option<Truncation>,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TransactionMode {
    /// Each statement is committed on its own.
    #[default]
    Auto,
    /// Statements wait for [`Session::finish_transaction`].
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub version: String,
    /// Whether the connection is encrypted; `None` for a file.
    pub is_encrypted: Option<bool>,
}

enum Connection {
    Sqlite {
        connection: SqliteConnection,
        is_interrupted: Arc<AtomicBool>,
    },
    Postgres {
        connection: PgConnection,
        options: PgConnectOptions,
        backend: Option<String>,
    },
    Mysql {
        connection: MySqlConnection,
        options: MySqlConnectOptions,
        backend: Option<String>,
    },
}

pub struct Session {
    /// `None` once the connection was given up.
    connection: Option<Connection>,
    driver: DbDriver,
    is_read_only: bool,
    mode: TransactionMode,
    is_in_transaction: bool,
}

/// How [`cell`] reads a value whose bytes are not text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cells<'a> {
    /// Result grids: binary values as `0x…` hex.
    Display,
    /// The rows of a table, with whether each of its columns is binary.
    Table(&'a [bool]),
    /// Catalog queries: names and definitions, so bytes are read as UTF-8 whatever the
    /// column's type (MySQL flags `utf8mb3_bin` catalog columns BINARY).
    Text,
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut text = String::with_capacity(2 + bytes.len() * 2);
    text.push_str("0x");
    for byte in bytes {
        for digit in [byte >> 4, byte & 15] {
            text.push(
                DIGITS
                    .get(usize::from(digit))
                    .copied()
                    .map_or('?', char::from),
            );
        }
    }
    text
}

/// A BLOB / BINARY type that the driver does not read as text.
fn is_binary_type(name: &str, is_text: bool) -> bool {
    let name = name.to_ascii_uppercase();
    (name.contains("BLOB") || name.contains("BINARY")) && !is_text
}

/// Whether column `index` holds bytes; `None` when only the value can tell. MySQL calls text in a
/// binary collation (`utf8mb4_bin`) BINARY too, and sqlx drops the collation that tells them apart.
fn is_binary_column(
    is_mysql: bool,
    name: &str,
    is_text: bool,
    index: usize,
    mode: Cells,
) -> Option<bool> {
    match mode {
        Cells::Text => Some(false),
        Cells::Display | Cells::Table(_) if is_mysql && matches!(name, "BIT" | "GEOMETRY") => {
            Some(true)
        }
        Cells::Table(columns) if is_mysql && let Some(is_binary) = columns.get(index) => {
            Some(*is_binary)
        }
        Cells::Display | Cells::Table(_) => {
            let is_binary = is_binary_type(name, is_text);
            (!is_mysql || !is_binary).then_some(is_binary)
        }
    }
}

fn is_readable(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| {
        text.chars()
            .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
    })
}

fn bytes_text(bytes: Vec<u8>, mode: Cells) -> String {
    match (String::from_utf8(bytes), mode) {
        (Ok(text), _) => text,
        (Err(error), Cells::Text) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        (Err(error), Cells::Display | Cells::Table(_)) => hex(error.as_bytes()),
    }
}

/// The text of column `index` of `row`.
fn cell<R: Row>(row: &R, index: usize, mode: Cells) -> Option<String>
where
    usize: ColumnIndex<R>,
    String: sqlx::Type<R::Database>,
    for<'r> String: Decode<'r, R::Database>,
    for<'r> Vec<u8>: Decode<'r, R::Database>,
{
    let raw = row.try_get_raw(index).ok()?;
    if raw.is_null() {
        return None;
    }
    let is_binary = {
        let type_info = raw.type_info();
        is_binary_column(
            <R::Database as sqlx::Database>::NAME == "MySQL",
            type_info.name(),
            <String as sqlx::Type<R::Database>>::compatible(&type_info),
            index,
            mode,
        )
    };
    if is_binary != Some(false) {
        let bytes = <Vec<u8> as Decode<R::Database>>::decode(raw).ok()?;
        return Some(if is_binary.is_none() && is_readable(&bytes) {
            bytes_text(bytes, mode)
        } else {
            hex(&bytes)
        });
    }
    match <String as Decode<R::Database>>::decode(raw) {
        Ok(text) => Some(text),
        Err(_) => {
            let raw = row.try_get_raw(index).ok()?;
            <Vec<u8> as Decode<R::Database>>::decode(raw)
                .ok()
                .map(|bytes| bytes_text(bytes, mode))
        }
    }
}

/// What happens to a statement whose result reached a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtLimit {
    /// The server is told to stop it.
    Stop,
    /// It runs to its end, as it may change data: stopping would undo or skip a part of that.
    Finish,
}

/// Reads `stream` until its end or a limit, whichever comes first. The rows are decoded one by
/// one, so what lies beyond the limit takes no memory.
async fn drain<S, D, R>(
    stream: &mut S,
    limits: Limits,
    at_limit: AtLimit,
    mode: Cells<'_>,
    rows_affected: impl Fn(&D) -> u64,
) -> Result<QueryResult>
where
    S: Stream<Item = std::result::Result<Either<D, R>, sqlx::Error>> + Unpin,
    R: Row,
    usize: ColumnIndex<R>,
    String: sqlx::Type<R::Database>,
    for<'r> String: Decode<'r, R::Database>,
    for<'r> Vec<u8>: Decode<'r, R::Database>,
{
    let mut result = QueryResult::default();
    let mut affected = 0;
    let mut bytes = 0usize;
    let mut is_first_result = true;
    while let Some(item) = stream.next().await {
        let row = match item? {
            Either::Left(done) => {
                affected += rows_affected(&done);
                is_first_result = result.columns.is_empty();
                continue;
            }
            Either::Right(row) => row,
        };
        if !is_first_result {
            result.truncation.get_or_insert(Truncation::Results);
            continue;
        }
        if result.truncation.is_some() {
            continue;
        }
        if result.columns.is_empty() {
            result.columns = row
                .columns()
                .iter()
                .map(|column| ResultColumn {
                    name: column.name().to_owned(),
                    type_name: column.type_info().name().to_owned(),
                })
                .collect();
        }
        if result.rows.len() >= limits.rows {
            result.truncation = Some(Truncation::Rows);
        } else if bytes >= limits.bytes {
            result.truncation = Some(Truncation::Bytes);
        }
        if result.truncation.is_some() {
            match at_limit {
                AtLimit::Stop => break,
                AtLimit::Finish => continue,
            }
        }
        let cells: Vec<_> = (0..row.len())
            .map(|index| cell(&row, index, mode))
            .collect();
        bytes += cells.iter().flatten().map(String::len).sum::<usize>();
        result.rows.push(cells);
    }
    if result.columns.is_empty() {
        result.affected = Some(affected);
    }
    Ok(result)
}

fn statement_columns<'q, S: Statement<'q>>(statement: &S) -> Vec<ResultColumn> {
    statement
        .columns()
        .iter()
        .map(|column| ResultColumn {
            name: column.name().to_owned(),
            type_name: column.type_info().name().to_owned(),
        })
        .collect()
}

/// Reads the rest of a statement that was told to stop. Whether the connection can be used again.
async fn finish_stopped<S, T>(mut stream: S) -> bool
where
    S: Stream<Item = std::result::Result<T, sqlx::Error>> + Unpin,
{
    let rest = async {
        while let Some(item) = stream.next().await {
            if let Err(error) = item {
                return matches!(error, sqlx::Error::Database(_));
            }
        }
        true
    };
    tokio::time::timeout(STOP_TIMEOUT, rest)
        .await
        .unwrap_or(false)
}

/// Stops the statement of another connection of the same user.
async fn stop_postgres(options: &PgConnectOptions, backend: &str) -> Result<()> {
    let mut control = options.connect().await?;
    sqlx::raw_sql(&format!("SELECT pg_catalog.pg_cancel_backend({backend})"))
        .execute(&mut control)
        .await?;
    Ok(control.close().await?)
}

async fn stop_mysql(options: &MySqlConnectOptions, backend: &str) -> Result<()> {
    let mut control = options.connect().await?;
    sqlx::raw_sql(&format!("KILL QUERY {backend}"))
        .execute(&mut control)
        .await?;
    Ok(control.close().await?)
}

async fn stop(stopping: impl Future<Output = Result<()>>) {
    match tokio::time::timeout(STOP_TIMEOUT, stopping).await {
        Ok(Ok(())) => {}
        // Without an answer the connection is closed instead, which the caller sees.
        Ok(Err(error)) => log::warn!(
            "could not ask the database server to stop a statement: {:?}",
            error.kind
        ),
        Err(_) => log::warn!("the database server did not answer the request to stop a statement"),
    }
}

/// Runs `$sql` on `$connection`; `$stop` tells the server to stop it. Gives the outcome, and
/// whether the connection can be used again.
macro_rules! run_statement {
    ($connection:expr, $sql:expr, $limits:expr, $at_limit:expr, $mode:expr, $cancel:expr, $stop:expr) => {{
        let mut stream = sqlx::raw_sql($sql).fetch_many(&mut *$connection);
        let outcome = tokio::select! {
            result = drain(&mut stream, $limits, $at_limit, $mode, |done| done.rows_affected()) => result,
            () = $cancel.cancelled() => Err(Error::cancelled()),
        };
        let is_cut = match &outcome {
            Ok(result) => {
                $at_limit == AtLimit::Stop
                    && matches!(
                        result.truncation,
                        Some(Truncation::Rows | Truncation::Bytes)
                    )
            }
            Err(error) => error.kind == ErrorKind::Cancelled,
        };
        let is_usable = if is_cut {
            stop($stop).await;
            finish_stopped(stream).await
        } else {
            !outcome
                .as_ref()
                .is_err_and(|error| error.kind == ErrorKind::Connection)
        };
        (outcome, is_usable)
    }};
}

/// sqlx cannot skip the check of the host name alone with this version of rustls, so a mode that
/// should not check it refuses such a server too.
fn connect_error(error: sqlx::Error, ssl: DbSslMode) -> Error {
    let mut error = Error::from(error);
    if ssl == DbSslMode::VerifyCa && error.message.contains("not valid for name") {
        error.message.push_str(
            ". This version also checks the host name in this TLS mode: use the host that the certificate names",
        );
    }
    error
}

/// `Some(true)`: `sql` opens a transaction, `Some(false)`: it ends the open one.
fn transaction_control(text: &str, driver: DbDriver) -> Option<bool> {
    let lexed = crate::lexer::lex(text, driver);
    let is_word = |index: usize, words: &[&str]| {
        lexed
            .tokens
            .get(index)
            .is_some_and(|token| token.is_any_word(words))
    };
    if lexed.tokens.iter().any(|token| token.is_word("CHAIN")) {
        return None;
    }
    if is_word(0, &["BEGIN"]) || is_word(0, &["START"]) && is_word(1, &["TRANSACTION"]) {
        return Some(true);
    }
    if is_word(0, &["COMMIT", "END", "ABORT"])
        || is_word(0, &["ROLLBACK"]) && !lexed.tokens.iter().any(|token| token.is_word("TO"))
    {
        return Some(false);
    }
    // MySQL commits before and after a statement that changes the schema.
    let changes_schema = is_word(
        0,
        &[
            "CREATE", "ALTER", "DROP", "RENAME", "TRUNCATE", "GRANT", "REVOKE",
        ],
    ) && !is_word(1, &["TEMPORARY"]);
    (driver == DbDriver::Mysql && changes_schema).then_some(false)
}

fn is_commit(text: &str, driver: DbDriver) -> bool {
    let lexed = crate::lexer::lex(text, driver);
    lexed
        .tokens
        .first()
        .is_some_and(|token| token.is_any_word(&["COMMIT", "END"]))
}

fn is_savepoint(text: &str, driver: DbDriver) -> bool {
    let lexed = crate::lexer::lex(text, driver);
    lexed
        .tokens
        .first()
        .is_some_and(|token| token.is_any_word(&["SAVEPOINT", "RELEASE"]))
}

/// Whether PostgreSQL can read the rows of `text` through a cursor, a part at a time.
fn is_cursor_query(text: &str) -> bool {
    let lexed = crate::lexer::lex(text, DbDriver::Postgres);
    lexed
        .tokens
        .iter()
        .find(|token| token.text != "(")
        .is_some_and(|token| token.is_any_word(&["SELECT", "WITH", "VALUES", "TABLE"]))
        && !lexed.tokens.iter().any(|token| {
            token.is_any_word(&["INTO", "INSERT", "UPDATE", "DELETE", "MERGE", "SHARE"])
        })
}

/// Whether a MySQL character set reads every ASCII byte as itself, as [`crate::split`] does.
/// East-Asian multibyte ones can take a quote or a backslash for the second byte of a character.
fn is_safe_mysql_charset(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "utf8mb4" | "utf8mb3" | "utf8" | "ascii" | "latin1" | "binary"
    )
}

impl Session {
    /// Connects, which is the only place where anything does.
    pub async fn open(
        source: &DataSource,
        password: Option<&str>,
        root: Option<&Path>,
    ) -> Result<Self> {
        source.validate()?;
        let setup = Setup::of(source)?;
        let connect = Self::connect(source, password, root, &setup);
        tokio::time::timeout(setup.connect_timeout, connect)
            .await
            .map_err(|_| Error::connection("The database did not answer in time"))?
    }

    async fn connect(
        source: &DataSource,
        password: Option<&str>,
        root: Option<&Path>,
        setup: &Setup,
    ) -> Result<Self> {
        let connection = match source.driver {
            DbDriver::Sqlite => {
                let options = setup::sqlite_options(source, setup, root)?;
                let mut connection = options.connect().await?;
                let is_interrupted = Arc::new(AtomicBool::new(false));
                connection
                    .lock_handle()
                    .await?
                    .set_progress_handler(SQLITE_PROGRESS_STEPS, {
                        let is_interrupted = is_interrupted.clone();
                        move || !is_interrupted.load(Ordering::Relaxed)
                    });
                Connection::Sqlite {
                    connection,
                    is_interrupted,
                }
            }
            DbDriver::Postgres => {
                let options = setup::postgres_options(source, setup, password)?;
                Connection::Postgres {
                    connection: options
                        .connect()
                        .await
                        .map_err(|error| connect_error(error, source.ssl))?,
                    options,
                    backend: None,
                }
            }
            DbDriver::Mysql => {
                let options = setup::mysql_options(source, setup, password)?;
                Connection::Mysql {
                    connection: options
                        .connect()
                        .await
                        .map_err(|error| connect_error(error, source.ssl))?,
                    options,
                    backend: None,
                }
            }
        };
        let mut session = Self {
            connection: Some(connection),
            driver: source.driver,
            is_read_only: source.read_only,
            mode: TransactionMode::Auto,
            is_in_transaction: false,
        };
        for statement in &setup.statements {
            session.command(statement).await?;
        }
        if source.read_only {
            session.require_read_only_session().await?;
        }
        let backend_query = match source.driver {
            DbDriver::Sqlite => return Ok(session),
            DbDriver::Postgres => "SELECT pg_catalog.pg_backend_pid()",
            DbDriver::Mysql => "SELECT CONNECTION_ID()",
        };
        // It goes into a statement of another connection, so it has to be a number.
        let identifier = session
            .setting(backend_query)
            .await?
            .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()));
        if let Some(Connection::Postgres { backend, .. } | Connection::Mysql { backend, .. }) =
            &mut session.connection
        {
            *backend = identifier;
        }
        Ok(session)
    }

    /// Makes the server refuse changes, and checks that it does. PostgreSQL is told with each
    /// statement (see [`Self::begin_read_only`]), as a connection pooler can lose a setting.
    async fn require_read_only_session(&mut self) -> Result<()> {
        match self.driver {
            DbDriver::Postgres => {}
            DbDriver::Sqlite => {
                self.command("PRAGMA query_only = ON").await?;
                if self.setting("PRAGMA query_only").await?.as_deref() != Some("1") {
                    return Err(Error::invalid("SQLite did not become read-only"));
                }
            }
            DbDriver::Mysql => {
                self.command("SET NAMES utf8mb4").await?;
                self.command("SET SESSION TRANSACTION READ ONLY").await?;
                self.check_mysql_read_only().await?;
            }
        }
        Ok(())
    }

    async fn check_mysql_read_only(&mut self) -> Result<()> {
        // MySQL 5.7 and MariaDB 11 call it `transaction_read_only`, older servers `tx_read_only`.
        let is_on = match self.setting("SELECT @@SESSION.transaction_read_only").await {
            Ok(value) => value,
            Err(error) if error.kind == ErrorKind::Invalid => {
                self.setting("SELECT @@SESSION.tx_read_only").await?
            }
            Err(error) => return Err(error),
        };
        if !is_on.is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("on")) {
            return Err(Error::invalid(
                "The server did not make the session read-only",
            ));
        }
        for name in ["character_set_client", "character_set_connection"] {
            let charset = self
                .setting(&format!("SELECT @@SESSION.{name}"))
                .await?
                .unwrap_or_default();
            if !is_safe_mysql_charset(&charset) {
                return Err(Error::invalid(format!(
                    "A read-only data source cannot use the character set {charset}: the server could read a \
                     statement differently than it was checked"
                )));
            }
        }
        let mode = self
            .setting("SELECT @@SESSION.sql_mode")
            .await?
            .unwrap_or_default();
        for flag in ["NO_BACKSLASH_ESCAPES", "ANSI_QUOTES"] {
            if mode
                .split(',')
                .any(|value| value.trim().eq_ignore_ascii_case(flag))
            {
                return Err(Error::invalid(format!(
                    "A read-only data source cannot use the SQL mode {flag}: the server could read a statement \
                     differently than it was checked"
                )));
            }
        }
        Ok(())
    }

    pub fn driver(&self) -> DbDriver {
        self.driver
    }

    pub fn is_open(&self) -> bool {
        self.connection.is_some()
    }

    pub fn is_in_transaction(&self) -> bool {
        self.is_in_transaction
    }

    pub fn transaction_mode(&self) -> TransactionMode {
        self.mode
    }

    fn connection(&mut self) -> Result<&mut Connection> {
        self.connection
            .as_mut()
            .ok_or_else(|| Error::connection("The connection is closed"))
    }

    /// Gives the connection up; the server rolls an open transaction back.
    fn abandon(&mut self) {
        self.connection = None;
        self.is_in_transaction = false;
    }

    pub async fn close(mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        let closing = async {
            match connection {
                Connection::Sqlite { connection, .. } => connection.close().await,
                Connection::Postgres { connection, .. } => connection.close().await,
                Connection::Mysql { connection, .. } => connection.close().await,
            }
        };
        match tokio::time::timeout(STOP_TIMEOUT, closing).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) | Err(_) => {
                log::debug!("a database connection was dropped instead of closed")
            }
        }
    }

    /// Runs a statement of this module without a result.
    async fn command(&mut self, text: &str) -> Result<()> {
        self.fetch(
            text,
            Limits { rows: 0, bytes: 0 },
            AtLimit::Finish,
            Cells::Text,
            &CancellationToken::new(),
        )
        .await?;
        Ok(())
    }

    async fn setting(&mut self, query: &str) -> Result<Option<String>> {
        let limits = Limits {
            rows: 1,
            bytes: usize::MAX,
        };
        let result = self
            .fetch(
                query,
                limits,
                AtLimit::Stop,
                Cells::Text,
                &CancellationToken::new(),
            )
            .await?;
        Ok(result
            .rows
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next().flatten()))
    }

    /// The rows of a query of this crate about the database itself, as text.
    pub(crate) async fn rows(
        &mut self,
        query: &str,
        max: usize,
    ) -> Result<Vec<Vec<Option<String>>>> {
        let limits = Limits {
            rows: max,
            bytes: usize::MAX,
        };
        Ok(self
            .fetch(
                query,
                limits,
                AtLimit::Stop,
                Cells::Text,
                &CancellationToken::new(),
            )
            .await?
            .rows)
    }

    /// Sends one statement and reads its result, without any check.
    async fn fetch(
        &mut self,
        text: &str,
        limits: Limits,
        at_limit: AtLimit,
        mode: Cells<'_>,
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        let started = Instant::now();
        let (outcome, is_usable) = match self.connection()? {
            Connection::Sqlite {
                connection,
                is_interrupted,
            } => {
                is_interrupted.store(false, Ordering::Relaxed);
                let interrupt = is_interrupted.clone();
                run_statement!(
                    connection,
                    text,
                    limits,
                    at_limit,
                    mode,
                    cancel,
                    async move {
                        interrupt.store(true, Ordering::Relaxed);
                        Ok(())
                    }
                )
            }
            Connection::Postgres {
                connection,
                options,
                backend,
            } => {
                run_statement!(connection, text, limits, at_limit, mode, cancel, async {
                    match backend.as_deref() {
                        Some(backend) => stop_postgres(options, backend).await,
                        None => Ok(()),
                    }
                })
            }
            Connection::Mysql {
                connection,
                options,
                backend,
            } => {
                run_statement!(connection, text, limits, at_limit, mode, cancel, async {
                    match backend.as_deref() {
                        Some(backend) => stop_mysql(options, backend).await,
                        None => Ok(()),
                    }
                })
            }
        };
        if !is_usable {
            self.abandon();
        }
        let mut result = outcome?;
        result.elapsed = started.elapsed();
        Ok(result)
    }

    /// The columns of a query without rows, which the text protocols leave out.
    async fn prepared_columns(&mut self, text: &str) -> Result<Vec<ResultColumn>> {
        Ok(match self.connection()? {
            Connection::Sqlite { connection, .. } => {
                statement_columns(&connection.prepare(text).await?)
            }
            Connection::Postgres { connection, .. } => {
                statement_columns(&connection.prepare(text).await?)
            }
            Connection::Mysql { connection, .. } => {
                statement_columns(&connection.prepare(text).await?)
            }
        })
    }

    /// Runs `text`, one statement of the user, and keeps what fits in `limits`. Cancelling stops it
    /// on the server too. The caller asks about dangerous statements first (see [`guard::warning`]).
    pub async fn execute(
        &mut self,
        text: &str,
        limits: Limits,
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        self.execute_as(text, limits, Cells::Display, cancel).await
    }

    /// Runs a query for the rows of a table; `binary` says which of its columns hold bytes.
    pub(crate) async fn execute_for_table(
        &mut self,
        text: &str,
        limits: Limits,
        binary: &[bool],
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        self.execute_as(text, limits, Cells::Table(binary), cancel)
            .await
    }

    async fn execute_as(
        &mut self,
        text: &str,
        limits: Limits,
        mode: Cells<'_>,
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        self.check_statement(text)?;
        if self.is_read_only {
            return self.execute_read_only(text, limits, mode, cancel).await;
        }
        let control = transaction_control(text, self.driver);
        if is_commit(text, self.driver) {
            self.require_unfailed_transaction().await?;
        }
        if self.mode == TransactionMode::Manual && !self.is_in_transaction && control.is_none() {
            // With autocommit off, MySQL opens the next transaction itself, also after a
            // statement that commits, such as CREATE TABLE.
            if self.driver != DbDriver::Mysql {
                self.command("BEGIN").await?;
            }
            self.is_in_transaction = true;
        }
        let was_in_transaction = self.is_in_transaction;
        let mut result = self.execute_checked(text, limits, mode, cancel).await;
        match (&result, self.driver) {
            // SQLite ends a transaction on some errors and when a change is interrupted, and
            // savepoints open and end one too.
            (_, DbDriver::Sqlite) if self.is_open() => {
                if was_in_transaction || control.is_some() || is_savepoint(text, self.driver) {
                    self.is_in_transaction = self.has_sqlite_transaction().await?;
                }
            }
            (Ok(_), _) => self.is_in_transaction = control.unwrap_or(self.is_in_transaction),
            // A deadlock ends the whole transaction in MySQL.
            (Err(error), DbDriver::Mysql) if error.message.starts_with("[40001]") => {
                self.is_in_transaction = false
            }
            _ => {}
        }
        if let Err(error) = &mut result
            && was_in_transaction
            && !self.is_in_transaction
        {
            error
                .message
                .push_str(". The open transaction was rolled back.");
        }
        result
    }

    /// SQLite refuses to open a transaction inside another one, and says so in no other statement.
    async fn has_sqlite_transaction(&mut self) -> Result<bool> {
        match self.command("BEGIN").await {
            Ok(()) => self.command("ROLLBACK").await.map(|()| false),
            Err(error) if error.kind == ErrorKind::Invalid => Ok(true),
            Err(error) => Err(error),
        }
    }

    fn check_statement(&self, text: &str) -> Result<()> {
        if text.contains('\0') {
            return Err(Error::invalid(
                "A statement cannot contain a null character",
            ));
        }
        match split::split(text, self.driver).len() {
            1 => {}
            0 => return Err(Error::invalid("There is no statement to run")),
            _ => return Err(Error::invalid("Only one statement can be run at a time")),
        }
        if self.is_read_only {
            if !guard::is_read_only_query(text, self.driver) {
                return Err(Error::read_only());
            }
            if self.driver == DbDriver::Mysql {
                split::mysql_guard(text)?;
            }
        }
        Ok(())
    }

    async fn execute_checked(
        &mut self,
        text: &str,
        limits: Limits,
        mode: Cells<'_>,
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        if self.driver == DbDriver::Postgres {
            if text.contains(';') {
                // The server's own parser has the last word on where the statement ends.
                self.prepared_columns(text).await?;
            }
            if is_cursor_query(text) {
                return self.execute_with_cursor(text, limits, mode, cancel).await;
            }
        }
        let started = Instant::now();
        let is_reading = guard::is_read_only_query(text, self.driver);
        let at_limit = if is_reading {
            AtLimit::Stop
        } else {
            AtLimit::Finish
        };
        let mut result = self.fetch(text, limits, at_limit, mode, cancel).await?;
        if result.columns.is_empty() && is_reading {
            result.columns = self.prepared_columns(text).await.unwrap_or_default();
            if !result.columns.is_empty() {
                result.affected = None;
            }
        }
        result.elapsed = started.elapsed();
        Ok(result)
    }

    /// Reads a PostgreSQL query through a cursor, so that the server sends no more rows than the
    /// limit. Without one it sends them all, and stopping it would end the open transaction.
    async fn execute_with_cursor(
        &mut self,
        text: &str,
        limits: Limits,
        mode: Cells<'_>,
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        let started = Instant::now();
        let owns_transaction = !self.is_in_transaction;
        if owns_transaction {
            self.command("BEGIN").await?;
        }
        let text = text.trim_end().trim_end_matches(';');
        // On its own line, so that a comment at the end of the statement stays one.
        let declare = format!("DECLARE {CURSOR} NO SCROLL CURSOR FOR\n{text}");
        let read = async {
            self.fetch(&declare, limits, AtLimit::Stop, Cells::Text, cancel)
                .await?;
            let fetch = format!(
                "FETCH FORWARD {} FROM {CURSOR}",
                limits.rows.saturating_add(1).min(i32::MAX as usize)
            );
            let mut result = self
                .fetch(&fetch, limits, AtLimit::Stop, mode, cancel)
                .await?;
            if result.columns.is_empty() {
                result.columns = self.prepared_columns(text).await?;
            }
            result.affected = None;
            Ok(result)
        };
        let result: Result<QueryResult> = read.await;
        if self.is_open() {
            // A failed statement has ended the transaction, and the cursor with it.
            let end = match (&result, owns_transaction) {
                (Ok(_), true) => Some("COMMIT".to_owned()),
                (Err(_), true) => Some("ROLLBACK".to_owned()),
                (Ok(_), false) => Some(format!("CLOSE {CURSOR}")),
                (Err(_), false) => None,
            };
            if let Some(end) = end
                && let Err(error) = self.command(&end).await
            {
                self.abandon();
                result.as_ref().map_err(Error::clone)?;
                return Err(error);
            }
        }
        let mut result = result?;
        result.elapsed = started.elapsed();
        Ok(result)
    }

    async fn execute_read_only(
        &mut self,
        text: &str,
        limits: Limits,
        mode: Cells<'_>,
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        if self.driver == DbDriver::Sqlite {
            return self.execute_checked(text, limits, mode, cancel).await;
        }
        let run = async {
            self.begin_read_only().await?;
            self.is_in_transaction = true;
            let result = self.execute_checked(text, limits, mode, cancel).await;
            self.is_in_transaction = false;
            if self.is_open() {
                self.command("ROLLBACK").await?;
            }
            result
        };
        let result = run.await;
        self.is_in_transaction = false;
        if result
            .as_ref()
            .is_err_and(|error| error.kind == ErrorKind::Connection)
        {
            self.abandon();
        }
        result
    }

    async fn begin_read_only(&mut self) -> Result<()> {
        match self.driver {
            DbDriver::Postgres => {
                self.command("BEGIN READ ONLY").await?;
                let settings: [(&str, &str, &[&str]); 3] = [
                    ("", "transaction_read_only", &["on"]),
                    // The server reads the statement in this encoding, and a string's backslash by
                    // the other one, so they have to be what the statement was checked with.
                    (
                        "SET LOCAL client_encoding TO 'UTF8'",
                        "client_encoding",
                        &["UTF8", "UNICODE"],
                    ),
                    (
                        "SET LOCAL standard_conforming_strings TO on",
                        "standard_conforming_strings",
                        &["on"],
                    ),
                ];
                for (command, name, accepted) in settings {
                    if !command.is_empty() {
                        self.command(command).await?;
                    }
                    let value = self
                        .setting(&format!("SHOW {name}"))
                        .await?
                        .unwrap_or_default();
                    if !accepted
                        .iter()
                        .any(|accepted| accepted.eq_ignore_ascii_case(value.trim()))
                    {
                        self.abandon();
                        return Err(Error::invalid(format!(
                            "The server did not make the transaction read-only: {name} is {value}"
                        )));
                    }
                }
            }
            DbDriver::Mysql => self.command("START TRANSACTION READ ONLY").await?,
            DbDriver::Sqlite => {}
        }
        Ok(())
    }

    /// Changes how statements are committed. An open transaction has to be finished first.
    pub async fn set_transaction_mode(&mut self, mode: TransactionMode) -> Result<()> {
        if mode == self.mode {
            return Ok(());
        }
        if self.is_in_transaction {
            return Err(Error::invalid(
                "Commit or roll back the open transaction first",
            ));
        }
        if self.is_read_only {
            return Err(Error::invalid(
                "A read-only data source has no transactions to commit",
            ));
        }
        if self.driver == DbDriver::Mysql {
            self.command(match mode {
                TransactionMode::Manual => "SET autocommit = 0",
                TransactionMode::Auto => "SET autocommit = 1",
            })
            .await?;
        }
        self.mode = mode;
        Ok(())
    }

    /// PostgreSQL answers COMMIT in a failed transaction with success, and rolls it back.
    async fn require_unfailed_transaction(&mut self) -> Result<()> {
        if self.driver != DbDriver::Postgres || !self.is_in_transaction {
            return Ok(());
        }
        match self.command("SELECT 1").await {
            Err(error) if error.kind == ErrorKind::Invalid => {
                self.is_in_transaction = false;
                self.command("ROLLBACK").await?;
                Err(Error::invalid(
                    "Nothing was committed: a statement of the transaction failed, so it was rolled back",
                ))
            }
            result => result,
        }
    }

    pub async fn finish_transaction(&mut self, commit: bool) -> Result<()> {
        if !self.is_in_transaction {
            return Ok(());
        }
        if commit {
            self.require_unfailed_transaction().await?;
        }
        let result = self
            .command(if commit { "COMMIT" } else { "ROLLBACK" })
            .await;
        // SQLite keeps the transaction when a COMMIT fails, for example while the file is busy.
        if result.is_ok() || self.driver != DbDriver::Sqlite {
            self.is_in_transaction = false;
        }
        result
    }

    /// Makes names without a schema resolve in `schema` (MySQL: in that database).
    pub async fn use_schema(&mut self, schema: &str) -> Result<()> {
        match sql::use_schema(self.driver, schema) {
            Some(statement) => self.command(&statement).await,
            None => Ok(()),
        }
    }

    pub async fn server_info(&mut self) -> Result<ServerInfo> {
        let (version, encrypted) = match self.driver {
            DbDriver::Sqlite => {
                let version = self
                    .setting("SELECT sqlite_version()")
                    .await?
                    .unwrap_or_default();
                return Ok(ServerInfo {
                    version: format!("SQLite {version}"),
                    is_encrypted: None,
                });
            }
            DbDriver::Postgres => (
                "SELECT version()",
                "SELECT ssl FROM pg_catalog.pg_stat_ssl WHERE pid = pg_backend_pid()",
            ),
            DbDriver::Mysql => ("SELECT VERSION()", "SHOW SESSION STATUS LIKE 'Ssl_cipher'"),
        };
        let version = self.setting(version).await?.unwrap_or_default();
        let version = if self.driver == DbDriver::Mysql {
            format!("MySQL {version}")
        } else {
            version
        };
        // Servers that only speak the protocol may not say it.
        let is_encrypted = self.rows(encrypted, 1).await.ok().and_then(|rows| {
            let value = rows.into_iter().next()?.pop()??;
            Some(if self.driver == DbDriver::Mysql {
                !value.is_empty()
            } else {
                value == "t"
            })
        });
        Ok(ServerInfo {
            version,
            is_encrypted,
        })
    }

    /// Makes all `edits` or none. `types` holds the data type of each column of the table.
    pub async fn apply_edits(
        &mut self,
        schema: &str,
        table: &str,
        edits: &[DbRowEdit],
        types: &[(String, String)],
    ) -> Result<u64> {
        if self.is_read_only {
            return Err(Error::read_only());
        }
        if self.is_in_transaction {
            return Err(Error::invalid(
                "Commit or roll back the open transaction first",
            ));
        }
        let commands = edits
            .iter()
            .map(|edit| sql::edit_command(self.driver, schema, table, edit, types))
            .collect::<Result<Vec<_>>>()?;
        self.command(if self.driver == DbDriver::Mysql {
            "START TRANSACTION"
        } else {
            "BEGIN"
        })
        .await?;
        for (text, values) in &commands {
            let changed = match self.execute_bound(text, values).await {
                Ok(1) => continue,
                Ok(changed) => Error::invalid(format!(
                    "Nothing was saved: a change would affect {changed} rows instead of one. The row may have been \
                     changed or deleted since it was read."
                )),
                Err(error) => Error::new(error.kind, format!("Nothing was saved: {error}")),
            };
            if self.command("ROLLBACK").await.is_err() {
                self.abandon();
            }
            return Err(changed);
        }
        if let Err(error) = self.command("COMMIT").await {
            self.abandon();
            let message = format!(
                "The server did not confirm the changes. Refresh the table to see them. {error}"
            );
            return Err(Error::new(error.kind, message));
        }
        Ok(commands.len() as u64)
    }

    async fn execute_bound(&mut self, text: &str, values: &[BoundValue]) -> Result<u64> {
        macro_rules! execute {
            ($connection:expr) => {{
                let mut query = sqlx::query(text).persistent(false);
                for value in values {
                    query = match value {
                        BoundValue::Text(text) => query.bind(text.as_str()),
                        BoundValue::Bytes(bytes) => query.bind(bytes.as_slice()),
                    };
                }
                query.execute(&mut *$connection).await?.rows_affected()
            }};
        }
        Ok(match self.connection()? {
            Connection::Sqlite {
                connection,
                is_interrupted,
            } => {
                is_interrupted.store(false, Ordering::Relaxed);
                execute!(connection)
            }
            Connection::Postgres { connection, .. } => execute!(connection),
            Connection::Mysql { connection, .. } => execute!(connection),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_types_and_text() {
        assert!(is_binary_type("LONGBLOB", false) && is_binary_type("VARBINARY", false));
        assert!(!is_binary_type("BLOB", true) && !is_binary_type("BYTEA", false));
        for (name, mode, expected) in [
            ("VARBINARY", Cells::Display, None),
            ("VARBINARY", Cells::Table(&[false]), Some(false)),
            ("VARBINARY", Cells::Table(&[true]), Some(true)),
            ("VARBINARY", Cells::Table(&[]), None),
            ("VARBINARY", Cells::Text, Some(false)),
            ("INT", Cells::Display, Some(false)),
            ("BIT", Cells::Table(&[false]), Some(true)),
        ] {
            assert_eq!(is_binary_column(true, name, false, 0, mode), expected);
        }
        assert_eq!(
            is_binary_column(false, "BLOB", false, 0, Cells::Display),
            Some(true)
        );
        assert!(is_readable("é\n".as_bytes()));
        assert!(!is_readable(b"a\0") && !is_readable(&[0xff]));
        assert_eq!(hex(&[0xca, 0xfe, 0x01]), "0xCAFE01");
        assert_eq!(bytes_text(vec![0xff], Cells::Display), "0xFF");
        assert_eq!(bytes_text(b"name".to_vec(), Cells::Text), "name");
    }

    #[test]
    fn statements_that_control_transactions() {
        for (text, expected) in [
            ("-- first\nBEGIN IMMEDIATE", Some(true)),
            ("start transaction read only", Some(true)),
            ("COMMIT", Some(false)),
            ("rollback;", Some(false)),
            ("ROLLBACK TO SAVEPOINT a", None),
            ("SELECT 'BEGIN'", None),
            ("COMMIT AND CHAIN", None),
            ("CREATE TABLE t (a int)", None),
        ] {
            assert_eq!(
                transaction_control(text, DbDriver::Postgres),
                expected,
                "{text}"
            );
        }
        assert_eq!(
            transaction_control("CREATE TABLE t (a int)", DbDriver::Mysql),
            Some(false)
        );
        assert_eq!(
            transaction_control("CREATE TEMPORARY TABLE t (a int)", DbDriver::Mysql),
            None
        );
    }

    #[test]
    fn queries_a_cursor_can_read() {
        for text in [
            "SELECT 1",
            "(select 1) union (select 2)",
            "with a as (select 1) table a",
            "VALUES (1)",
        ] {
            assert!(is_cursor_query(text), "{text}");
        }
        for text in [
            "SELECT 1 INTO t",
            "WITH a AS (DELETE FROM t RETURNING *) SELECT * FROM a",
            "SHOW search_path",
            "SELECT * FROM t FOR UPDATE",
        ] {
            assert!(!is_cursor_query(text), "{text}");
        }
    }

    #[test]
    fn character_sets_that_read_ascii_as_ascii() {
        assert!(
            ["utf8mb4", "UTF8", "latin1"]
                .into_iter()
                .all(is_safe_mysql_charset)
        );
        assert!(
            !["gbk", "big5", "sjis", "gb18030", ""]
                .into_iter()
                .any(is_safe_mysql_charset)
        );
    }
}
