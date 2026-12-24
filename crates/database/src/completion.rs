//! What can be typed at the caret of a SQL console. It knows only the schemas, tables and
//! columns that were already read, and asks no server.

use crate::{
    DbDriver,
    lexer::{Lexed, Token, TokenKind, lex},
    split,
    sql::quote_ident,
};
use std::{cmp::Ordering, ops::Range};

/// The names read so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownNames {
    /// Where names without a schema are looked up.
    pub default_schema: Option<String>,
    pub schemas: Vec<KnownSchema>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownSchema {
    pub name: String,
    pub tables: Vec<KnownTable>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownTable {
    pub name: String,
    /// Name and data type; empty when the columns were not read.
    pub columns: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Column,
    Alias,
    Table,
    Schema,
    Keyword,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub label: String,
    /// The label, quoted when the dialect needs it.
    pub insert: String,
    pub kind: CandidateKind,
    /// The type of a column, the schema of a table.
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completions {
    /// The bytes that a candidate replaces.
    pub replace: Range<usize>,
    pub candidates: Vec<Candidate>,
}

const KEYWORDS: &[&str] = &[
    "ALL", "ALTER", "AND", "AS", "ASC", "BEGIN", "BETWEEN", "BY", "CASE", "COMMIT", "CREATE",
    "CROSS", "DELETE", "DESC", "DISTINCT", "DROP", "ELSE", "END", "EXISTS", "EXPLAIN", "FROM",
    "FULL", "GROUP", "HAVING", "IN", "INDEX", "INNER", "INSERT", "INTO", "IS", "JOIN", "LEFT",
    "LIKE", "LIMIT", "NOT", "NULL", "OFFSET", "ON", "OR", "ORDER", "OUTER", "RIGHT", "ROLLBACK",
    "SELECT", "SET", "TABLE", "THEN", "UNION", "UPDATE", "USING", "VALUES", "VIEW", "WHEN",
    "WHERE", "WITH",
];

/// Words that cannot be a name without quotes in one of the dialects, beside [`KEYWORDS`].
const RESERVED: &[&str] = &[
    "ANALYZE",
    "ANY",
    "ARRAY",
    "CHECK",
    "COLUMN",
    "CONSTRAINT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "DATABASE",
    "DEFAULT",
    "DESCRIBE",
    "FALSE",
    "FETCH",
    "FOR",
    "FOREIGN",
    "GRANT",
    "GROUPS",
    "KEY",
    "KEYS",
    "MATCH",
    "NATURAL",
    "PRIMARY",
    "RANGE",
    "RANK",
    "READ",
    "REFERENCES",
    "REPLACE",
    "RETURNING",
    "ROW",
    "ROWS",
    "SCHEMA",
    "SESSION_USER",
    "SOME",
    "SYSTEM",
    "TO",
    "TRIGGER",
    "TRUE",
    "UNIQUE",
    "USER",
    "WINDOW",
    "WRITE",
];

/// `name` as a statement writes it: quoted when the dialect would read it as something else.
pub fn written_name(name: &str, driver: DbDriver) -> String {
    let is_plain = name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        // PostgreSQL reads a name without quotes in lower case.
        && !(driver == DbDriver::Postgres && name.bytes().any(|byte| byte.is_ascii_uppercase()))
        && !KEYWORDS.iter().chain(RESERVED).any(|word| word.eq_ignore_ascii_case(name));
    if is_plain {
        name.to_owned()
    } else {
        quote_ident(driver, name)
    }
}

/// A table that a statement reads or changes.
#[derive(Debug, PartialEq, Eq)]
struct TableReference {
    schema: Option<String>,
    table: String,
    alias: Option<String>,
}

fn is_table_position(token: &Token) -> bool {
    token.is_any_word(&[
        "FROM",
        "JOIN",
        "INTO",
        "UPDATE",
        "TABLE",
        "DESCRIBE",
        "TRUNCATE",
        "REFERENCES",
    ])
}

fn table_references(lexed: &Lexed) -> Vec<TableReference> {
    let tokens = &lexed.tokens;
    let is_name = |index: usize| {
        tokens.get(index).is_some_and(|token| {
            token.kind == TokenKind::Quoted
                || token.kind == TokenKind::Word && !KEYWORDS.iter().any(|word| token.is_word(word))
        })
    };
    let is_text =
        |index: usize, text: &str| tokens.get(index).is_some_and(|token| token.text == text);
    let name = |index: usize| tokens.get(index).map(Token::name).unwrap_or_default();
    let mut references = Vec::new();
    for start in 0..tokens.len() {
        if !tokens.get(start).is_some_and(is_table_position) {
            continue;
        }
        let mut at = start + 1;
        loop {
            if !is_name(at) {
                break;
            }
            let mut schema = None;
            while is_text(at + 1, ".") && is_name(at + 2) {
                schema = Some(name(at));
                at += 2;
            }
            let table = name(at);
            at += 1;
            if tokens.get(at).is_some_and(|token| token.is_word("AS")) {
                at += 1;
            }
            let alias = is_name(at).then(|| name(at));
            if alias.is_some() {
                at += 1;
            }
            references.push(TableReference {
                schema,
                table,
                alias,
            });
            if !is_text(at, ",") {
                break;
            }
            at += 1;
        }
    }
    references
}

impl KnownNames {
    fn find(&self, schema: Option<&str>, table: &str) -> Option<&KnownTable> {
        let schemas = self
            .schemas
            .iter()
            .filter(|known| match (schema, &self.default_schema) {
                (Some(schema), _) => known.name.eq_ignore_ascii_case(schema),
                (None, Some(default)) => known.name == *default,
                (None, None) => true,
            });
        schemas
            .flat_map(|known| &known.tables)
            .find(|known| known.name.eq_ignore_ascii_case(table))
    }
}

/// What can stand at byte `offset` of `text`.
pub fn complete(text: &str, offset: usize, driver: DbDriver, names: &KnownNames) -> Completions {
    let nothing = Completions {
        replace: offset..offset,
        candidates: Vec::new(),
    };
    let Some(before) = text.get(..offset) else {
        return nothing;
    };
    let statement = split::statement_at(text, offset, driver);
    let (start, statement_text) = match &statement {
        Some(statement) if statement.from <= offset && offset <= statement.to => {
            (statement.from, statement.text.as_str())
        }
        _ => (offset, ""),
    };
    let Some(typed) = before.get(start..) else {
        return nothing;
    };
    let lexed_before = lex(typed, driver);
    if lexed_before
        .comments
        .last()
        .is_some_and(|comment| comment.is_open && comment.to == typed.len())
    {
        return nothing;
    }
    let mut tokens = lexed_before.tokens.as_slice();
    let mut prefix = String::new();
    let mut replace = offset..offset;
    if let Some((last, rest)) = tokens.split_last()
        && last.to == typed.len()
    {
        match last.kind {
            TokenKind::Word => prefix = last.text.to_owned(),
            TokenKind::Quoted if !last.is_closed() => prefix = last.name(),
            TokenKind::Punctuation => {}
            _ => return nothing,
        }
        if last.kind != TokenKind::Punctuation {
            replace.start = start + last.from;
            tokens = rest;
        }
    }
    let references = table_references(&lex(statement_text, driver));
    let mut candidates = Vec::new();
    let add_columns = |table: &KnownTable, candidates: &mut Vec<Candidate>| {
        candidates.extend(table.columns.iter().map(|(name, data_type)| Candidate {
            label: name.clone(),
            insert: written_name(name, driver),
            kind: CandidateKind::Column,
            detail: data_type.clone(),
        }));
    };
    let add_tables = |schema: &KnownSchema, candidates: &mut Vec<Candidate>| {
        candidates.extend(schema.tables.iter().map(|table| Candidate {
            label: table.name.clone(),
            insert: written_name(&table.name, driver),
            kind: CandidateKind::Table,
            detail: schema.name.clone(),
        }));
    };
    let before_dot = match tokens {
        [.., owner, dot] if dot.text == "." && owner.is_name() => Some(owner.name()),
        _ => None,
    };
    if let Some(owner) = before_dot {
        let schema = match tokens {
            [.., schema, dot, _, _] if dot.text == "." && schema.is_name() => Some(schema.name()),
            _ => None,
        };
        let reference = references.iter().find(|reference| {
            reference
                .alias
                .as_deref()
                .unwrap_or(&reference.table)
                .eq_ignore_ascii_case(&owner)
        });
        let table = match (&schema, reference) {
            (Some(schema), _) => names.find(Some(schema), &owner),
            (None, Some(reference)) => names.find(reference.schema.as_deref(), &reference.table),
            (None, None) => names.find(None, &owner),
        };
        if let Some(table) = table {
            add_columns(table, &mut candidates);
        }
        if schema.is_none()
            && let Some(schema) = names
                .schemas
                .iter()
                .find(|known| known.name.eq_ignore_ascii_case(&owner))
        {
            add_tables(schema, &mut candidates);
        }
    } else {
        let is_after_table_word = tokens.last().is_some_and(is_table_position) || {
            // `FROM a, |`
            tokens.last().is_some_and(|token| token.text == ",")
                && tokens
                    .iter()
                    .rev()
                    .find(|token| {
                        KEYWORDS.iter().any(|word| token.is_word(word)) && !token.is_word("AS")
                    })
                    .is_some_and(is_table_position)
        };
        if !is_after_table_word {
            for reference in &references {
                if let Some(table) = names.find(reference.schema.as_deref(), &reference.table) {
                    add_columns(table, &mut candidates);
                }
                if let Some(alias) = &reference.alias {
                    candidates.push(Candidate {
                        label: alias.clone(),
                        insert: written_name(alias, driver),
                        kind: CandidateKind::Alias,
                        detail: reference.table.clone(),
                    });
                }
            }
            candidates.extend(KEYWORDS.iter().map(|word| Candidate {
                label: (*word).to_owned(),
                insert: (*word).to_owned(),
                kind: CandidateKind::Keyword,
                detail: String::new(),
            }));
        }
        for schema in &names.schemas {
            if names
                .default_schema
                .as_ref()
                .is_none_or(|default| *default == schema.name)
            {
                add_tables(schema, &mut candidates);
            }
            candidates.push(Candidate {
                label: schema.name.clone(),
                insert: written_name(&schema.name, driver),
                kind: CandidateKind::Schema,
                detail: String::new(),
            });
        }
    }
    let prefix = prefix.to_lowercase();
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| {
        candidate.label.to_lowercase().contains(&prefix)
            && seen.insert((candidate.label.clone(), candidate.detail.clone()))
    });
    let starts_with = |candidate: &Candidate| candidate.label.to_lowercase().starts_with(&prefix);
    candidates.sort_by(
        |first, second| match (starts_with(first), starts_with(second)) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => Ordering::Equal,
        },
    );
    Completions {
        replace,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> KnownNames {
        let table = |name: &str, columns: &[&str]| KnownTable {
            name: name.into(),
            columns: columns
                .iter()
                .map(|column| ((*column).to_owned(), "text".to_owned()))
                .collect(),
        };
        KnownNames {
            default_schema: Some("public".into()),
            schemas: vec![
                KnownSchema {
                    name: "public".into(),
                    tables: vec![
                        table("users", &["id", "name", "Joined"]),
                        table("orders", &["id", "user_id"]),
                    ],
                },
                KnownSchema {
                    name: "audit".into(),
                    tables: vec![table("log", &["message"])],
                },
            ],
        }
    }

    /// The candidates at `|`, without keywords.
    fn at(text: &str) -> Vec<String> {
        let offset = text.find('|').unwrap();
        let completions = complete(&text.replace('|', ""), offset, DbDriver::Postgres, &names());
        completions
            .candidates
            .into_iter()
            .filter(|candidate| candidate.kind != CandidateKind::Keyword)
            .map(|candidate| candidate.insert)
            .collect()
    }

    #[test]
    fn tables_follow_from_and_columns_come_from_the_tables_of_the_statement() {
        assert_eq!(
            at("SELECT * FROM |"),
            ["users", "orders", "public", "audit"]
        );
        assert_eq!(at("SELECT * FROM us|"), ["users"]);
        assert_eq!(
            at("SELECT * FROM users u, |"),
            ["users", "orders", "public", "audit"]
        );
        assert_eq!(at("SELECT na| FROM users"), ["name"]);
        assert_eq!(
            at("SELECT u.| FROM users u JOIN orders o ON true"),
            ["id", "name", "\"Joined\""]
        );
        assert_eq!(
            at("SELECT * FROM users u JOIN orders AS o ON o.us|"),
            ["user_id"]
        );
        assert_eq!(at("SELECT * FROM audit.|"), ["log"]);
        assert_eq!(at("SELECT m| FROM audit.log"), ["message"]);
        assert_eq!(at("UPDATE users SET na|"), ["name"]);
    }

    #[test]
    fn statements_do_not_see_each_other_and_text_completes_nothing() {
        assert!(at("SELECT 1 FROM users; SELECT mess|").is_empty());
        assert!(at("SELECT 'na|' FROM users").is_empty());
        assert!(at("SELECT 1 -- na|").is_empty());
        assert!(at("SELECT 12|").is_empty());
    }

    #[test]
    fn the_typed_word_is_replaced_and_keywords_are_offered() {
        let completions = complete("é; sel", "é; sel".len(), DbDriver::Sqlite, &names());
        assert_eq!(completions.replace, "é; ".len().."é; sel".len());
        assert_eq!(
            completions
                .candidates
                .first()
                .map(|candidate| candidate.label.as_str()),
            Some("SELECT")
        );
        assert_eq!(complete("é", 1, DbDriver::Sqlite, &names()).candidates, []);
    }

    #[test]
    fn names_are_quoted_when_they_must_be() {
        for (name, driver, expected) in [
            ("users", DbDriver::Postgres, "users"),
            ("Users", DbDriver::Postgres, "\"Users\""),
            ("Users", DbDriver::Mysql, "Users"),
            ("order", DbDriver::Mysql, "`order`"),
            ("a b", DbDriver::Sqlite, "\"a b\""),
            ("1st", DbDriver::Sqlite, "\"1st\""),
        ] {
            assert_eq!(written_name(name, driver), expected);
        }
    }
}
