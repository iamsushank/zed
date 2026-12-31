//! SQL text generation per dialect: quoting, introspection queries, table
//! pages and row edits. Pure functions, so they are unit-tested without a server.

use crate::{DbDriver, DbObjectKind, DbTableKind, Error, Result};

pub fn quote_ident(driver: DbDriver, name: &str) -> String {
    match driver {
        DbDriver::Mysql => format!("`{}`", name.replace('`', "``")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

pub fn quote_literal(driver: DbDriver, value: &str) -> String {
    let quoted = value.replace('\'', "''");
    if !value.contains('\\') || driver == DbDriver::Sqlite {
        return format!("'{quoted}'");
    }
    let escaped = quoted.replace('\\', "\\\\");
    match driver {
        // Reads the same whatever `standard_conforming_strings` is on the server.
        DbDriver::Postgres => format!("E'{escaped}'"),
        _ => format!("'{escaped}'"),
    }
}

pub fn qualified(driver: DbDriver, schema: &str, table: &str) -> String {
    if schema.is_empty() {
        quote_ident(driver, table)
    } else {
        format!(
            "{}.{}",
            quote_ident(driver, schema),
            quote_ident(driver, table)
        )
    }
}

pub fn schemas(driver: DbDriver, system: bool) -> &'static str {
    match driver {
        DbDriver::Sqlite => {
            "SELECT name FROM pragma_database_list WHERE name <> 'temp' ORDER BY seq"
        }
        // `information_schema.schemata` lists only owned schemas before PostgreSQL 10 (and on servers
        // built on such a core): a read-only account would see none. Any schema it may use is listed.
        DbDriver::Postgres if system => {
            "SELECT nspname FROM pg_catalog.pg_namespace \
             WHERE nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp%' \
             AND has_schema_privilege(nspname, 'USAGE') ORDER BY 1"
        }
        DbDriver::Mysql if system => {
            "SELECT schema_name FROM information_schema.schemata ORDER BY 1"
        }
        DbDriver::Postgres => {
            "SELECT nspname FROM pg_catalog.pg_namespace \
             WHERE nspname NOT IN ('pg_catalog', 'information_schema') \
             AND nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp%' \
             AND has_schema_privilege(nspname, 'USAGE') ORDER BY 1"
        }
        DbDriver::Mysql => {
            "SELECT schema_name FROM information_schema.schemata \
             WHERE schema_name NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys') ORDER BY 1"
        }
    }
}

/// Rows: `name, kind, comment` where kind is `table`, `view` or `materialized view`.
pub fn tables(driver: DbDriver, schema: &str) -> String {
    match driver {
        DbDriver::Sqlite => format!(
            "SELECT name, type, NULL FROM {}.sqlite_master WHERE type IN ('table', 'view') \
             AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
            quote_ident(driver, schema)
        ),
        DbDriver::Postgres => format!(
            "SELECT c.relname, CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' ELSE 'table' END, \
             obj_description(c.oid, 'pg_class') \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = {} AND c.relkind IN ('r', 'v', 'm', 'p', 'f') ORDER BY 1",
            quote_literal(driver, schema)
        ),
        DbDriver::Mysql => format!(
            "SELECT table_name, CASE WHEN table_type LIKE '%VIEW%' THEN 'view' ELSE 'table' END, \
             CASE WHEN table_type LIKE '%VIEW%' THEN NULL ELSE NULLIF(table_comment, '') END \
             FROM information_schema.tables WHERE table_schema = {} ORDER BY 1",
            quote_literal(driver, schema)
        ),
    }
}

/// Rows: `name, type, nullable (YES/NO or 0/1), default, is_pk (0/1)`, and the column's
/// comment on the engines that keep one (PostgreSQL, MySQL).
///
/// PostgreSQL's types come from `format_type`, as edits cast values to them: `information_schema`
/// only says `ARRAY` or `USER-DEFINED` for some, and leaves out materialized views.
pub fn columns(driver: DbDriver, schema: &str, table: &str) -> String {
    let (s, t) = (quote_literal(driver, schema), quote_literal(driver, table));
    match driver {
        DbDriver::Sqlite => format!(
            "SELECT name, type, CASE WHEN \"notnull\" = 0 THEN 'YES' ELSE 'NO' END, dflt_value, \
             CASE WHEN pk > 0 THEN 1 ELSE 0 END FROM pragma_table_info({t}, {s}) ORDER BY cid"
        ),
        DbDriver::Postgres => format!(
            "SELECT a.attname, format_type(a.atttypid, a.atttypmod), CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END, \
             CASE WHEN COALESCE(a.attgenerated::text, '') = '' THEN pg_get_expr(d.adbin, d.adrelid) END, \
             CASE WHEN EXISTS (SELECT 1 FROM pg_constraint con WHERE con.conrelid = a.attrelid AND con.contype = 'p' \
               AND a.attnum = ANY (con.conkey)) THEN 1 ELSE 0 END, col_description(a.attrelid, a.attnum) \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE n.nspname = {s} AND c.relname = {t} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
        ),
        DbDriver::Mysql => format!(
            "SELECT column_name, column_type, is_nullable, column_default, \
             CASE WHEN column_key = 'PRI' THEN 1 ELSE 0 END, column_comment \
             FROM information_schema.columns WHERE table_schema = {s} AND table_name = {t} \
             ORDER BY ordinal_position"
        ),
    }
}

/// Rows: `index name, unique (0/1), column, key` (one row per indexed column, in order); `key` is
/// `p` for the primary key's index, `u` for a unique constraint's, NULL otherwise.
// Key columns are paired from one series up to `max_index_keys` (the server's INDEX_MAX_KEYS, the
// most columns an index or key has): unlike a series per catalog row, it lets the planner find the
// table's rows through the catalog's index first.
pub fn indexes(driver: DbDriver, schema: &str, table: &str) -> String {
    let (s, t) = (quote_literal(driver, schema), quote_literal(driver, table));
    match driver {
        DbDriver::Sqlite => format!(
            "SELECT il.name, il.\"unique\", ii.name, CASE il.origin WHEN 'pk' THEN 'p' WHEN 'u' THEN 'u' END \
             FROM pragma_index_list({t}, {s}) il \
             JOIN pragma_index_info(il.name, {s}) ii ORDER BY il.name, ii.seqno"
        ),
        DbDriver::Postgres => format!(
            "SELECT i.relname, CASE WHEN ix.indisunique THEN 1 ELSE 0 END, \
             COALESCE(a.attname, pg_get_indexdef(ix.indexrelid, k.ord + 1, true)), \
             CASE WHEN ix.indisprimary THEN 'p' WHEN EXISTS (SELECT 1 FROM pg_constraint con \
             WHERE con.conindid = ix.indexrelid AND con.conrelid = ix.indrelid AND con.contype = 'u') THEN 'u' END \
             FROM pg_index ix JOIN pg_class t ON t.oid = ix.indrelid JOIN pg_class i ON i.oid = ix.indexrelid \
             JOIN pg_namespace n ON n.oid = t.relnamespace \
             JOIN generate_series(0, current_setting('max_index_keys')::int - 1) AS k(ord) ON k.ord < ix.indnatts \
             LEFT JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = ix.indkey[k.ord] AND a.attnum <> 0 \
             WHERE n.nspname = {s} AND t.relname = {t} ORDER BY i.relname, k.ord"
        ),
        DbDriver::Mysql => format!(
            "SELECT index_name, CASE WHEN non_unique = 0 THEN 1 ELSE 0 END, COALESCE(column_name, '(expression)'), \
             CASE WHEN index_name = 'PRIMARY' THEN 'p' WHEN non_unique = 0 THEN 'u' END \
             FROM information_schema.statistics WHERE table_schema = {s} AND table_name = {t} \
             ORDER BY index_name, seq_in_index"
        ),
    }
}

/// Rows: `schema, table, constraint, column, ref schema, ref table, ref column` (one row per
/// column pair, in key order). SQLite leaves the ref column NULL when the key references the
/// primary key implicitly.
pub fn table_foreign_keys(driver: DbDriver, schema: &str, table: &str) -> String {
    let (s, t) = (quote_literal(driver, schema), quote_literal(driver, table));
    match driver {
        DbDriver::Sqlite => format!(
            "SELECT {s}, {t}, f.id, f.\"from\", {s}, f.\"table\", f.\"to\" FROM pragma_foreign_key_list({t}, {s}) f ORDER BY f.id, f.seq"
        ),
        DbDriver::Postgres => format!(
            "SELECT sn.nspname, sc.relname, con.conname, sa.attname, tn.nspname, tc.relname, ta.attname FROM pg_constraint con JOIN pg_class sc ON sc.oid = con.conrelid JOIN pg_namespace sn ON sn.oid = sc.relnamespace JOIN pg_class tc ON tc.oid = con.confrelid JOIN pg_namespace tn ON tn.oid = tc.relnamespace JOIN generate_series(1, current_setting('max_index_keys')::int) AS k(ord) ON k.ord <= array_upper(con.conkey, 1) JOIN pg_attribute sa ON sa.attrelid = sc.oid AND sa.attnum = con.conkey[k.ord] JOIN pg_attribute ta ON ta.attrelid = tc.oid AND ta.attnum = con.confkey[k.ord] WHERE con.contype = 'f' AND sn.nspname = {s} AND sc.relname = {t} ORDER BY 3, k.ord"
        ),
        DbDriver::Mysql => format!(
            "SELECT table_schema, table_name, constraint_name, column_name, referenced_table_schema, referenced_table_name, referenced_column_name FROM information_schema.key_column_usage WHERE referenced_table_name IS NOT NULL AND table_schema = {s} AND table_name = {t} ORDER BY constraint_name, ordinal_position"
        ),
    }
}

/// The schema unqualified names resolve to (`None`: always `main`).
pub fn current_schema(driver: DbDriver) -> Option<&'static str> {
    match driver {
        DbDriver::Sqlite => None,
        DbDriver::Postgres => Some("SELECT current_schema()"),
        DbDriver::Mysql => Some("SELECT DATABASE()"),
    }
}

/// The statement that makes unqualified names resolve in `schema` on the
/// connection that runs it (`None`: SQLite has no schema to switch).
pub fn use_schema(driver: DbDriver, schema: &str) -> Option<String> {
    match driver {
        DbDriver::Sqlite => None,
        DbDriver::Postgres => Some(format!(
            "SET search_path TO {}",
            quote_ident(driver, schema)
        )),
        DbDriver::Mysql => Some(format!("USE {}", quote_ident(driver, schema))),
    }
}

/// Something of a schema that the menus rename or drop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbObject {
    Table {
        name: String,
        kind: DbTableKind,
    },
    /// `arguments` tells the overloads of a routine apart in PostgreSQL.
    Other {
        name: String,
        kind: DbObjectKind,
        arguments: String,
    },
    Index {
        table: String,
        name: String,
    },
    Trigger {
        table: String,
        name: String,
    },
}

