//! What a statement does before it is sent: whether it only reads, whether it needs a
//! confirmation, and whether it holds a password.

use crate::{
    DbDriver,
    lexer::{Token, TokenKind, lex},
};

/// Whether `text` only reads. What this cannot tell counts as writing; a read-only source
/// sends nothing else, on top of the read-only session of the server.
pub fn is_read_only_query(text: &str, driver: DbDriver) -> bool {
    const READ_VERBS: &[&str] = &[
        "SELECT", "WITH", "VALUES", "TABLE", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "PRAGMA",
    ];
    /// Words that make a reading statement write: statements inside `WITH` and `EXPLAIN ANALYZE`,
    /// `SELECT INTO`, row locks, and functions that act on the server.
    const WRITES: &[&str] = &[
        "INSERT",
        "UPDATE",
        "DELETE",
        "MERGE",
        "REPLACE",
        "INTO",
        "NEXTVAL",
        "SETVAL",
        "SET_CONFIG",
        "CALL",
        "EXEC",
        "EXECUTE",
        "TRUNCATE",
        "DROP",
        "CREATE",
        "ALTER",
        "LO_EXPORT",
        "LO_IMPORT",
        "LO_UNLINK",
        "LOAD_EXTENSION",
        "WRITEFILE",
    ];
    let lexed = lex(text, driver);
    let Some(first) = lexed.tokens.iter().find(|token| token.text != "(") else {
        return false;
    };
    if !first.is_any_word(READ_VERBS) || has_executable_comment(text, driver) {
        return false;
    }
    if first.is_word("PRAGMA") {
        return is_reading_pragma(&lexed.tokens);
    }
    !lexed.tokens.iter().enumerate().any(|(index, token)| {
        let is_replace_function = token.is_word("REPLACE")
            && lexed
                .tokens
                .get(index + 1)
                .is_some_and(|next| next.text == "(");
        token.text == ";" && index + 1 < lexed.tokens.len()
            || token.is_any_word(WRITES) && !is_replace_function
    })
}

/// `PRAGMA name` and the ones whose argument names what to describe.
fn is_reading_pragma(tokens: &[Token]) -> bool {
    const WITH_ARGUMENT: &[&str] = &[
        "table_info",
        "table_xinfo",
        "table_list",
        "index_list",
        "index_info",
        "index_xinfo",
        "foreign_key_list",
        "foreign_key_check",
        "integrity_check",
        "quick_check",
    ];
    const ACTIONS: &[&str] = &[
        "incremental_vacuum",
        "optimize",
        "wal_checkpoint",
        "shrink_memory",
    ];
    let mut names = tokens
        .iter()
        .skip(1)
        .take_while(|token| token.is_name() || token.text == ".");
    let Some(name) = names.by_ref().last() else {
        return false;
    };
    if name.is_any_word(ACTIONS) {
        return false;
    }
    let has_argument = tokens.iter().any(|token| matches!(token.text, "=" | "("));
    !has_argument || name.is_any_word(WITH_ARGUMENT)
}

