//! How the settings of a data source reach a connection.

use crate::{
    DataSource, DbDriver, DbSslMode, Error, Result, guard, split,
    sql::{quote_ident, quote_literal},
};
use sqlx::{
    ConnectOptions as _,
    mysql::{MySqlConnectOptions, MySqlSslMode},
    postgres::{PgConnectOptions, PgSslMode},
    sqlite::SqliteConnectOptions,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const APPLICATION_NAME: &str = "One IDE";

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Setup {
    /// PostgreSQL run-time parameters, SQLite pragmas.
    pub parameters: Vec<(String, String)>,
    /// Run on every new connection: session settings, then the startup script.
    pub statements: Vec<String>,
    pub application_name: Option<String>,
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub connect_timeout: Duration,
}

fn is_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '.'
        })
}

/// A MySQL `SET` value: numbers and keywords as they are, anything else quoted.
fn mysql_value(value: &str) -> String {
    let is_keyword = ["ON", "OFF", "TRUE", "FALSE", "DEFAULT"]
        .iter()
        .any(|word| word.eq_ignore_ascii_case(value));
    if is_keyword || value.parse::<f64>().is_ok_and(f64::is_finite) {
        value.to_owned()
    } else {
        quote_literal(DbDriver::Mysql, value)
    }
}

impl Setup {
    pub fn of(source: &DataSource) -> Result<Self> {
        let mut setup = Setup {
            connect_timeout: CONNECT_TIMEOUT,
            ..Setup::default()
        };
        // sqlx sends `TimeZone=UTC` in the startup packet, which the server applies after the
        // `options` parameters, so a time zone is set once connected instead.
        let time_zone =
            |zone: &str| format!("SET TIME ZONE {}", quote_literal(DbDriver::Postgres, zone));
        if source.driver == DbDriver::Postgres {
            if !source.default_schema.trim().is_empty() {
                let schemas: Vec<String> = source
                    .default_schema
                    .split(',')
                    .map(|name| quote_ident(DbDriver::Postgres, name.trim().trim_matches('"')))
                    .collect();
                setup
                    .statements
                    .push(format!("SET search_path TO {}", schemas.join(", ")));
            }
            if !source.time_zone.trim().is_empty() {
                setup.statements.push(time_zone(source.time_zone.trim()));
            }
        }
        for property in &source.properties {
            let value = property.value.trim();
            let name = property.name.trim().replace('-', "_");
            if name.is_empty() {
                continue;
            }
            if !is_identifier(&name) {
                return Err(Error::invalid(format!(
                    "Invalid name of a property: {}",
                    property.name.trim()
                )));
            }
            match (source.driver, name.to_ascii_lowercase().as_str()) {
                (_, "connect_timeout") => {
                    let seconds = value
                        .parse::<u64>()
                        .ok()
                        .filter(|seconds| (1..=3600).contains(seconds));
                    let seconds = seconds.ok_or_else(|| {
                        Error::invalid(
                            "connect_timeout must be a number of seconds between 1 and 3600",
                        )
                    })?;
                    setup.connect_timeout = Duration::from_secs(seconds);
                }
                (DbDriver::Postgres, "application_name") => {
                    setup.application_name = Some(value.to_owned())
                }
                (DbDriver::Postgres, "timezone") => setup.statements.push(time_zone(value)),
                (DbDriver::Mysql, "charset") => setup.charset = Some(value.to_owned()),
                (DbDriver::Mysql, "collation") => setup.collation = Some(value.to_owned()),
                (DbDriver::Mysql, _) => {
                    setup
                        .statements
                        .push(format!("SET SESSION {name} = {}", mysql_value(value)));
                }
                _ => setup.parameters.push((name, value.to_owned())),
            }
        }
        for statement in split::split(&source.startup_script, source.driver) {
            let is_setting = crate::lexer::lex(&statement.text, source.driver)
                .tokens
                .first()
                .is_some_and(|token| token.is_word("SET"));
            if source.read_only
                && !is_setting
                && !guard::is_read_only_query(&statement.text, source.driver)
            {
                return Err(Error::invalid(
                    "The startup script of a read-only data source can only hold SET statements and queries",
                ));
            }
            setup.statements.push(statement.text);
        }
        Ok(setup)
    }
}

fn setting_file(path: &str) -> Option<PathBuf> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    match (path.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => Some(home.join(rest)),
        _ => Some(PathBuf::from(path)),
    }
}