impl DbObject {
    pub fn name(&self) -> &str {
        match self {
            Self::Table { name, .. }
            | Self::Other { name, .. }
            | Self::Index { name, .. }
            | Self::Trigger { name, .. } => name,
        }
    }

    /// `table`, `materialized view`, …
    pub fn kind(&self) -> String {
        match self {
            Self::Table { kind, .. } => kind.keyword().to_lowercase(),
            Self::Other { kind, .. } => kind.keyword().to_lowercase(),
            Self::Index { .. } => "index".into(),
            Self::Trigger { .. } => "trigger".into(),
        }
    }
}

/// `None` when the database has no statement for it.
pub fn rename_statement(
    driver: DbDriver,
    schema: &str,
    object: &DbObject,
    to: &str,
) -> Option<String> {
    let DbObject::Table { name, kind } = object else {
        return None;
    };
    let from = qualified(driver, schema, name);
    match driver {
        DbDriver::Mysql => Some(format!(
            "RENAME TABLE {from} TO {}",
            qualified(driver, schema, to)
        )),
        DbDriver::Sqlite if *kind != DbTableKind::Table => None,
        DbDriver::Postgres | DbDriver::Sqlite => Some(format!(
            "ALTER {} {from} RENAME TO {}",
            kind.keyword(),
            quote_ident(driver, to)
        )),
    }
}

/// Without CASCADE: what depends on the object makes the server refuse.
pub fn drop_statement(driver: DbDriver, schema: &str, object: &DbObject) -> String {
    let target = qualified(driver, schema, object.name());
    match object {
        DbObject::Table { kind, .. } => format!("DROP {} {target}", kind.keyword()),
        DbObject::Other {
            kind, arguments, ..
        } => {
            let is_routine = matches!(kind, DbObjectKind::Function | DbObjectKind::Procedure);
            let arguments = if driver == DbDriver::Postgres && is_routine {
                format!("({arguments})")
            } else {
                String::new()
            };
            format!("DROP {} {target}{arguments}", kind.keyword())
        }
        DbObject::Index { table, name } if driver == DbDriver::Mysql => {
            format!(
                "DROP INDEX {} ON {}",
                quote_ident(driver, name),
                qualified(driver, schema, table)
            )
        }
        DbObject::Index { .. } => format!("DROP INDEX {target}"),
        DbObject::Trigger { table, name } if driver == DbDriver::Postgres => {
            format!(
                "DROP TRIGGER {} ON {}",
                quote_ident(driver, name),
                qualified(driver, schema, table)
            )
        }
        DbObject::Trigger { .. } => format!("DROP TRIGGER {target}"),
    }
}

/// Deletes all rows. SQLite has no TRUNCATE.
pub fn truncate_statement(driver: DbDriver, schema: &str, table: &str) -> String {
    let target = qualified(driver, schema, table);
    match driver {
        DbDriver::Sqlite => format!("DELETE FROM {target}"),
        DbDriver::Postgres | DbDriver::Mysql => format!("TRUNCATE TABLE {target}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub column: String,
    pub descending: bool,
}

/// The condition typed above a table's rows, without its optional `WHERE`. It is SQL the user
/// writes, so it is checked to be one expression that cannot end the statement around it.
fn filter_condition(driver: DbDriver, filter: &str) -> Result<Option<&str>> {
    let filter = filter.trim();
    let condition = match filter.get(..5) {
        Some(word)
            if word.eq_ignore_ascii_case("where")
                && filter[5..].starts_with(char::is_whitespace) =>
        {
            filter[5..].trim()
        }
        _ => filter,
    };
    if condition.is_empty() {
        return Ok(None);
    }
    let lexed = crate::lexer::lex(condition, driver);
    if !lexed.comments.is_empty() {
        return Err(Error::invalid("The filter cannot contain comments"));
    }
    let mut depth = 0usize;
    for token in &lexed.tokens {
        match token.text {
            ";" => {
                return Err(Error::invalid(
                    "The filter must be one condition, without \";\"",
                ));
            }
            "(" => depth += 1,
            ")" => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| Error::invalid("The filter has a \")\" without its \"(\""))?;
            }
            _ if !token.is_closed() => {
                return Err(Error::invalid("The filter has a quote that is not closed"));
            }
            _ => {}
        }
    }
    if depth > 0 {
        return Err(Error::invalid("The filter has a \"(\" without its \")\""));
    }
    Ok(Some(condition))
}

/// One page of a table: `limit + 1` rows so the caller knows whether more exist.
pub fn table_page(
    driver: DbDriver,
    schema: &str,
    table: &str,
    filter: Option<&str>,
    sort: &[SortKey],
    offset: u64,
    limit: u64,
) -> Result<String> {
    let mut sql = format!("SELECT * FROM {}", qualified(driver, schema, table));
    if let Some(condition) = filter
        .map(|filter| filter_condition(driver, filter))
        .transpose()?
        .flatten()
    {
        sql.push_str(&format!(" WHERE ({condition})"));
    }
    if !sort.is_empty() {
        let keys: Vec<String> = sort
            .iter()
            .map(|key| {
                format!(
                    "{}{}",
                    quote_ident(driver, &key.column),
                    if key.descending { " DESC" } else { "" }
                )
            })
            .collect();
        sql.push_str(&format!(" ORDER BY {}", keys.join(", ")));
    }
    sql.push_str(&format!(
        " LIMIT {} OFFSET {offset}",
        limit.saturating_add(1)
    ));
    Ok(sql)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellValue {
    pub column: String,
    /// `None` is SQL NULL.
    pub value: Option<String>,
}

/// A pending change of the table editor. `key` identifies the row: its primary
/// key columns with their original values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbRowEdit {
    Update {
        key: Vec<CellValue>,
        values: Vec<CellValue>,
    },
    Insert {
        values: Vec<CellValue>,
    },
    Delete {
        key: Vec<CellValue>,
    },
}