/// MySQL and MariaDB run what is inside `/*! … */` and `/*M! … */`.
fn has_executable_comment(text: &str, driver: DbDriver) -> bool {
    driver == DbDriver::Mysql
        && lex(text, driver).comments.iter().any(|comment| {
            ["/*!", "/*M!", "/*m!"]
                .iter()
                .any(|start| comment.text.starts_with(start))
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Danger {
    DeletesAllRows,
    UpdatesAllRows,
    Truncates,
    Drops,
    /// `ALTER … DROP …`.
    DropsPart,
    /// Its text hides statements that only the server reads.
    Hidden,
}

/// A statement to ask about before it is run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub danger: Danger,
    /// What a `DROP` removes, in lower case: `table`, `materialized view`.
    pub kind: Option<String>,
    /// The schema and the name as the statement writes them.
    pub schema: Option<String>,
    pub object: Option<String>,
}

impl Warning {
    fn new(danger: Danger) -> Self {
        Self {
            danger,
            kind: None,
            schema: None,
            object: None,
        }
    }

    pub fn message(&self) -> String {
        match self.danger {
            Danger::DeletesAllRows => "This deletes all rows of the table: the statement has no condition that limits it".into(),
            Danger::UpdatesAllRows => "This changes all rows of the table: the statement has no condition that limits it".into(),
            Danger::Truncates => "This deletes all rows of the table".into(),
            Danger::Drops => format!("This drops the {}", self.kind.as_deref().unwrap_or("object")),
            Danger::DropsPart => "This drops a part of the object, with its data".into(),
            Danger::Hidden => "The server runs the text inside this statement's comments, which may change or drop data".into(),
        }
    }
}

/// Why `text`, one statement, needs a confirmation. It errs on the side of asking.
pub fn warning(text: &str, driver: DbDriver) -> Option<Warning> {
    let lexed = lex(text, driver);
    let tokens = lexed.tokens.as_slice();
    if tokens.first().is_some_and(|token| token.is_word("DO")) && driver == DbDriver::Postgres {
        let body = tokens
            .iter()
            .find(|token| token.kind == TokenKind::String)?;
        return block_warning(body.text, driver);
    }
    if has_executable_comment(text, driver) {
        return Some(Warning::new(Danger::Hidden));
    }
    // What it creates holds statements that do not run now.
    if tokens.first().is_some_and(|token| token.is_word("CREATE")) {
        return None;
    }
    // EXPLAIN runs the statement only with ANALYZE.
    if tokens
        .first()
        .is_some_and(|token| token.is_any_word(&["EXPLAIN", "DESCRIBE", "DESC"]))
        && !tokens.iter().any(|token| token.is_word("ANALYZE"))
    {
        return None;
    }
    statement_warning(tokens)
}

/// The statements of a procedural block, whose text is a string to the lexer.
fn block_warning(literal: &str, driver: DbDriver) -> Option<Warning> {
    let body = literal.trim_start_matches(|character| character != '$' && character != '\'');
    let tag_end = match body.strip_prefix('$') {
        Some(rest) => rest.find('$')? + 2,
        None => 1,
    };
    let body = body.get(tag_end..)?;
    let lexed = lex(body, driver);
    lexed
        .tokens
        .split(|token| token.text == ";")
        .find_map(statement_warning)
}

fn statement_warning(tokens: &[Token]) -> Option<Warning> {
    tokens.iter().enumerate().find_map(|(index, token)| {
        let previous = index.checked_sub(1).and_then(|index| tokens.get(index));
        let starts_statement = previous.is_none_or(|previous| {
            matches!(previous.text, "(" | ")")
                || previous.is_any_word(&["ANALYZE", "VERBOSE", "BEGIN", "THEN", "ELSE", "LOOP"])
        });
        if !starts_statement {
            return None;
        }
        let rest = enclosed(tokens.get(index..)?);
        let after = rest.get(1..)?;
        // A `MERGE` has bare `DELETE` and `UPDATE SET` clauses, which are judged with it below.
        if token.is_word("DELETE")
            && after
                .first()
                .is_some_and(|next| next.is_name() && !next.is_word("WHEN"))
        {
            // `ON DELETE` never gets here; MySQL's `DELETE t FROM t JOIN …` has its table first.
            let target = after
                .iter()
                .position(|token| token.is_word("FROM"))
                .map_or(after, |at| &after[at + 1..]);
            return (!is_limited(rest)).then(|| named(Danger::DeletesAllRows, target));
        }
        if token.is_word("UPDATE")
            && !after.first().is_some_and(|next| next.is_word("SET"))
            && rest.iter().any(|token| token.is_word("SET"))
        {
            return (!is_limited(rest)).then(|| named(Danger::UpdatesAllRows, after));
        }
        if token.is_word("MERGE") {
            let clause = |verb: &str| {
                rest.windows(2)
                    .any(|pair| pair[0].is_word("THEN") && pair[1].is_word(verb))
            };
            let condition = rest
                .iter()
                .position(|token| token.is_word("ON"))
                .map_or(&[][..], |at| &rest[at + 1..]);
            let end = condition
                .iter()
                .position(|token| token.is_word("WHEN"))
                .unwrap_or(condition.len());
            if limits(&condition[..end]) || !(clause("DELETE") || clause("UPDATE")) {
                return None;
            }
            let danger = if clause("DELETE") {
                Danger::DeletesAllRows
            } else {
                Danger::UpdatesAllRows
            };
            return Some(named(danger, after));
        }
        if token.is_word("TRUNCATE") && after.first().is_some_and(Token::is_name) {
            return Some(named(Danger::Truncates, after));
        }
        if token.is_word("DROP") && after.first().is_some_and(Token::is_name) {
            let mut kinds = Vec::new();
            let mut name = after;
            while let Some((first, others)) = name.split_first()
                && first.is_any_word(&[
                    "TABLE",
                    "TEMPORARY",
                    "TEMP",
                    "VIEW",
                    "MATERIALIZED",
                    "INDEX",
                    "DATABASE",
                    "SCHEMA",
                    "SEQUENCE",
                    "FUNCTION",
                    "PROCEDURE",
                    "TRIGGER",
                    "TYPE",
                    "DOMAIN",
                    "ROLE",
                    "USER",
                    "EXTENSION",
                    "FOREIGN",
                    "EVENT",
                    "ROUTINE",
                    "AGGREGATE",
                    "RULE",
                    "POLICY",
                    "SERVER",
                    "TABLESPACE",
                    "PUBLICATION",
                    "SUBSCRIPTION",
                    "OWNED",
                    "CONCURRENTLY",
                ])
                && !others.is_empty()
            {
                if !first.is_word("CONCURRENTLY") {
                    kinds.push(first.text.to_lowercase());
                }
                name = others;
            }
            let mut warning = named(Danger::Drops, name);
            warning.kind = (!kinds.is_empty()).then(|| kinds.join(" "));
            return Some(warning);
        }
        if token.is_word("ALTER") && rest.iter().enumerate().any(|(at, _)| drops_part(rest, at)) {
            return Some(named(Danger::DropsPart, after.get(1..).unwrap_or_default()));
        }
        None
    })
}

/// Whether an `ALTER` drops something with data at `at`, and not a default or a constraint.
fn drops_part(tokens: &[Token], at: usize) -> bool {
    let is_word =
        |at: usize, words: &[&str]| tokens.get(at).is_some_and(|token| token.is_any_word(words));
    if is_word(at, &["TRUNCATE"]) {
        return is_word(at + 1, &["PARTITION"]);
    }
    if !is_word(at, &["DROP"]) || depth_at(tokens, at) > 0 {
        return false;
    }
    let alters_column = at >= 2 && {
        let start = tokens[..at]
            .iter()
            .rposition(|token| token.text == ",")
            .map_or(0, |comma| comma + 1);
        tokens[start..at]
            .iter()
            .skip(1)
            .any(|token| token.is_word("ALTER"))
    };
    !alters_column
        && !is_word(
            at + 1,
            &[
                "CONSTRAINT",
                "DEFAULT",
                "NOT",
                "PRIMARY",
                "FOREIGN",
                "UNIQUE",
                "CHECK",
                "INDEX",
                "KEY",
                "PERIOD",
                "IDENTITY",
                "EXPRESSION",
            ],
        )
}

fn depth_at(tokens: &[Token], at: usize) -> usize {
    tokens
        .iter()
        .take(at)
        .fold(0usize, |depth, token| match token.text {
            "(" => depth + 1,
            ")" => depth.saturating_sub(1),
            _ => depth,
        })
}

/// `tokens` up to the parenthesis that closes around them.
fn enclosed<'a, 'b>(tokens: &'a [Token<'b>]) -> &'a [Token<'b>] {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "(" => depth += 1,
            ")" if depth == 0 => return &tokens[..index],
            ")" => depth -= 1,
            _ => {}
        }
    }
    tokens
}

