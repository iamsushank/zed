//! What a database contains, read through one connection.

use crate::{CancellationToken, DbRowEdit};
use crate::{DbDriver, Error, Limits, QueryResult, Result, ResultColumn, Session, SortKey, sql};
use std::time::Duration;

/// The most rows a catalog query gives.
const MAX_ROWS: usize = 50_000;

type Row = Vec<Option<String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DbTableKind {
    Table,
    View,
    MaterializedView,
}

impl DbTableKind {
    fn from_catalog(kind: Option<&str>) -> Self {
        match kind {
            Some("view") => Self::View,
            Some("materialized view") => Self::MaterializedView,
            _ => Self::Table,
        }
    }

    /// The word for it in SQL statements.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::MaterializedView => "MATERIALIZED VIEW",
        }
    }
}

/// Schema objects other than tables and columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DbObjectKind {
    Function,
    Procedure,
    Trigger,
    Sequence,
}

impl DbObjectKind {
    /// The word for it in SQL statements.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Trigger => "TRIGGER",
            Self::Sequence => "SEQUENCE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerInfo {
    pub name: String,
    /// `before`, `after`, `instead of`.
    pub timing: String,
    /// `insert`, `update or delete`…
    pub events: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineInfo {
    pub name: String,
    /// `Function` or `Procedure`.
    pub kind: DbObjectKind,
    pub arguments: String,
    /// Result type of a function.
    pub returns: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceInfo {
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchemaObjects {
    pub routines: Vec<RoutineInfo>,
    pub sequences: Vec<SequenceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInfo {
    pub name: String,
    pub kind: DbTableKind,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
    /// The key this index enforces; `None` for a plain index, and on engines that don't tell.
    pub key: Option<DbKeyKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbKeyKind {
    Primary,
    Unique,
}

impl DbKeyKind {
    /// The [`sql::indexes`] key column: `p` (primary key), `u` (unique constraint).
    fn from_catalog(value: Option<&str>) -> Option<Self> {
        match value {
            Some("p") => Some(Self::Primary),
            Some("u") => Some(Self::Unique),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableDetails {
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKey>,
    pub triggers: Vec<TriggerInfo>,
}

/// `schema.table (columns) REFERENCES ref_schema.ref_table (ref_columns)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub schema: String,
    pub table: String,
    pub columns: Vec<String>,
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
}

fn flag(value: &Option<String>) -> bool {
    matches!(value.as_deref(), Some("1" | "t" | "true" | "YES"))
}

fn column_texts(rows: Vec<Row>, index: usize) -> Vec<String> {
    rows.into_iter()
        .filter_map(|row| row.into_iter().nth(index).flatten())
        .collect()
}

fn terminated(statement: &str) -> String {
    format!("{};\n", statement.trim_end().trim_end_matches(';'))
}

/// Groups [`sql::table_foreign_keys`] rows into keys.
fn group_foreign_keys(rows: Vec<Row>) -> Vec<ForeignKey> {
    let mut keys: Vec<(String, ForeignKey)> = Vec::new();
    for row in rows {
        let mut cells = row.into_iter();
        let mut next = || cells.next().flatten();
        let (
            Some(schema),
            Some(table),
            Some(constraint),
            Some(column),
            ref_schema,
            Some(ref_table),
            ref_column,
        ) = (next(), next(), next(), next(), next(), next(), next())
        else {
            continue;
        };
        let ref_schema = ref_schema.unwrap_or_else(|| schema.clone());
        match keys.last_mut() {
            Some((name, key))
                if *name == constraint && key.schema == schema && key.table == table =>
            {
                key.columns.push(column);
                key.ref_columns.extend(ref_column);
            }
            _ => keys.push((
                constraint,
                ForeignKey {
                    schema,
                    table,
                    columns: vec![column],
                    ref_schema,
                    ref_table,
                    ref_columns: ref_column.into_iter().collect(),
                },
            )),
        }
    }
    keys.into_iter().map(|(_, key)| key).collect()
}

impl Session {
    /// The rows of a catalog query, asked again without what a PostgreSQL server's catalog may
    /// lack (openGauss, PostgreSQL 9).
    async fn catalog_rows(&mut self, query: &str) -> Result<Vec<Row>> {
        match self.rows(query, MAX_ROWS).await {
            Err(error) if self.driver() == DbDriver::Postgres && self.is_open() => {
                match sql::postgres_legacy(query) {
                    Some(legacy) => self.rows(&legacy, MAX_ROWS).await.map_err(|_| error),
                    None => Err(error),
                }
            }
            rows => rows,
        }
    }

    /// Rows that a table can be shown without: a user may not be allowed to read them.
    async fn optional_rows(&mut self, what: &str, query: &str) -> Result<Vec<Row>> {
        match self.catalog_rows(query).await {
            Err(error) if self.is_open() => {
                log::warn!("could not read the {what} of a table: {:?}", error.kind);
                Ok(Vec::new())
            }
            rows => rows,
        }
    }

    pub async fn schemas(&mut self, with_system: bool) -> Result<Vec<String>> {
        let rows = self
            .rows(sql::schemas(self.driver(), with_system), MAX_ROWS)
            .await?;
        Ok(column_texts(rows, 0))
    }

    /// The schema that names without one resolve to.
    pub async fn current_schema(&mut self) -> Result<Option<String>> {
        match sql::current_schema(self.driver()) {
            Some(query) => Ok(column_texts(self.rows(query, 1).await?, 0)
                .into_iter()
                .next()),
            None => Ok(Some("main".to_owned())),
        }
    }

    pub async fn tables(&mut self, schema: &str) -> Result<Vec<TableInfo>> {
        let rows = self
            .rows(&sql::tables(self.driver(), schema), MAX_ROWS)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let mut cells = row.into_iter();
                Some(TableInfo {
                    name: cells.next().flatten()?,
                    kind: DbTableKind::from_catalog(cells.next().flatten().as_deref()),
                    comment: cells.next().flatten().filter(|comment| !comment.is_empty()),
                })
            })
            .collect())
    }

    pub async fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let rows = self
            .catalog_rows(&sql::columns(self.driver(), schema, table))
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let mut cells = row.into_iter();
                Some(ColumnInfo {
                    name: cells.next().flatten()?,
                    data_type: cells.next().flatten().unwrap_or_default(),
                    nullable: flag(&cells.next().flatten()),
                    default: cells.next().flatten(),
                    primary_key: flag(&cells.next().flatten()),
                    comment: cells.next().flatten().filter(|comment| !comment.is_empty()),
                })
            })
            .collect())
    }