/// Whether a column of type `data_type` (as [`columns`] lists it) holds bytes that the grid
/// shows as `0x…` hex. PostgreSQL shows `bytea` as its own `\x…` input text.
pub fn binary_column(driver: DbDriver, data_type: &str) -> bool {
    let t = data_type.to_ascii_lowercase();
    match driver {
        DbDriver::Sqlite => t.contains("blob"),
        DbDriver::Mysql => t.contains("blob") || t.contains("binary") || is_mysql_bit(&t),
        _ => false,
    }
}

fn is_mysql_bit(data_type: &str) -> bool {
    data_type
        .get(..3)
        .is_some_and(|name| name.eq_ignore_ascii_case("bit"))
}

/// A value sent beside a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundValue {
    Text(String),
    Bytes(Vec<u8>),
}

pub(crate) fn hex_digits(value: &str) -> Option<&str> {
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))?;
    (digits.len() % 2 == 0 && digits.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(digits)
}

fn is_binary(column: &str, binary: &[String]) -> bool {
    binary.iter().any(|name| name.eq_ignore_ascii_case(column))
}

/// The literal of `value` for a column: the bytes of a `0x…` hex value in a binary column, else text.
fn column_literal(driver: DbDriver, column: &str, value: &str, binary: &[String]) -> String {
    match hex_digits(value) {
        Some(digits) if is_binary(column, binary) => format!("X'{digits}'"),
        _ => quote_literal(driver, value),
    }
}