fn named(danger: Danger, tokens: &[Token]) -> Warning {
    const SKIPPED: &[&str] = &[
        "TABLE",
        "IF",
        "EXISTS",
        "ONLY",
        "INTO",
        "IGNORE",
        "LOW_PRIORITY",
        "QUICK",
        "OR",
        "ROLLBACK",
        "ABORT",
        "FAIL",
    ];
    let mut names = tokens.iter().skip_while(|token| token.is_any_word(SKIPPED));
    let mut warning = Warning::new(danger);
    let mut path = Vec::new();
    while let Some(token) = names.next()
        && token.is_name()
    {
        path.push(token.name());
        if names.next().is_none_or(|separator| separator.text != ".") {
            break;
        }
    }
    warning.object = path.pop();
    warning.schema = path.pop();
    warning
}

/// Whether the statement has a top-level `WHERE` that depends on the rows.
fn is_limited(tokens: &[Token]) -> bool {
    let at = (0..tokens.len()).find(|&at| tokens[at].is_word("WHERE") && depth_at(tokens, at) == 0);
    let Some(at) = at else { return false };
    let condition = &tokens[at + 1..];
    let end = (0..condition.len())
        .find(|&at| {
            condition[at].is_any_word(&["RETURNING", "ORDER", "LIMIT"])
                && depth_at(condition, at) == 0
        })
        .unwrap_or(condition.len());
    limits(&condition[..end])
}