    pub async fn table_details(&mut self, schema: &str, table: &str) -> Result<TableDetails> {
        let driver = self.driver();
        let columns = self.columns(schema, table).await?;
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for row in self
            .rows(&sql::indexes(driver, schema, table), MAX_ROWS)
            .await?
        {
            let mut cells = row.into_iter();
            let (Some(name), unique, Some(column)) = (
                cells.next().flatten(),
                cells.next().flatten(),
                cells.next().flatten(),
            ) else {
                continue;
            };
            match indexes.last_mut() {
                Some(last) if last.name == name => last.columns.push(column),
                _ => indexes.push(IndexInfo {
                    name,
                    unique: flag(&unique),
                    columns: vec![column],
                    key: DbKeyKind::from_catalog(cells.next().flatten().as_deref()),
                }),
            }
        }
        let rows = self
            .optional_rows(
                "foreign keys",
                &sql::table_foreign_keys(driver, schema, table),
            )
            .await?;
        let mut foreign_keys = group_foreign_keys(rows);
        // SQLite keys that reference the primary key implicitly: look it up.
        for key in foreign_keys
            .iter_mut()
            .filter(|key| key.ref_columns.is_empty())
        {
            let referenced = self.columns(&key.ref_schema, &key.ref_table).await?;
            key.ref_columns = referenced
                .into_iter()
                .filter(|column| column.primary_key)
                .map(|column| column.name)
                .collect();
        }
        foreign_keys.retain(|key| key.columns.len() == key.ref_columns.len());
        let triggers = self
            .optional_rows("triggers", &sql::triggers(driver, schema, table))
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut cells = row.into_iter();
                let name = cells.next().flatten()?;
                let second = cells.next().flatten().unwrap_or_default();
                let (timing, events) = if driver == DbDriver::Sqlite {
                    sql::sqlite_trigger_event(&second)
                } else {
                    (second, cells.next().flatten().unwrap_or_default())
                };
                Some(TriggerInfo {
                    name,
                    timing,
                    events,
                })
            })
            .collect();
        Ok(TableDetails {
            columns,
            indexes,
            foreign_keys,
            triggers,
        })
    }

    pub async fn schema_objects(&mut self, schema: &str) -> Result<SchemaObjects> {
        let mut objects = SchemaObjects::default();
        if let Some(query) = sql::routines(self.driver(), schema) {
            objects.routines = self
                .catalog_rows(&query)
                .await?
                .into_iter()
                .filter_map(|row| {
                    let mut cells = row.into_iter();
                    let name = cells.next().flatten()?;
                    let kind = match cells.next().flatten().as_deref() {
                        Some("procedure") => DbObjectKind::Procedure,
                        _ => DbObjectKind::Function,
                    };
                    let arguments = cells.next().flatten().unwrap_or_default();
                    let returns = cells
                        .next()
                        .flatten()
                        .filter(|text| !text.is_empty() && kind == DbObjectKind::Function);
                    Some(RoutineInfo {
                        name,
                        kind,
                        arguments,
                        returns,
                    })
                })
                .collect();
        }
        if let Some(query) = sql::sequences(self.driver(), schema) {
            objects.sequences = self
                .rows(&query, MAX_ROWS)
                .await?
                .into_iter()
                .filter_map(|row| {
                    let mut cells = row.into_iter();
                    Some(SequenceInfo {
                        name: cells.next().flatten()?,
                        data_type: cells.next().flatten().unwrap_or_default(),
                    })
                })
                .collect();
        }
        Ok(objects)
    }

    /// The definition of a routine (every overload), trigger or sequence.
    pub async fn object_ddl(
        &mut self,
        schema: &str,
        kind: DbObjectKind,
        name: &str,
    ) -> Result<String> {
        let (query, column) = sql::object_ddl(self.driver(), schema, kind, name)
            .ok_or_else(|| Error::invalid("This database does not have objects of this kind"))?;
        let definitions: Vec<String> = column_texts(self.rows(&query, MAX_ROWS).await?, column)
            .iter()
            .map(|definition| terminated(definition))
            .collect();
        if definitions.is_empty() {
            return Err(Error::not_found(format!(
                "There is no definition of {schema}.{name} that you may read"
            )));
        }
        Ok(definitions.join("\n"))
    }

    /// The statements that create table or view `name`.
    pub async fn table_ddl(&mut self, schema: &str, name: &str) -> Result<String> {
        let driver = self.driver();
        let missing = || Error::not_found(format!("There is no table or view {schema}.{name}"));
        match driver {
            DbDriver::Sqlite => {
                let statements = column_texts(
                    self.rows(&sql::sqlite_ddl(schema, name), MAX_ROWS).await?,
                    0,
                );
                if statements.is_empty() {
                    return Err(missing());
                }
                Ok(statements
                    .iter()
                    .map(|statement| terminated(statement))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            DbDriver::Mysql => {
                let query = format!("SHOW CREATE TABLE {}", sql::qualified(driver, schema, name));
                let definition = column_texts(self.rows(&query, 1).await?, 1)
                    .into_iter()
                    .next();
                definition
                    .map(|definition| terminated(&definition))
                    .ok_or_else(missing)
            }
            DbDriver::Postgres => self.postgres_ddl(schema, name).await?.ok_or_else(missing),
        }
    }

    async fn postgres_ddl(&mut self, schema: &str, name: &str) -> Result<Option<String>> {
        let relation = self
            .catalog_rows(&sql::postgres_relation(schema, name))
            .await?
            .into_iter()
            .next();
        let Some(
            [
                Some(identifier),
                Some(kind),
                owner,
                comment,
                persistence,
                partition_key,
                parent @ ..,
            ],
        ) = relation.as_deref()
        else {
            return Ok(None);
        };
        let identifier = identifier
            .parse::<u32>()
            .map_err(|error| Error::invalid(error.to_string()))?;
        if kind == "v" || kind == "m" {
            let query = format!("SELECT pg_catalog.pg_get_viewdef({identifier}, true)");
            let body = column_texts(self.rows(&query, 1).await?, 0)
                .into_iter()
                .next()
                .unwrap_or_default();
            let what = if kind == "m" {
                "materialized view"
            } else {
                "view"
            };
            let target = sql::qualified(DbDriver::Postgres, schema, name);
            return Ok(Some(format!(
                "create {what} {target} as\n{}",
                terminated(&body)
            )));
        }
        let partition = match parent {
            [Some(parent_schema), Some(parent_table), Some(bound)] => Some(sql::DdlPartition {
                parent_schema: parent_schema.clone(),
                parent_table: parent_table.clone(),
                bound: bound.clone(),
            }),
            _ => None,
        };
        let is_partition = partition.is_some();
        let columns = self
            .catalog_rows(&sql::postgres_ddl_columns(identifier, is_partition))
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut cells = row.into_iter();
                let name = cells.next().flatten()?;
                let data_type = cells.next().flatten()?;
                let not_null = flag(&cells.next().flatten());
                let expression = cells.next().flatten();
                let comment = cells.next().flatten().filter(|comment| !comment.is_empty());
                let identity = cells.next().flatten();
                let generated = cells.next().flatten();
                let value = sql::DdlColumnValue::from_catalog(
                    identity.as_deref(),
                    generated.as_deref(),
                    expression,
                );
                Some(sql::DdlColumn {
                    name,
                    data_type,
                    not_null,
                    value,
                    comment,
                })
            })
            .collect::<Vec<_>>();
        let constraints = self
            .rows(
                &sql::postgres_ddl_constraints(identifier, is_partition),
                MAX_ROWS,
            )
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut cells = row.into_iter();
                Some((cells.next().flatten()?, cells.next().flatten()?))
            })
            .collect::<Vec<_>>();
        let grants = self
            .rows(&sql::postgres_ddl_grants(identifier), MAX_ROWS)
            .await?
            .into_iter()
            .filter_map(|row| {
                let mut cells = row.into_iter();
                Some((
                    cells.next().flatten()?,
                    cells.next().flatten()?,
                    flag(&cells.next().flatten()),
                ))
            })
            .collect();
        let indexes = column_texts(
            self.rows(
                &sql::postgres_ddl_indexes(identifier, is_partition),
                MAX_ROWS,
            )
            .await?,
            0,
        );
        let triggers = column_texts(
            self.catalog_rows(&sql::postgres_ddl_triggers(identifier, is_partition))
                .await?,
            0,
        );
        let options = sql::DdlTableOptions {
            unlogged: persistence.as_deref() == Some("u"),
            partition_key: partition_key.clone(),
            partition,
        };
        let extras = sql::DdlExtras {
            comment: comment.clone(),
            owner: owner.clone(),
            grants,
            triggers,
        };
        Ok(Some(sql::postgres_table_ddl(
            schema,
            name,
            &columns,
            &constraints,
            &indexes,
            &options,
            &extras,
        )))
    }

    /// One page of a table. `filter` is a condition of the user, which [`sql::table_page`] checks.
    pub async fn table_page(
        &mut self,
        schema: &str,
        table: &TablePageRequest,
        columns: &[ColumnInfo],
        cancel: &CancellationToken,
    ) -> Result<QueryResult> {
        let rows = table.limits.rows;
        let query = sql::table_page(
            self.driver(),
            schema,
            &table.table,
            table.filter.as_deref(),
            &table.sort,
            table.offset,
            rows as u64,
        )?;
        let binary: Vec<bool> = columns
            .iter()
            .map(|column| sql::binary_column(self.driver(), &column.data_type))
            .collect();
        let mut result = self
            .execute_for_table(&query, table.limits, &binary, cancel)
            .await?;
        if result.columns.is_empty() {
            result.columns = columns
                .iter()
                .map(|column| ResultColumn {
                    name: column.name.clone(),
                    type_name: column.data_type.clone(),
                })
                .collect();
            result.affected = None;
        }
        Ok(result)
    }

    /// Submits the changes to a table in one transaction.
    pub async fn submit(
        &mut self,
        schema: &str,
        table: &str,
        edits: &[DbRowEdit],
        columns: &[ColumnInfo],
    ) -> Result<u64> {
        let types: Vec<(String, String)> = columns
            .iter()
            .map(|column| (column.name.clone(), column.data_type.clone()))
            .collect();
        self.apply_edits(schema, table, edits, &types).await
    }
}