fn write_edit(
    driver: DbDriver,
    schema: &str,
    table: &str,
    edit: &DbRowEdit,
    mut write_value: impl FnMut(&str, &str) -> String,
) -> Result<String> {
    let target = qualified(driver, schema, table);
    let where_key = |key: &[CellValue], write_value: &mut dyn FnMut(&str, &str) -> String| {
        key.iter()
            .map(|cell| match &cell.value {
                Some(value) => {
                    format!(
                        "{} = {}",
                        quote_ident(driver, &cell.column),
                        write_value(&cell.column, value)
                    )
                }
                None => format!("{} IS NULL", quote_ident(driver, &cell.column)),
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    let literal =
        |cell: &CellValue, write_value: &mut dyn FnMut(&str, &str) -> String| match &cell.value {
            Some(value) => write_value(&cell.column, value),
            None => "NULL".to_owned(),
        };
    match edit {
        DbRowEdit::Update { key, values } => {
            if key.is_empty() {
                return Err(Error::invalid(
                    "Rows can only be updated in tables with a primary key",
                ));
            }
            if values.is_empty() {
                return Err(Error::invalid("There is nothing to update"));
            }
            let assignments: Vec<String> = values
                .iter()
                .map(|cell| {
                    format!(
                        "{} = {}",
                        quote_ident(driver, &cell.column),
                        literal(cell, &mut write_value)
                    )
                })
                .collect();
            Ok(format!(
                "UPDATE {target} SET {} WHERE {}",
                assignments.join(", "),
                where_key(key, &mut write_value)
            ))
        }
        DbRowEdit::Insert { values } => {
            if values.is_empty() {
                return Ok(match driver {
                    DbDriver::Mysql => format!("INSERT INTO {target} () VALUES ()"),
                    DbDriver::Sqlite | DbDriver::Postgres => {
                        format!("INSERT INTO {target} DEFAULT VALUES")
                    }
                });
            }
            let columns: Vec<String> = values
                .iter()
                .map(|cell| quote_ident(driver, &cell.column))
                .collect();
            let literals: Vec<String> = values
                .iter()
                .map(|cell| literal(cell, &mut write_value))
                .collect();
            Ok(format!(
                "INSERT INTO {target} ({}) VALUES ({})",
                columns.join(", "),
                literals.join(", ")
            ))
        }
        DbRowEdit::Delete { key } => {
            if key.is_empty() {
                return Err(Error::invalid(
                    "Rows can only be deleted in tables with a primary key",
                ));
            }
            Ok(format!(
                "DELETE FROM {target} WHERE {}",
                where_key(key, &mut write_value)
            ))
        }
    }
}

/// The text of `edit` for people to read: a preview, or a script to copy. What is run is
/// [`edit_command`], which sends the values beside the statement.
pub fn edit_statement(
    driver: DbDriver,
    schema: &str,
    table: &str,
    edit: &DbRowEdit,
    binary: &[String],
) -> Result<String> {
    write_edit(driver, schema, table, edit, |column, value| {
        column_literal(driver, column, value, binary)
    })
}

/// The statement for `edit` with a placeholder for each value, and the values. `types` holds the
/// data type of each column, as [`columns`] lists it.
pub fn edit_command(
    driver: DbDriver,
    schema: &str,
    table: &str,
    edit: &DbRowEdit,
    types: &[(String, String)],
) -> Result<(String, Vec<BoundValue>)> {
    let mut bound = Vec::new();
    let mut unknown = None;
    let sql = write_edit(driver, schema, table, edit, |column, value| {
        let data_type = types
            .iter()
            .find(|(name, _)| name == column)
            .map(|(_, data_type)| data_type.as_str());
        let Some(data_type) = data_type else {
            unknown.get_or_insert_with(|| column.to_owned());
            return String::new();
        };
        // A BIT column compares and stores numbers: bytes sent beside a statement are read as text.
        if driver == DbDriver::Mysql && is_mysql_bit(data_type) {
            let number = hex_digits(value).and_then(|digits| u64::from_str_radix(digits, 16).ok());
            bound.push(BoundValue::Text(
                number.map_or_else(|| value.to_owned(), |number| number.to_string()),
            ));
            return "CAST(? AS UNSIGNED)".to_owned();
        }
        let bytes = hex_digits(value)
            .filter(|_| binary_column(driver, data_type))
            .and_then(|digits| {
                (0..digits.len())
                    .step_by(2)
                    .map(|at| u8::from_str_radix(digits.get(at..at + 2)?, 16).ok())
                    .collect()
            });
        bound.push(match bytes {
            Some(bytes) => BoundValue::Bytes(bytes),
            None => BoundValue::Text(value.to_owned()),
        });
        match driver {
            DbDriver::Postgres => format!(
                "CAST(${} AS {})",
                bound.len(),
                postgres_cast_type(data_type)
            ),
            DbDriver::Mysql | DbDriver::Sqlite => "?".to_owned(),
        }
    })?;
    match unknown {
        Some(column) => Err(Error::invalid(format!(
            "The table has no column {column}. Refresh it and try again."
        ))),
        None => Ok((sql, bound)),
    }
}

/// `data_type` without its length: a cast to `varchar(3)` cuts a longer value without a word,
/// while storing a longer `varchar` in such a column is an error, as it should be.
fn postgres_cast_type(data_type: &str) -> String {
    if data_type.contains('"') {
        return data_type.to_owned();
    }
    let mut name = String::new();
    let mut depth = 0usize;
    for character in data_type.chars() {
        match character {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => name.push(character),
            _ => {}
        }
    }
    // Without a length, `character` and `bit` mean a single one.
    let (base, array) = name.split_at(name.find('[').unwrap_or(name.len()));
    match base {
        "character" => format!("bpchar{array}"),
        "bit" => format!("bit varying{array}"),
        _ => name,
    }
}

/// Rows: `sql` — the statements that created a SQLite table or view, then its indexes and triggers.
pub fn sqlite_ddl(schema: &str, name: &str) -> String {
    format!(
        "SELECT sql FROM {}.sqlite_master WHERE tbl_name = {} AND sql IS NOT NULL \
         ORDER BY CASE type WHEN 'index' THEN 1 WHEN 'trigger' THEN 2 ELSE 0 END, name",
        quote_ident(DbDriver::Sqlite, schema),
        quote_literal(DbDriver::Sqlite, name)
    )
}

/// Rows: `oid, relkind, owner, comment, persistence, partition key, parent schema, parent name, bound`.
pub fn postgres_relation(schema: &str, name: &str) -> String {
    format!(
        "SELECT c.oid::text, c.relkind::text, pg_get_userbyid(c.relowner), obj_description(c.oid, 'pg_class'), \
         c.relpersistence::text, pg_get_partkeydef(c.oid), pn.nspname, p.relname, pg_get_expr(c.relpartbound, c.oid) \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_inherits i ON i.inhrelid = c.oid AND c.relispartition \
         LEFT JOIN pg_class p ON p.oid = i.inhparent LEFT JOIN pg_namespace pn ON pn.oid = p.relnamespace \
         WHERE n.nspname = {} AND c.relname = {}",
        quote_literal(DbDriver::Postgres, schema),
        quote_literal(DbDriver::Postgres, name)
    )
}

/// Rows: `name, type, not null (0/1), expression, comment, identity, generated` of relation `oid`.
/// On a partition, the not-null flag and expression describe overrides of the parent column.
///
/// Read from `pg_attribute` with `format_type` rather than from `information_schema.columns`:
/// that view reports `character varying` without the length, `numeric` without the precision,
/// `ARRAY` for every array and `USER-DEFINED` for an enum, so a script built from it would not
/// recreate the table. It also lists only the columns the current role holds privileges on.
pub fn postgres_ddl_columns(oid: u32, partition: bool) -> String {
    // Generated clauses add their own parentheses. Keep the original deparser style for defaults.
    let pretty = "(a.attgenerated::text = 's') IS TRUE";
    let expression = format!("pg_get_expr(d.adbin, d.adrelid, {pretty})");
    let (not_null, expression, identity, parent_join) = if partition {
        let parent_expression = format!("pg_get_expr(pd.adbin, pd.adrelid, {pretty})");
        (
            "a.attnotnull AND NOT pa.attnotnull",
            format!(
                "CASE WHEN {expression} IS DISTINCT FROM {parent_expression} THEN COALESCE({expression}, 'NULL') END"
            ),
            "NULL",
            "JOIN pg_inherits i ON i.inhrelid = a.attrelid \
             JOIN pg_attribute pa ON pa.attrelid = i.inhparent AND pa.attname = a.attname AND NOT pa.attisdropped \
             LEFT JOIN pg_attrdef pd ON pd.adrelid = pa.attrelid AND pd.adnum = pa.attnum",
        )
    } else {
        ("a.attnotnull", expression, "a.attidentity::text", "")
    };
    format!(
        "SELECT a.attname, format_type(a.atttypid, a.atttypmod), CASE WHEN {not_null} THEN 1 ELSE 0 END, \
         {expression}, col_description(a.attrelid, a.attnum), {identity}, a.attgenerated::text FROM pg_attribute a \
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum {parent_join} \
         WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
    )
}

/// Rows: `name, definition` of the constraints of relation `oid` (primary key first).
pub fn postgres_ddl_constraints(oid: u32, partition: bool) -> String {
    let local = if partition {
        " AND conislocal AND coninhcount = 0"
    } else {
        ""
    };
    format!(
        "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint WHERE conrelid = {oid}{local} \
         ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'c' THEN 2 WHEN 'f' THEN 3 ELSE 4 END, conname"
    )
}

/// Rows: `CREATE INDEX …` of relation `oid`, except the indexes behind constraints.
pub fn postgres_ddl_indexes(oid: u32, partition: bool) -> String {
    let local = if partition {
        " AND NOT EXISTS (SELECT 1 FROM pg_inherits WHERE inhrelid = i.indexrelid)"
    } else {
        ""
    };
    format!(
        "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i WHERE i.indrelid = {oid} \
         AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid AND c.conrelid = i.indrelid){local} \
         ORDER BY 1"
    )
}

/// Rows: `grantee` (`PUBLIC` for everyone), privileges (`insert, select`), grantable (0/1) of
/// the privileges relation `oid` grants beyond its owner's. A relation whose ACL was never
/// changed (`relacl` null) grants none.
pub fn postgres_ddl_grants(oid: u32) -> String {
    format!(
        "SELECT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee) END, \
         string_agg(lower(a.privilege_type), ', ' ORDER BY a.privilege_type), \
         CASE WHEN a.is_grantable THEN 1 ELSE 0 END \
         FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a \
         WHERE c.oid = {oid} AND a.grantee <> c.relowner GROUP BY 1, 3 ORDER BY 1, 3"
    )
}

/// Rows: `CREATE TRIGGER …` of the user triggers of relation `oid`.
pub fn postgres_ddl_triggers(oid: u32, partition: bool) -> String {
    let local = if partition { " AND tgparentid = 0" } else { "" };
    format!(
        "SELECT pg_get_triggerdef(oid, true) FROM pg_trigger t WHERE tgrelid = {oid} AND NOT tgisinternal{local} \
         ORDER BY tgname"
    )
}

/// Rows: `name, timing, events` of the triggers of a table (SQLite: `name, sql`).
pub fn triggers(driver: DbDriver, schema: &str, table: &str) -> String {
    let (s, t) = (quote_literal(driver, schema), quote_literal(driver, table));
    match driver {
        DbDriver::Sqlite => format!(
            "SELECT name, sql FROM {}.sqlite_master WHERE type = 'trigger' AND tbl_name = {t} ORDER BY name",
            quote_ident(driver, schema)
        ),
        DbDriver::Postgres => format!(
            "SELECT t.tgname, CASE WHEN t.tgtype & 2 <> 0 THEN 'before' WHEN t.tgtype & 64 <> 0 THEN 'instead of' \
             ELSE 'after' END, concat_ws(' or ', CASE WHEN t.tgtype & 4 <> 0 THEN 'insert' END, \
             CASE WHEN t.tgtype & 16 <> 0 THEN 'update' END, CASE WHEN t.tgtype & 8 <> 0 THEN 'delete' END, \
             CASE WHEN t.tgtype & 32 <> 0 THEN 'truncate' END) \
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE NOT t.tgisinternal AND n.nspname = {s} AND c.relname = {t} ORDER BY 1"
        ),
        DbDriver::Mysql => format!(
            "SELECT trigger_name, lower(action_timing), lower(event_manipulation) FROM information_schema.triggers \
             WHERE event_object_schema = {s} AND event_object_table = {t} ORDER BY 1"
        ),
    }
}

/// `before`, `insert` of SQLite's `CREATE TRIGGER name BEFORE INSERT ON …` (its catalog keeps only the text).
pub fn sqlite_trigger_event(sql: &str) -> (String, String) {
    let upper = sql.to_ascii_uppercase();
    let words: Vec<&str> = upper.split_whitespace().collect();
    let timing = if words.contains(&"BEFORE") {
        "before"
    } else if words.windows(2).any(|w| w == ["INSTEAD", "OF"]) {
        "instead of"
    } else {
        "after"
    };
    let event = ["INSERT", "UPDATE", "DELETE"]
        .into_iter()
        .find(|e| words.contains(e))
        .unwrap_or_default();
    (timing.to_owned(), event.to_ascii_lowercase())
}

/// PostgreSQL catalog query `sql` of this module for servers whose catalog predates a column
/// it reads: PostgreSQL before 11 (`prokind`), and the servers built on an older PostgreSQL
/// (openGauss, GaussDB). `None` when it reads none.
pub fn postgres_legacy(sql: &str) -> Option<String> {
    let legacy = sql
        .replace(
            "CASE WHEN p.prokind = 'p' THEN 'procedure' ELSE 'function' END",
            "'function'",
        )
        .replace(
            "p.prokind IN ('f', 'p')",
            "NOT p.proisagg AND NOT p.proiswindow",
        )
        // Table access methods (PostgreSQL 12) and partitioned tables (10).
        .replace(" LEFT JOIN pg_am am ON am.oid = c.relam", "")
        .replace("am.amname", "NULL")
        .replace("pg_get_partkeydef(c.oid)", "NULL")
        .replace("c.relispartition", "false")
        .replace("pg_get_expr(c.relpartbound, c.oid)", "NULL")
        // These flags entered the catalog in different releases. Keep whichever ones exist.
        .replace("a.attidentity::text", "to_jsonb(a)->>'attidentity'")
        .replace("a.attgenerated::text", "to_jsonb(a)->>'attgenerated'")
        .replace(
            "tgparentid = 0",
            "COALESCE(to_jsonb(t)->>'tgparentid', '0') = '0'",
        )
        .replace("c.relkind IN ('r', 'p')", "c.relkind = 'r'");
    (legacy != sql).then_some(legacy)
}

/// Rows: `name, kind (function/procedure), arguments, result` of a schema's routines (none in SQLite).
pub fn routines(driver: DbDriver, schema: &str) -> Option<String> {
    let s = quote_literal(driver, schema);
    match driver {
        DbDriver::Sqlite => None,
        // Functions of extensions are left out, as in IDEA.
        DbDriver::Postgres => Some(format!(
            "SELECT p.proname, CASE WHEN p.prokind = 'p' THEN 'procedure' ELSE 'function' END, \
             pg_get_function_identity_arguments(p.oid), pg_get_function_result(p.oid) \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = {s} AND p.prokind IN ('f', 'p') \
             AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e') ORDER BY 1, 3"
        )),
        DbDriver::Mysql => Some(format!(
            "SELECT r.routine_name, lower(r.routine_type), \
             (SELECT GROUP_CONCAT(CONCAT(p.parameter_name, ' ', p.dtd_identifier) ORDER BY p.ordinal_position \
              SEPARATOR ', ') FROM information_schema.parameters p WHERE p.specific_schema = r.routine_schema \
              AND p.specific_name = r.specific_name AND p.ordinal_position > 0), r.dtd_identifier \
             FROM information_schema.routines r WHERE r.routine_schema = {s} ORDER BY 1"
        )),
    }
}

/// Rows: `name, data type` of a schema's sequences (PostgreSQL).
pub fn sequences(driver: DbDriver, schema: &str) -> Option<String> {
    match driver {
        DbDriver::Postgres => Some(format!(
            "SELECT sequence_name, data_type FROM information_schema.sequences WHERE sequence_schema = {} ORDER BY 1",
            quote_literal(driver, schema)
        )),
        _ => None,
    }
}

/// The statement reading the definition of a routine (a row per overload), trigger
/// or sequence, and the column that holds it.
pub fn object_ddl(
    driver: DbDriver,
    schema: &str,
    kind: crate::DbObjectKind,
    name: &str,
) -> Option<(String, usize)> {
    use crate::DbObjectKind as K;
    let (s, n) = (quote_literal(driver, schema), quote_literal(driver, name));
    let target = qualified(driver, schema, name);
    Some(match (driver, kind) {
        (DbDriver::Sqlite, K::Trigger) => (
            format!(
                "SELECT sql FROM {}.sqlite_master WHERE type = 'trigger' AND name = {n}",
                quote_ident(driver, schema)
            ),
            0,
        ),
        (DbDriver::Postgres, K::Function | K::Procedure) => (
            format!(
                "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
    \
             WHERE n.nspname = {s} AND p.proname = {n} ORDER BY pg_get_function_identity_arguments(p.oid)"
            ),
            0,
        ),
        (DbDriver::Postgres, K::Trigger) => (
            format!(
                "SELECT pg_get_triggerdef(t.oid, true) FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE NOT t.tgisinternal AND n.nspname = {s} AND t.tgname = {n}"
            ),
            0,
        ),
        (DbDriver::Postgres, K::Sequence) => (
            format!(
                "SELECT format(E'create sequence %s\\n    as %s\\n    increment by %s\\n    minvalue %s\\n    \
                 maxvalue %s\\n    start with %s%s', {}, data_type, increment_by, min_value, max_value, start_value, \
                 CASE WHEN cycle THEN E'\\n    cycle' ELSE '' END) \
                 FROM pg_sequences WHERE schemaname = {s} AND sequencename = {n}",
                quote_literal(driver, &target)
            ),
            0,
        ),
        (DbDriver::Mysql, K::Function) => (format!("SHOW CREATE FUNCTION {target}"), 2),
        (DbDriver::Mysql, K::Procedure) => (format!("SHOW CREATE PROCEDURE {target}"), 2),
        (DbDriver::Mysql, K::Trigger) => (format!("SHOW CREATE TRIGGER {target}"), 2),
        _ => return None,
    })
}

/// A column of [`postgres_table_ddl`].
pub struct DdlColumn {
    pub name: String,
    pub data_type: String,
    pub not_null: bool,
    pub value: Option<DdlColumnValue>,
    pub comment: Option<String>,
}

pub enum DdlColumnValue {
    Default(String),
    IdentityByDefault,
    IdentityAlways,
    GeneratedStored(String),
}

impl DdlColumnValue {
    pub fn from_catalog(
        identity: Option<&str>,
        generated: Option<&str>,
        expression: Option<String>,
    ) -> Option<Self> {
        match (identity, generated) {
            (Some("d"), _) => Some(Self::IdentityByDefault),
            (Some("a"), _) => Some(Self::IdentityAlways),
            (_, Some("s")) => expression.map(Self::GeneratedStored),
            (_, None | Some("")) => expression.map(Self::Default),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct DdlTableOptions {
    pub unlogged: bool,
    pub partition_key: Option<String>,
    pub partition: Option<DdlPartition>,
}

pub struct DdlPartition {
    pub parent_schema: String,
    pub parent_table: String,
    pub bound: String,
}

/// What [`postgres_table_ddl`] adds after `create table` so the script rebuilds the table.
#[derive(Default)]
pub struct DdlExtras {
    pub comment: Option<String>,
    pub owner: Option<String>,
    /// `grantee` (`PUBLIC` for everyone), privileges (`insert, select`), with grant option.
    pub grants: Vec<(String, String, bool)>,
    /// `CREATE TRIGGER …` statements.
    pub triggers: Vec<String>,
}

/// `create table` of a PostgreSQL table from its catalog (the server has no `SHOW CREATE`).
pub fn postgres_table_ddl(
    schema: &str,
    table: &str,
    columns: &[DdlColumn],
    constraints: &[(String, String)],
    indexes: &[String],
    options: &DdlTableOptions,
    extras: &DdlExtras,
) -> String {
    let d = DbDriver::Postgres;
    let partition = options.partition.as_ref();
    let mut items: Vec<String> = columns
        .iter()
        .filter(|c| partition.is_none() || c.not_null || c.value.is_some())
        .map(|c| {
            let mut s = format!("    {}", quote_ident(d, &c.name));
            if partition.is_none() {
                s.push(' ');
                s.push_str(&c.data_type);
            }
            match &c.value {
                Some(DdlColumnValue::Default(v)) => s.push_str(&format!(" default {v}")),
                Some(DdlColumnValue::IdentityByDefault) => {
                    s.push_str(" generated by default as identity")
                }
                Some(DdlColumnValue::IdentityAlways) => s.push_str(" generated always as identity"),
                Some(DdlColumnValue::GeneratedStored(v)) => {
                    s.push_str(&format!(" generated always as ({v}) stored"))
                }
                None => {}
            }
            if c.not_null
                && !matches!(
                    c.value,
                    Some(DdlColumnValue::IdentityByDefault | DdlColumnValue::IdentityAlways)
                )
            {
                s.push_str(" not null");
            }
            s
        })
        .collect();
    items.extend(
        constraints
            .iter()
            .map(|(name, def)| format!("    constraint {} {def}", quote_ident(d, name))),
    );
    let target = qualified(d, schema, table);
    let persistence = if options.unlogged { "unlogged " } else { "" };
    let mut out = format!("create {persistence}table {target}");
    if let Some(partition) = partition {
        let parent = qualified(d, &partition.parent_schema, &partition.parent_table);
        out.push_str(&format!(" partition of {parent}"));
    }
    if partition.is_none() || !items.is_empty() {
        out.push_str(&format!("\n(\n{}\n)", items.join(",\n")));
    }
    if let Some(partition) = partition {
        out.push_str("\n    ");
        // pg_get_expr deparses bounds as keywords and constants. Preserve quoted constants,
        // including doubled quotes, while matching the casing of the generated DDL.
        for (i, part) in partition.bound.split('\'').enumerate() {
            if i != 0 {
                out.push('\'');
            }
            if i % 2 == 0 {
                out.push_str(&part.to_ascii_lowercase());
            } else {
                out.push_str(part);
            }
        }
    }
    if let Some(key) = &options.partition_key {
        let (method, expression) = key.split_at(key.find(' ').unwrap_or(key.len()));
        out.push_str(&format!(
            "\n    partition by {}{expression}",
            method.to_ascii_lowercase()
        ));
    }
    out.push_str(";\n");
    // The order a script runs in: comments, owner and privileges, then indexes and triggers.
    if let Some(comment) = &extras.comment {
        out.push_str(&format!(
            "\ncomment on table {target} is {};\n",
            quote_literal(d, comment)
        ));
    }
    for c in columns {
        if let Some(comment) = &c.comment {
            let column = format!("{target}.{}", quote_ident(d, &c.name));
            out.push_str(&format!(
                "\ncomment on column {column} is {};\n",
                quote_literal(d, comment)
            ));
        }
    }
    if let Some(owner) = &extras.owner {
        out.push_str(&format!(
            "\nalter table {target}\n    owner to {};\n",
            quote_ident(d, owner)
        ));
    }
    if !extras.grants.is_empty() {
        out.push('\n');
    }
    for (grantee, privileges, grantable) in &extras.grants {
        let to = if grantee == "PUBLIC" {
            "public".to_owned()
        } else {
            quote_ident(d, grantee)
        };
        let option = if *grantable { " with grant option" } else { "" };
        out.push_str(&format!(
            "grant {privileges} on {target} to {to}{option};\n"
        ));
    }
    for statement in indexes.iter().chain(&extras.triggers) {
        out.push_str(&format!(
            "\n{};\n",
            statement.trim_end().trim_end_matches(';')
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cv(c: &str, v: Option<&str>) -> CellValue {
        CellValue {
            column: c.into(),
            value: v.map(Into::into),
        }
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_ident(DbDriver::Postgres, "a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_ident(DbDriver::Mysql, "a`b"), "`a``b`");
        assert_eq!(quote_literal(DbDriver::Sqlite, "it's \\"), "'it''s \\'");
        assert_eq!(quote_literal(DbDriver::Mysql, "it's \\"), "'it''s \\\\'");
        assert_eq!(
            quote_literal(DbDriver::Postgres, "it's \\"),
            "E'it''s \\\\'"
        );
        assert_eq!(quote_literal(DbDriver::Postgres, "it's"), "'it''s'");
    }

    #[test]
    fn comments_are_read_where_the_engine_keeps_them() {
        assert!(columns(DbDriver::Postgres, "public", "t").contains("col_description("));
        assert!(columns(DbDriver::Mysql, "db", "t").contains("column_comment"));
        assert!(
            tables(DbDriver::Postgres, "public").contains("obj_description(c.oid, 'pg_class')")
        );
        assert!(tables(DbDriver::Mysql, "db").contains("table_comment"));
    }

    #[test]
    fn pages() {
        let sort = [SortKey {
            column: "id".into(),
            descending: true,
        }];
        assert_eq!(
            table_page(
                DbDriver::Postgres,
                "public",
                "users",
                Some("WHERE age > 3"),
                &sort,
                100,
                50
            )
            .unwrap(),
            "SELECT * FROM \"public\".\"users\" WHERE (age > 3) ORDER BY \"id\" DESC LIMIT 51 OFFSET 100"
        );
        assert_eq!(
            table_page(DbDriver::Mysql, "", "t", Some("  "), &[], 0, 10).unwrap(),
            "SELECT * FROM `t` LIMIT 11 OFFSET 0"
        );
        for filter in [
            "id = 1; DELETE FROM users",
            "id = 1;",
            "1 = 1 -- all",
            "1 = 1 /* all",
            "a) OR (b",
            "name = 'x",
        ] {
            assert!(
                table_page(DbDriver::Sqlite, "main", "users", Some(filter), &[], 0, 10).is_err(),
                "{filter}"
            );
        }
        assert_eq!(
            table_page(
                DbDriver::Sqlite,
                "main",
                "users",
                Some("name = 'a;b -- c'"),
                &[],
                0,
                10
            )
            .unwrap(),
            "SELECT * FROM \"main\".\"users\" WHERE (name = 'a;b -- c') LIMIT 11 OFFSET 0"
        );
    }

    #[test]
    fn edits() {
        let key = vec![cv("id", Some("1"))];
        assert_eq!(
            edit_statement(
                DbDriver::Sqlite,
                "main",
                "t",
                &DbRowEdit::Update {
                    key,
                    values: vec![cv("name", Some("O'Brien")), cv("note", None)]
                },
                &[]
            )
            .unwrap(),
            "UPDATE \"main\".\"t\" SET \"name\" = 'O''Brien', \"note\" = NULL WHERE \"id\" = '1'"
        );
        assert_eq!(
            edit_statement(
                DbDriver::Mysql,
                "db",
                "t",
                &DbRowEdit::Insert {
                    values: vec![cv("a", Some("x"))]
                },
                &[]
            )
            .unwrap(),
            "INSERT INTO `db`.`t` (`a`) VALUES ('x')"
        );
        assert_eq!(
            edit_statement(
                DbDriver::Postgres,
                "s",
                "t",
                &DbRowEdit::Delete {
                    key: vec![cv("k", None)]
                },
                &[]
            )
            .unwrap(),
            "DELETE FROM \"s\".\"t\" WHERE \"k\" IS NULL"
        );
        assert!(
            edit_statement(
                DbDriver::Postgres,
                "s",
                "t",
                &DbRowEdit::Delete { key: vec![] },
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn submitted_values_are_bound() {
        let types = [
            ("id".to_owned(), "integer".to_owned()),
            ("name".to_owned(), "character varying(3)".to_owned()),
            ("code".to_owned(), "character(2)[]".to_owned()),
        ];
        let edit = DbRowEdit::Update {
            key: vec![cv("id", Some("1"))],
            values: vec![cv("name", Some("'; DROP TABLE t --")), cv("code", None)],
        };
        let (sql, bound) = edit_command(DbDriver::Postgres, "s", "t", &edit, &types).unwrap();
        assert_eq!(
            sql,
            "UPDATE \"s\".\"t\" SET \"name\" = CAST($1 AS character varying), \"code\" = NULL WHERE \"id\" = CAST($2 AS integer)"
        );
        assert_eq!(
            bound,
            [
                BoundValue::Text("'; DROP TABLE t --".into()),
                BoundValue::Text("1".into())
            ]
        );
        let blob = [
            ("id".to_owned(), "varbinary(4)".to_owned()),
            ("note".to_owned(), "text".to_owned()),
        ];
        let insert = DbRowEdit::Insert {
            values: vec![cv("id", Some("0x0AFF")), cv("note", Some("0x0AFF"))],
        };
        let (sql, bound) = edit_command(DbDriver::Mysql, "db", "t", &insert, &blob).unwrap();
        assert_eq!(sql, "INSERT INTO `db`.`t` (`id`, `note`) VALUES (?, ?)");
        assert_eq!(
            bound,
            [
                BoundValue::Bytes(vec![10, 255]),
                BoundValue::Text("0x0AFF".into())
            ]
        );
        assert!(edit_command(DbDriver::Mysql, "db", "t", &insert, &types).is_err());

        let bit = DbRowEdit::Delete {
            key: vec![CellValue {
                column: "flags".into(),
                value: Some("0x0101".into()),
            }],
        };
        let types = [("flags".to_owned(), "bit(16)".to_owned())];
        assert_eq!(
            edit_command(DbDriver::Mysql, "db", "t", &bit, &types).unwrap(),
            (
                "DELETE FROM `db`.`t` WHERE `flags` = CAST(? AS UNSIGNED)".to_owned(),
                vec![BoundValue::Text("257".into())]
            )
        );
        for (data_type, cast) in [
            ("character(10)", "bpchar"),
            ("character(2)[]", "bpchar[]"),
            (
                "timestamp(3) without time zone",
                "timestamp without time zone",
            ),
            ("numeric(10,2)", "numeric"),
            ("bit(3)", "bit varying"),
            ("\"odd(type)\"", "\"odd(type)\""),
        ] {
            assert_eq!(postgres_cast_type(data_type), cast);
        }
    }

    #[test]
    fn edits_write_the_bytes_of_the_hex_a_binary_cell_shows() {
        let binary = ["id".to_owned(), "data".to_owned()];
        let update = DbRowEdit::Update {
            key: vec![cv("id", Some("0x0102"))],
            values: vec![cv("DATA", Some("0xcaff")), cv("name", Some("0xCAFF"))],
        };
        assert_eq!(
            edit_statement(DbDriver::Sqlite, "main", "files", &update, &binary).unwrap(),
            "UPDATE \"main\".\"files\" SET \"DATA\" = X'caff', \"name\" = '0xCAFF' WHERE \"id\" = X'0102'"
        );
        assert_eq!(
            edit_statement(DbDriver::Mysql, "db", "files", &update, &binary).unwrap(),
            "UPDATE `db`.`files` SET `DATA` = X'caff', `name` = '0xCAFF' WHERE `id` = X'0102'"
        );
        // Empty bytes, NULL, and text that is not whole bytes of hex.
        let insert = DbRowEdit::Insert {
            values: vec![
                cv("id", Some("0x")),
                cv("data", None),
                cv("data", Some("0xCAF")),
                cv("data", Some("plain")),
            ],
        };
        assert_eq!(
            edit_statement(DbDriver::Sqlite, "main", "files", &insert, &binary).unwrap(),
            "INSERT INTO \"main\".\"files\" (\"id\", \"data\", \"data\", \"data\") VALUES (X'', NULL, '0xCAF', 'plain')"
        );
        let delete = DbRowEdit::Delete {
            key: vec![cv("id", Some("0X0A0B"))],
        };
        assert_eq!(
            edit_statement(DbDriver::Mysql, "db", "files", &delete, &binary).unwrap(),
            "DELETE FROM `db`.`files` WHERE `id` = X'0A0B'"
        );
    }

    #[test]
    fn binary_columns_by_dialect() {
        for (driver, binary, text) in [
            (
                DbDriver::Sqlite,
                &["BLOB", "blob"][..],
                &["TEXT", "", "INTEGER"][..],
            ),
            (
                DbDriver::Mysql,
                &["binary(16)", "varbinary(8)", "tinyblob", "bit(1)"],
                &["varchar(16)", "text"],
            ),
            (DbDriver::Postgres, &[], &["bytea", "text"]),
        ] {
            assert!(
                binary.iter().all(|t| binary_column(driver, t)),
                "{driver:?} {binary:?}"
            );
            assert!(
                !text.iter().any(|t| binary_column(driver, t)),
                "{driver:?} {text:?}"
            );
        }
    }

    #[test]
    fn postgres_lists_the_schemas_the_user_may_use() {
        for system in [false, true] {
            let sql = schemas(DbDriver::Postgres, system);
            assert!(sql.contains("FROM pg_catalog.pg_namespace"), "{sql}");
            assert!(
                sql.contains("has_schema_privilege(nspname, 'USAGE')"),
                "{sql}"
            );
            assert!(sql.contains("NOT LIKE 'pg\\_toast%'"), "{sql}");
            assert_eq!(
                sql.contains("NOT IN ('pg_catalog', 'information_schema')"),
                !system,
                "{sql}"
            );
        }
    }

    #[test]
    fn sqlite_trigger_events() {
        let ev = sqlite_trigger_event;
        assert_eq!(
            ev("CREATE TRIGGER t BEFORE UPDATE OF a ON x BEGIN SELECT 1; END"),
            ("before".into(), "update".into())
        );
        assert_eq!(
            ev("create trigger t instead of insert on v begin end"),
            ("instead of".into(), "insert".into())
        );
        assert_eq!(
            ev("CREATE TRIGGER t DELETE ON x BEGIN END"),
            ("after".into(), "delete".into())
        );
    }

    #[test]
    fn schema_objects_per_dialect() {
        use crate::DbObjectKind as K;
        assert!(routines(DbDriver::Sqlite, "main").is_none());
        assert!(sequences(DbDriver::Mysql, "db").is_none());
        assert!(
            routines(DbDriver::Postgres, "public")
                .unwrap()
                .contains("n.nspname = 'public'")
        );
        assert_eq!(
            object_ddl(DbDriver::Mysql, "db", K::Procedure, "p"),
            Some(("SHOW CREATE PROCEDURE `db`.`p`".into(), 2))
        );
        assert!(object_ddl(DbDriver::Sqlite, "main", K::Function, "f").is_none());
        assert!(
            object_ddl(DbDriver::Postgres, "s", K::Sequence, "q")
                .unwrap()
                .0
                .contains("sequencename = 'q'")
        );
    }

    #[test]
    fn objects_are_renamed_and_dropped_with_their_dialect() {
        let table = DbObject::Table {
            name: "a\"b".into(),
            kind: DbTableKind::Table,
        };
        let view = DbObject::Table {
            name: "v".into(),
            kind: DbTableKind::MaterializedView,
        };
        let function = DbObject::Other {
            name: "f".into(),
            kind: DbObjectKind::Function,
            arguments: "a integer".into(),
        };
        let index = DbObject::Index {
            table: "t".into(),
            name: "i".into(),
        };
        let trigger = DbObject::Trigger {
            table: "t".into(),
            name: "g".into(),
        };
        let (postgres, mysql, sqlite) = (DbDriver::Postgres, DbDriver::Mysql, DbDriver::Sqlite);
        for (statement, expected) in [
            (
                rename_statement(postgres, "s", &table, "c d"),
                r#"ALTER TABLE "s"."a""b" RENAME TO "c d""#,
            ),
            (
                rename_statement(postgres, "s", &view, "w"),
                r#"ALTER MATERIALIZED VIEW "s"."v" RENAME TO "w""#,
            ),
            (
                rename_statement(mysql, "s", &view, "w"),
                "RENAME TABLE `s`.`v` TO `s`.`w`",
            ),
            (
                Some(drop_statement(sqlite, "main", &table)),
                r#"DROP TABLE "main"."a""b""#,
            ),
            (
                Some(drop_statement(postgres, "s", &function)),
                r#"DROP FUNCTION "s"."f"(a integer)"#,
            ),
            (
                Some(drop_statement(mysql, "s", &function)),
                "DROP FUNCTION `s`.`f`",
            ),
            (
                Some(drop_statement(mysql, "s", &index)),
                "DROP INDEX `i` ON `s`.`t`",
            ),
            (
                Some(drop_statement(postgres, "s", &index)),
                r#"DROP INDEX "s"."i""#,
            ),
            (
                Some(drop_statement(postgres, "s", &trigger)),
                r#"DROP TRIGGER "g" ON "s"."t""#,
            ),
            (
                Some(drop_statement(sqlite, "main", &trigger)),
                r#"DROP TRIGGER "main"."g""#,
            ),
            (
                Some(truncate_statement(sqlite, "main", "t")),
                r#"DELETE FROM "main"."t""#,
            ),
            (
                Some(truncate_statement(mysql, "s", "t")),
                "TRUNCATE TABLE `s`.`t`",
            ),
        ] {
            assert_eq!(statement.as_deref(), Some(expected));
        }
        assert_eq!(rename_statement(sqlite, "main", &view, "w"), None);
        assert_eq!(rename_statement(postgres, "s", &index, "w"), None);
    }

    #[test]
    fn schema_switch_statement_per_dialect() {
        assert_eq!(
            use_schema(DbDriver::Postgres, "app data"),
            Some("SET search_path TO \"app data\"".into())
        );
        assert_eq!(
            use_schema(DbDriver::Mysql, "a`b"),
            Some("USE `a``b`".into())
        );
        assert_eq!(
            use_schema(DbDriver::Postgres, "a\"b"),
            Some("SET search_path TO \"a\"\"b\"".into())
        );
        // Single-schema (SQLite) and not-yet-supported drivers: no dropdown, no switch.
        assert_eq!(use_schema(DbDriver::Sqlite, "main"), None);
    }

    #[test]
    fn postgres_ddl_columns_reads_pg_attribute_not_information_schema() {
        // `information_schema.columns.data_type` loses what a script needs to recreate the table:
        // `character varying` without the length, `numeric` without the precision, `ARRAY` for
        // every array and `USER-DEFINED` for an enum. It also lists only the columns the current
        // role holds privileges on. The DDL must therefore read `pg_attribute` with
        // `format_type(atttypid, atttypmod)`, which is what makes `varchar(255)`, `numeric(10,2)`,
        // `text[]` and an enum name come out as written.
        let q = postgres_ddl_columns(42, false);
        assert!(q.contains("format_type(a.atttypid, a.atttypmod)"), "{q}");
        assert!(q.contains("FROM pg_attribute a"), "{q}");
        assert!(
            q.contains("left join pg_attrdef") || q.contains("LEFT JOIN pg_attrdef"),
            "{q}"
        );
        assert!(q.contains("attrelid = 42"), "{q}");
        assert!(!q.contains("information_schema"), "{q}");
    }

    #[test]
    fn postgres_ddl() {
        let cols = [
            DdlColumn {
                name: "id".into(),
                data_type: "integer".into(),
                not_null: true,
                value: None,
                comment: None,
            },
            DdlColumn {
                name: "name".into(),
                data_type: "character varying(40)".into(),
                not_null: false,
                value: Some(DdlColumnValue::Default("'x'::character varying".into())),
                comment: None,
            },
        ];
        assert_eq!(
            postgres_table_ddl(
                "public",
                "t",
                &cols,
                &[("t_pkey".into(), "PRIMARY KEY (id)".into())],
                &["CREATE INDEX t_name ON public.t USING btree (name)".into()],
                &DdlTableOptions::default(),
                &DdlExtras::default(),
            ),
            "create table \"public\".\"t\"\n(\n    \"id\" integer not null,\n    \"name\" character varying(40) default 'x'::character varying,\n    constraint \"t_pkey\" PRIMARY KEY (id)\n);\n\nCREATE INDEX t_name ON public.t USING btree (name);\n"
        );
    }

    #[test]
    fn postgres_ddl_renders_identity_and_stored_columns() {
        let columns = [
            ("id_default", "bigint", true, "d", "", Some("ignored()")),
            ("id_always", "bigint", true, "a", "", None),
            ("total", "integer", true, "", "s", Some("qty * price")),
        ]
        .map(
            |(name, data_type, not_null, identity, generated, expression)| DdlColumn {
                name: name.into(),
                data_type: data_type.into(),
                not_null,
                value: DdlColumnValue::from_catalog(
                    Some(identity),
                    Some(generated),
                    expression.map(Into::into),
                ),
                comment: None,
            },
        );
        let ddl = postgres_table_ddl(
            "public",
            "t",
            &columns,
            &[],
            &[],
            &DdlTableOptions::default(),
            &DdlExtras::default(),
        );
        assert_eq!(
            ddl,
            concat!(
                "create table \"public\".\"t\"\n(\n",
                "    \"id_default\" bigint generated by default as identity,\n",
                "    \"id_always\" bigint generated always as identity,\n",
                "    \"total\" integer generated always as (qty * price) stored not null\n",
                ");\n",
            )
        );
    }

    #[test]
    fn postgres_ddl_renders_unlogged_partitioned_parent() {
        let columns = [DdlColumn {
            name: "Day".into(),
            data_type: "date".into(),
            not_null: true,
            value: None,
            comment: None,
        }];
        let options = DdlTableOptions {
            unlogged: true,
            partition_key: Some("RANGE (\"Day\")".into()),
            partition: None,
        };
        assert_eq!(
            postgres_table_ddl(
                "public",
                "events",
                &columns,
                &[],
                &[],
                &options,
                &DdlExtras::default()
            ),
            "create unlogged table \"public\".\"events\"\n(\n    \"Day\" date not null\n)\n    partition by range (\"Day\");\n"
        );
    }

    #[test]
    fn postgres_ddl_renders_partitions_and_preserves_bound_literals() {
        let columns = [DdlColumn {
            name: "region".into(),
            data_type: "text".into(),
            not_null: false,
            value: None,
            comment: None,
        }];
        for (bound, rendered) in [
            (
                "FOR VALUES FROM (MINVALUE) TO ('A) TO (B')",
                "for values from (minvalue) to ('A) TO (B')",
            ),
            (
                "FOR VALUES IN ('East''s', 'SOUTH', NULL)",
                "for values in ('East''s', 'SOUTH', null)",
            ),
            (
                "FOR VALUES WITH (modulus 2, remainder 0)",
                "for values with (modulus 2, remainder 0)",
            ),
            ("DEFAULT", "default"),
        ] {
            let options = DdlTableOptions {
                partition: Some(DdlPartition {
                    parent_schema: "other".into(),
                    parent_table: "Parent\"Table".into(),
                    bound: bound.into(),
                }),
                ..Default::default()
            };
            assert_eq!(
                postgres_table_ddl(
                    "public",
                    "child",
                    &columns,
                    &[],
                    &[],
                    &options,
                    &DdlExtras::default()
                ),
                format!(
                    "create table \"public\".\"child\" partition of \"other\".\"Parent\"\"Table\"\n    {rendered};\n"
                )
            );
        }
    }

    #[test]
    fn postgres_ddl_rebuilds_comments_owner_grants_and_triggers() {
        let cols = [
            DdlColumn {
                name: "id".into(),
                data_type: "integer".into(),
                not_null: true,
                value: None,
                comment: None,
            },
            DdlColumn {
                name: "note".into(),
                data_type: "text".into(),
                not_null: false,
                value: None,
                comment: Some("what's this".into()),
            },
        ];
        let extras = DdlExtras {
            comment: Some("Orders".into()),
            owner: Some("app owner".into()),
            grants: vec![("PUBLIC".into(), "select".into(), false), ("reader".into(), "insert, select".into(), true)],
            triggers: vec![
                "CREATE TRIGGER t_audit AFTER INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION audit()".into(),
            ],
        };
        assert_eq!(
            postgres_table_ddl(
                "public",
                "t",
                &cols,
                &[],
                &["CREATE INDEX t_note ON public.t USING btree (note)".into()],
                &DdlTableOptions::default(),
                &extras
            ),
            "create table \"public\".\"t\"\n(\n    \"id\" integer not null,\n    \"note\" text\n);\n\
             \ncomment on table \"public\".\"t\" is 'Orders';\n\
             \ncomment on column \"public\".\"t\".\"note\" is 'what''s this';\n\
             \nalter table \"public\".\"t\"\n    owner to \"app owner\";\n\
             \ngrant select on \"public\".\"t\" to public;\n\
             grant insert, select on \"public\".\"t\" to \"reader\" with grant option;\n\
             \nCREATE INDEX t_note ON public.t USING btree (note);\n\
             \nCREATE TRIGGER t_audit AFTER INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION audit();\n"
        );
    }

    #[test]
    fn postgres_catalog_queries_run_on_older_servers() {
        let pg = DbDriver::Postgres;
        // Neither LATERAL (9.3), WITH ORDINALITY (9.4) nor attidentity (10) in any metadata query:
        // openGauss / GaussDB parse 9.2's grammar and catalog. `prokind` (11) has its legacy rerun.
        let queries = [
            schemas(pg, false).to_owned(),
            schemas(pg, true).to_owned(),
            tables(pg, "s"),
            columns(pg, "s", "t"),
            indexes(pg, "s", "t"),
            table_foreign_keys(pg, "s", "t"),
            triggers(pg, "s", "t"),
            routines(pg, "s").unwrap(),
            sequences(pg, "s").unwrap(),
        ];
        for q in queries {
            let upper = q.to_uppercase();
            assert!(
                !["LATERAL", "ORDINALITY", "ATTIDENTITY"]
                    .iter()
                    .any(|w| upper.contains(w)),
                "{q}"
            );
        }
        let routines = postgres_legacy(&routines(pg, "s").unwrap()).unwrap();
        assert!(!routines.contains("prokind") && routines.contains("NOT p.proisagg"));
        assert_eq!(postgres_legacy(&indexes(pg, "s", "t")), None);
    }
}
