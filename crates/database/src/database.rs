//! Databases: data sources, connections, what a database contains, and running statements.
//!
//! A [`Session`] is one connection. Nothing here opens one by itself, keeps one alive or
//! opens one again: whoever holds a session decides when it starts and ends.

mod catalog;
pub mod completion;
mod error;
pub mod export;
pub mod guard;
pub mod history;
pub mod lexer;
mod session;
mod setup;
pub mod source;
pub mod split;
pub mod sql;

pub use catalog::{
    ColumnInfo, DbKeyKind, DbObjectKind, DbTableKind, ForeignKey, IndexInfo, RoutineInfo,
    SchemaObjects, SequenceInfo, TableDetails, TableInfo, TablePageRequest, TriggerInfo,
    duration_text,
};
pub use error::{Error, ErrorKind, Result};
pub use session::{
    Limits, QueryResult, ResultColumn, ServerInfo, Session, TransactionMode, Truncation,
};
pub use source::{DataSource, DbDriver, DbProperty, DbSslMode};
pub use sql::{CellValue, DbObject, DbRowEdit, SortKey};
pub use tokio_util::sync::CancellationToken;