/// Which rows of a table to read.
#[derive(Debug, Clone, PartialEq)]
pub struct TablePageRequest {
    pub table: String,
    pub filter: Option<String>,
    pub sort: Vec<SortKey>,
    pub offset: u64,
    pub limits: Limits,
}

/// `12 ms`, `3.4 s`.
pub fn duration_text(duration: Duration) -> String {
    if duration < Duration::from_secs(1) {
        format!("{} ms", duration.as_millis())
    } else {
        format!("{:.1} s", duration.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[Option<&str>]) -> Row {
        cells.iter().map(|cell| cell.map(str::to_owned)).collect()
    }

    #[test]
    fn foreign_keys_are_grouped_by_constraint() {
        let keys = group_foreign_keys(vec![
            row(&[
                Some("s"),
                Some("t"),
                Some("a"),
                Some("x"),
                Some("r"),
                Some("u"),
                Some("p"),
            ]),
            row(&[
                Some("s"),
                Some("t"),
                Some("a"),
                Some("y"),
                Some("r"),
                Some("u"),
                Some("q"),
            ]),
            row(&[
                Some("s"),
                Some("t"),
                Some("b"),
                Some("z"),
                None,
                Some("v"),
                None,
            ]),
            row(&[Some("s"), None, Some("b"), Some("z"), None, Some("v"), None]),
        ]);
        assert_eq!(keys.len(), 2);
        assert_eq!(
            (keys[0].columns.join(","), keys[0].ref_columns.join(",")),
            ("x,y".into(), "p,q".into())
        );
        assert_eq!(
            (keys[1].ref_schema.as_str(), keys[1].ref_columns.len()),
            ("s", 0)
        );
    }

    #[test]
    fn durations_are_short() {
        assert_eq!(duration_text(Duration::from_millis(12)), "12 ms");
        assert_eq!(duration_text(Duration::from_millis(3440)), "3.4 s");
    }
}
