use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The server refused the user or the password.
    Authentication,
    /// The settings or the statement are wrong.
    Invalid,
    NotFound,
    Cancelled,
    /// A source that is read-only was asked to change something.
    ReadOnly,
    /// The server cannot be reached, or the connection broke.
    Connection,
    Storage,
}

/// An error whose text is shown to the user. It never holds a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }

    pub fn connection(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Connection, message)
    }

    pub fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "Cancelled")
    }

    pub fn read_only() -> Self {
        Self::new(
            ErrorKind::ReadOnly,
            "This data source is read-only: the statement was not sent",
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match &error {
            sqlx::Error::Database(database) => {
                let code = database.code();
                // A wrong password: PostgreSQL 28P01, MySQL 1045 (SQLSTATE 28000).
                let kind = match code.as_deref() {
                    Some("28P01" | "28000" | "1045") => ErrorKind::Authentication,
                    // The server says why it ends the connection: class 08, and PostgreSQL's
                    // shutdowns and dropped databases.
                    Some("57P01" | "57P02" | "57P03" | "57P04") => ErrorKind::Connection,
                    Some(code) if code.starts_with("08") => ErrorKind::Connection,
                    _ => ErrorKind::Invalid,
                };
                let message = match code {
                    Some(code) => format!("[{code}] {}", database.message()),
                    None => database.message().to_owned(),
                };
                Self::new(kind, message)
            }
            sqlx::Error::Configuration(_) => Self::invalid(error.to_string()),
            _ => Self::connection(error.to_string()),
        }
    }
}