/// Whether a condition can leave a row out: each side of its `OR`s compares something of the
/// row with something else than itself.
fn limits(condition: &[Token]) -> bool {
    let mut parts = Vec::new();
    let mut start = 0;
    for at in 0..condition.len() {
        if condition[at].is_word("OR") && depth_at(condition, at) == 0 {
            parts.push(&condition[start..at]);
            start = at + 1;
        }
    }
    parts.push(&condition[start..]);
    parts.into_iter().all(|part| {
        if let [open, inner @ .., close] = part
            && open.text == "("
            && close.text == ")"
            && enclosed(&part[1..]).len() == inner.len()
        {
            return limits(inner);
        }
        const CONSTANT: &[&str] = &[
            "TRUE", "FALSE", "NULL", "NOT", "AND", "IS", "IN", "LIKE", "ILIKE", "BETWEEN",
            "DISTINCT", "FROM", "EXISTS", "SELECT", "CAST", "AS",
        ];
        let compares_itself = |side: &[Token]| {
            side.iter()
                .position(|token| matches!(token.text, "=" | ">=" | "<="))
                .is_some_and(|at| {
                    let (left, right) = (&side[..at], &side[at + 1..]);
                    !left.is_empty()
                        && left
                            .iter()
                            .map(|token| token.text)
                            .eq(right.iter().map(|token| token.text))
                })
        };
        let mut start = 0;
        let mut sides = Vec::new();
        for at in 0..part.len() {
            if part[at].is_word("AND") && depth_at(part, at) == 0 {
                sides.push(&part[start..at]);
                start = at + 1;
            }
        }
        sides.push(&part[start..]);
        sides.into_iter().any(|side| {
            side.iter().any(|token| {
                matches!(token.kind, TokenKind::Quoted | TokenKind::Parameter)
                    || token.kind == TokenKind::Word && !token.is_any_word(CONSTANT)
            }) && !compares_itself(side)
        })
    })
}