pub(crate) fn sqlite_options(
    source: &DataSource,
    setup: &Setup,
    root: Option<&Path>,
) -> Result<SqliteConnectOptions> {
    let file = source
        .file
        .as_deref()
        .ok_or_else(|| Error::invalid("Choose the database file"))?;
    let file = match (setting_file(&file.to_string_lossy()), root) {
        (Some(file), Some(root)) if file.is_relative() => root.join(file),
        (Some(file), _) => file,
        (None, _) => return Err(Error::invalid("Choose the database file")),
    };
    if !file.is_file() {
        return Err(Error::not_found(format!(
            "There is no database file {}",
            file.display()
        )));
    }
    let mut options = SqliteConnectOptions::new()
        .filename(&file)
        .create_if_missing(false)
        .read_only(source.read_only)
        .disable_statement_logging();
    for (name, value) in &setup.parameters {
        options = options.pragma(name.clone(), value.clone());
    }
    Ok(options)
}

pub(crate) fn postgres_options(
    source: &DataSource,
    setup: &Setup,
    password: Option<&str>,
) -> Result<PgConnectOptions> {
    // The other constructor reads `~/.pgpass`. What the environment names is replaced below:
    // everything comes from the source, and an empty password is better than one meant for
    // another server.
    let mut options = PgConnectOptions::new_without_pgpass()
        .host(source.host.trim())
        .port(source.port.unwrap_or(5432))
        .username(source.user.trim())
        .password(password.unwrap_or_default())
        .database(if source.database.is_empty() {
            source.user.trim()
        } else {
            &source.database
        })
        .application_name(
            setup
                .application_name
                .as_deref()
                .unwrap_or(APPLICATION_NAME),
        )
        .ssl_mode(match source.ssl {
            DbSslMode::Disable => PgSslMode::Disable,
            DbSslMode::Prefer => PgSslMode::Prefer,
            DbSslMode::Require => PgSslMode::Require,
            DbSslMode::VerifyCa => PgSslMode::VerifyCa,
            DbSslMode::VerifyFull => PgSslMode::VerifyFull,
        })
        .disable_statement_logging();
    if let Some(file) = setting_file(&source.ssl_ca_file) {
        options = options.ssl_root_cert(file);
    }
    if let Some(file) = setting_file(&source.ssl_cert_file) {
        options = options.ssl_client_cert(file);
    }
    if let Some(file) = setting_file(&source.ssl_key_file) {
        options = options.ssl_client_key(file);
    }
    if !setup.parameters.is_empty() {
        options = options.options(setup.parameters.iter().cloned());
    }
    Ok(options)
}

pub(crate) fn mysql_options(
    source: &DataSource,
    setup: &Setup,
    password: Option<&str>,
) -> Result<MySqlConnectOptions> {
    let time_zone = source.time_zone.trim();
    // sqlx writes the zone into a statement as it is.
    if !time_zone
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_/:+-".contains(&byte))
    {
        return Err(Error::invalid(format!("Invalid time zone: {time_zone}")));
    }
    for name in [&setup.charset, &setup.collation].into_iter().flatten() {
        if !is_identifier(name) {
            return Err(Error::invalid(format!(
                "Invalid character set or collation: {name}"
            )));
        }
    }
    let mut options = MySqlConnectOptions::new()
        .host(source.host.trim())
        .port(source.port.unwrap_or(3306))
        .username(source.user.trim())
        .ssl_mode(match source.ssl {
            DbSslMode::Disable => MySqlSslMode::Disabled,
            DbSslMode::Prefer => MySqlSslMode::Preferred,
            DbSslMode::Require => MySqlSslMode::Required,
            DbSslMode::VerifyCa => MySqlSslMode::VerifyCa,
            DbSslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
        })
        // The session keeps the server's `sql_mode`: PIPES_AS_CONCAT would change what `||` means
        // in the user's own queries, and some MySQL-compatible servers reject the statement that
        // sets either flag. The same goes for the time zone.
        .pipes_as_concat(false)
        .no_engine_substitution(false)
        .timezone((!time_zone.is_empty()).then(|| time_zone.to_owned()))
        .disable_statement_logging();
    if source.host.starts_with('/') {
        // The host still names the server for TLS, where a path is not a valid name.
        options = options.socket(source.host.trim()).host("localhost");
        if source.ssl == DbSslMode::Disable {
            // MySQL 8 wants the plain password through a socket, which sqlx only sends with TLS.
            options = options.ssl_mode(MySqlSslMode::Preferred);
        }
    }
    if let Some(file) = setting_file(&source.ssl_ca_file) {
        options = options.ssl_ca(file);
    }
    if let Some(file) = setting_file(&source.ssl_cert_file) {
        options = options.ssl_client_cert(file);
    }
    if let Some(file) = setting_file(&source.ssl_key_file) {
        options = options.ssl_client_key(file);
    }
    if !source.database.is_empty() {
        options = options.database(&source.database);
    }
    if let Some(password) = password {
        options = options.password(password);
    }
    if let Some(charset) = &setup.charset {
        options = options.charset(charset);
    }
    if let Some(collation) = &setup.collation {
        options = options.collation(collation);
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DbProperty;

    fn property(name: &str, value: &str) -> DbProperty {
        DbProperty {
            name: name.into(),
            value: value.into(),
        }
    }

    #[test]
    fn settings_become_parameters_and_statements() {
        let source = DataSource {
            driver: DbDriver::Postgres,
            default_schema: "app, \"$user\"".into(),
            time_zone: "Europe/Berlin".into(),
            properties: vec![
                property("statement-timeout", "5000"),
                property("connect_timeout", "3"),
            ],
            startup_script: "SET ROLE reader; SELECT 1;".into(),
            read_only: true,
            ..Default::default()
        };
        let setup = Setup::of(&source).unwrap();
        assert_eq!(
            setup.parameters,
            [("statement_timeout".into(), "5000".into())]
        );
        assert_eq!(setup.connect_timeout, Duration::from_secs(3));
        assert_eq!(
            setup.statements,
            [
                "SET search_path TO \"app\", \"$user\"",
                "SET TIME ZONE 'Europe/Berlin'",
                "SET ROLE reader",
                "SELECT 1"
            ]
        );
        let source = DataSource {
            startup_script: "DELETE FROM t WHERE a = 1".into(),
            ..source
        };
        assert!(Setup::of(&source).is_err());
        assert!(
            Setup::of(&DataSource {
                read_only: false,
                ..source
            })
            .is_ok()
        );
    }

    #[test]
    fn mysql_settings_are_quoted() {
        let mysql = |properties| {
            Setup::of(&DataSource {
                driver: DbDriver::Mysql,
                properties,
                ..Default::default()
            })
        };
        let setup = mysql(vec![
            property("sql_mode", "ANSI'; DROP TABLE t"),
            property("wait_timeout", "60"),
        ])
        .unwrap();
        assert_eq!(
            setup.statements,
            [
                "SET SESSION sql_mode = 'ANSI''; DROP TABLE t'",
                "SET SESSION wait_timeout = 60"
            ]
        );
        assert!(mysql(vec![property("a = 1; DROP TABLE t; SET b", "1")]).is_err());
        assert!(mysql(vec![property("connect_timeout", "0")]).is_err());
        let source = DataSource {
            driver: DbDriver::Mysql,
            time_zone: "UTC'; DROP".into(),
            ..Default::default()
        };
        assert!(mysql_options(&source, &Setup::default(), None).is_err());
        let charset = Setup {
            charset: Some("utf8'".into()),
            ..Setup::default()
        };
        assert!(mysql_options(&DataSource::default(), &charset, None).is_err());
    }

    #[test]
    fn servers_get_exactly_the_settings_of_the_source() {
        for (ssl, postgres, mysql) in [
            (
                DbSslMode::VerifyFull,
                PgSslMode::VerifyFull,
                MySqlSslMode::VerifyIdentity,
            ),
            (
                DbSslMode::VerifyCa,
                PgSslMode::VerifyCa,
                MySqlSslMode::VerifyCa,
            ),
            (
                DbSslMode::Require,
                PgSslMode::Require,
                MySqlSslMode::Required,
            ),
            (
                DbSslMode::Prefer,
                PgSslMode::Prefer,
                MySqlSslMode::Preferred,
            ),
            (
                DbSslMode::Disable,
                PgSslMode::Disable,
                MySqlSslMode::Disabled,
            ),
        ] {
            let source = DataSource {
                host: "db.example".into(),
                user: "ann".into(),
                ssl,
                ..Default::default()
            };
            let setup = Setup::of(&source).unwrap();
            let options = postgres_options(&source, &setup, Some("x")).unwrap();
            assert!(
                std::mem::discriminant(&options.get_ssl_mode())
                    == std::mem::discriminant(&postgres)
            );
            assert_eq!(
                (options.get_host(), options.get_port()),
                ("db.example", 5432)
            );
            assert_eq!(
                (options.get_username(), options.get_database()),
                ("ann", Some("ann"))
            );
            assert_eq!(options.get_application_name(), Some(APPLICATION_NAME));
            let options = mysql_options(&source, &setup, Some("x")).unwrap();
            assert!(
                std::mem::discriminant(&options.get_ssl_mode()) == std::mem::discriminant(&mysql)
            );
            assert_eq!(
                (options.get_host(), options.get_port()),
                ("db.example", 3306)
            );
        }
    }
}