/// Whether the statement sets a password, so that it is kept out of the history.
pub fn holds_password(text: &str, driver: DbDriver) -> bool {
    let lexed = lex(text, driver);
    let has_literal = lexed
        .tokens
        .iter()
        .any(|token| token.kind == TokenKind::String);
    has_literal
        && lexed.tokens.iter().any(|token| {
            token.kind == TokenKind::Word
                && [
                    "password",
                    "passwd",
                    "identified",
                    "secret",
                    "pgp_sym",
                    "dblink",
                ]
                .iter()
                .any(|word| token.text.to_ascii_lowercase().contains(word))
        })
        || lexed.tokens.iter().any(|token| {
            token.kind == TokenKind::String && {
                let text = token.text.to_ascii_lowercase();
                text.contains("password=")
                    || text.contains("password ")
                    || crate::source::has_url_password(&text)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn danger(text: &str) -> Option<Danger> {
        warning(text, DbDriver::Postgres).map(|warning| warning.danger)
    }

    #[test]
    fn queries_that_only_read() {
        for text in [
            "SELECT * FROM t",
            "with x as (select 1) select * from x",
            "VALUES (1), (2)",
            "show tables",
            "(select 1) union (select 2)",
            "select replace(a, 'x', 'y') from t;",
        ] {
            assert!(is_read_only_query(text, DbDriver::Postgres), "{text}");
        }
        for text in [
            "DELETE FROM t RETURNING *",
            "UPDATE t SET a = 1 RETURNING a",
            "INSERT INTO t VALUES (1) RETURNING id",
            "with d as (delete from t returning *) select * from d",
            "select * into t2 from t",
            "select * from t for update",
            "select nextval('s')",
            "select 1; drop table t",
            "explain analyze delete from t",
            "select set_config('transaction_read_only', 'off', false)",
            "SET default_transaction_read_only = off",
            "BEGIN READ WRITE",
            "COPY t TO PROGRAM 'x'",
            "",
        ] {
            assert!(!is_read_only_query(text, DbDriver::Postgres), "{text}");
        }
        assert!(!is_read_only_query(
            "SELECT 1 /*! INTO OUTFILE '/tmp/x' */",
            DbDriver::Mysql
        ));
        assert!(!is_read_only_query(
            "REPLACE INTO t VALUES (1)",
            DbDriver::Mysql
        ));
        for (text, reads) in [
            ("PRAGMA table_info(users)", true),
            ("PRAGMA main.user_version", true),
            ("PRAGMA user_version = 3", false),
            ("PRAGMA journal_mode(delete)", false),
            ("PRAGMA optimize", false),
        ] {
            assert_eq!(is_read_only_query(text, DbDriver::Sqlite), reads, "{text}");
        }
    }

    #[test]
    fn changes_without_a_condition_ask() {
        for text in [
            "DELETE FROM t",
            "delete from t returning *",
            "(DELETE FROM t)",
            "EXPLAIN ANALYZE DELETE FROM t",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "WITH x AS (SELECT 1) DELETE FROM t",
            "/* cleanup */ DELETE FROM t -- all of it",
            "DELETE FROM t WHERE 1=1",
            "DELETE FROM t WHERE TRUE",
            "DELETE FROM t WHERE (1 = 1)",
            "DELETE FROM t WHERE id = 5 OR 1 = 1",
            "DELETE FROM t WHERE (id = 5 OR (true))",
            "DELETE FROM t WHERE id = id",
            "DELETE FROM t WHERE id = id AND 1 = 1",
            "MERGE INTO t USING u ON 1=1 WHEN MATCHED THEN DELETE",
            "DO $$ BEGIN DELETE FROM t; END $$",
        ] {
            assert_eq!(danger(text), Some(Danger::DeletesAllRows), "{text}");
        }
        for text in [
            "UPDATE t SET a = 1",
            "update t set a = (select max(b) from u where u.id = 3)",
            r"UPDATE t SET a = E'it\'s WHERE x'",
            r"UPDATE t SET a = E'\' WHERE id = 1 --'",
            "EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1",
        ] {
            assert_eq!(danger(text), Some(Danger::UpdatesAllRows), "{text}");
        }
        for text in [
            "DELETE FROM t WHERE id = 1",
            "DELETE FROM t WHERE 1 = 1 AND id = 3",
            "delete from t where x between 1 and 2",
            "update t set a = 1 where current of c",
            "DELETE FROM t USING u WHERE t.id = u.id",
            "SELECT * FROM t",
            "SELECT * FROM t FOR UPDATE",
            "INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 1",
            "CREATE RULE r AS ON DELETE TO t DO INSTEAD NOTHING",
            "CREATE TABLE u (id int REFERENCES t ON DELETE CASCADE)",
            "-- DELETE FROM t\nSELECT 1",
            "SELECT 'DELETE FROM t'",
            "EXPLAIN DELETE FROM t",
            "MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE",
            "MERGE INTO t USING u ON 1=1 WHEN NOT MATCHED THEN INSERT VALUES (1)",
        ] {
            assert_eq!(danger(text), None, "{text}");
        }
        assert_eq!(
            warning("UPDATE t SET a = 5--1 WHERE id = 3", DbDriver::Mysql),
            None
        );
        for (driver, text) in [
            (DbDriver::Mysql, r#"UPDATE t SET a = "say \"hi\" WHERE x""#),
            (DbDriver::Sqlite, "UPDATE [it's] SET [where] = 1"),
            (DbDriver::Sqlite, "UPDATE t SET `where` = 1"),
        ] {
            assert_eq!(
                warning(text, driver).map(|warning| warning.danger),
                Some(Danger::UpdatesAllRows),
                "{text}"
            );
        }
    }

    #[test]
    fn every_drop_and_truncate_asks() {
        for text in ["TRUNCATE TABLE t", "truncate t, u cascade"] {
            assert_eq!(danger(text), Some(Danger::Truncates), "{text}");
        }
        for text in [
            "DROP TABLE t",
            "drop table if exists t",
            "DROP TEMPORARY TABLE t",
            "DROP DATABASE app",
            "DROP SCHEMA s CASCADE",
            "DROP VIEW v",
            "DROP INDEX CONCURRENTLY i",
            "DROP FUNCTION f()",
            "DROP OWNED BY x",
            "DO $x$ BEGIN IF true THEN DROP TABLE t; END IF; END $x$",
        ] {
            assert_eq!(danger(text), Some(Danger::Drops), "{text}");
        }
        for text in [
            "ALTER TABLE t DROP COLUMN c",
            "alter table t drop c",
            "ALTER TABLE t ADD x int, DROP COLUMN IF EXISTS c",
            "ALTER TABLE t DROP PARTITION p0, p1",
            "alter table t truncate partition p0",
        ] {
            assert_eq!(danger(text), Some(Danger::DropsPart), "{text}");
        }
        for text in [
            "ALTER TABLE t DROP CONSTRAINT c",
            "ALTER TABLE t ALTER COLUMN c DROP DEFAULT",
            "ALTER TABLE t ALTER COLUMN c DROP NOT NULL",
            "ALTER TABLE t DROP PRIMARY KEY",
            "ALTER TABLE t ADD COLUMN c int",
            "ALTER INDEX i RENAME TO j",
        ] {
            assert_eq!(danger(text), None, "{text}");
        }
        assert_eq!(
            warning("/*!50000 DROP TABLE t */", DbDriver::Mysql).map(|warning| warning.danger),
            Some(Danger::Hidden)
        );
    }

    #[test]
    fn warnings_name_the_object() {
        let warning = |text| {
            let warning = warning(text, DbDriver::Postgres).unwrap();
            (
                warning.kind,
                warning.schema,
                warning.object.unwrap_or_default(),
            )
        };
        assert_eq!(
            warning("DELETE FROM public.\"Users\""),
            (None, Some("public".into()), "Users".into())
        );
        assert_eq!(warning("UPDATE ONLY t SET a = 1"), (None, None, "t".into()));
        assert_eq!(
            warning("DROP MATERIALIZED VIEW IF EXISTS a.b.c CASCADE"),
            (
                Some("materialized view".into()),
                Some("b".into()),
                "c".into()
            )
        );
        assert_eq!(warning("TRUNCATE TABLE ONLY t"), (None, None, "t".into()));
        assert_eq!(
            warning("ALTER TABLE s.t DROP COLUMN c"),
            (None, Some("s".into()), "t".into())
        );
    }

    #[test]
    fn statements_with_passwords() {
        for text in [
            "ALTER USER a PASSWORD 'x'",
            "CREATE USER a IDENTIFIED BY 'x'",
            "SET PASSWORD = 'x'",
            "SELECT * FROM x('host=h password=y')",
            "CREATE SUBSCRIPTION s CONNECTION 'postgres://u:p@h/d' PUBLICATION p",
        ] {
            assert!(holds_password(text, DbDriver::Postgres), "{text}");
        }
        for text in ["SELECT password FROM users", "SELECT 'https://a.example/b'"] {
            assert!(!holds_password(text, DbDriver::Postgres), "{text}");
        }
    }
}
