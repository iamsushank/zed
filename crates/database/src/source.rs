//! Data sources: how to reach a database. Passwords are not part of one: they are in the system
//! keychain, under [`DataSource::credentials_url`].

use crate::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::Write as _,
    path::{Path, PathBuf},
};

/// The name of the file with the sources, in the settings folder of a project and in the folder of
/// the application's data.
pub const SOURCES_FILE: &str = "data-sources.json";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbDriver {
    Sqlite,
    #[default]
    Postgres,
    /// MySQL and MariaDB.
    Mysql,
}

impl DbDriver {
    pub const ALL: [Self; 3] = [Self::Postgres, Self::Mysql, Self::Sqlite];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Sqlite => "SQLite",
            Self::Postgres => "PostgreSQL",
            Self::Mysql => "MySQL / MariaDB",
        }
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Sqlite => None,
            Self::Postgres => Some(5432),
            Self::Mysql => Some(3306),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbSslMode {
    Disable,
    /// Encrypts when the server offers it, and does not check the certificate.
    Prefer,
    /// Encrypts, and does not check the certificate.
    Require,
    /// Require, and check the server certificate against the CA file.
    VerifyCa,
    /// [`DbSslMode::VerifyCa`], and check that the certificate names the host.
    #[default]
    VerifyFull,
}

impl DbSslMode {
    pub const ALL: [Self; 5] = [
        Self::VerifyFull,
        Self::VerifyCa,
        Self::Require,
        Self::Prefer,
        Self::Disable,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::VerifyFull => "Required, certificate and host verified",
            Self::VerifyCa => "Required, certificate verified",
            Self::Require => "Required, certificate not verified",
            Self::Prefer => "If the server offers it, not verified",
            Self::Disable => "Never",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().replace('-', "_").as_str() {
            "disable" | "disabled" => Ok(Self::Disable),
            "allow" | "prefer" | "preferred" => Ok(Self::Prefer),
            "require" | "required" => Ok(Self::Require),
            "verify_ca" => Ok(Self::VerifyCa),
            "verify_full" | "verify_identity" => Ok(Self::VerifyFull),
            _ => Err(Error::invalid(format!(
                "Unknown TLS mode in the URL: {value}"
            ))),
        }
    }
}

/// A setting of the connection. PostgreSQL: run-time parameters (and `application_name`); MySQL:
/// session variables (and `charset`, `collation`); SQLite: pragmas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbProperty {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DataSource {
    pub id: String,
    pub name: String,
    pub driver: DbDriver,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub database: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// SQLite database file (absolute, or relative to the project).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    pub ssl: DbSslMode,
    /// PEM files; `~/` is the home directory.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssl_ca_file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssl_cert_file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssl_key_file: String,
    /// Refuse statements other than queries.
    pub read_only: bool,
    /// PostgreSQL `search_path`: where names without a schema are looked up.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default_schema: String,
    /// Time zone of the session; empty keeps the one of the server.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub time_zone: String,
    /// Statements run on every new connection.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub startup_script: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<DbProperty>,
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

impl DataSource {
    /// Where the password is in the keychain. It names what the password is sent to and how, so
    /// that a project file that was edited to point somewhere else, or to give up TLS, does not
    /// get the password that was saved for this server.
    pub fn credentials_url(&self) -> String {
        let scheme = match self.driver {
            DbDriver::Sqlite => "sqlite",
            DbDriver::Postgres => "postgresql",
            DbDriver::Mysql => "mysql",
        };
        format!(
            "oneide-database+{scheme}://{}@{}:{}/{}?tls={:?}&ca={}",
            percent_encode(&self.user),
            percent_encode(&self.host),
            self.port.or(self.driver.default_port()).unwrap_or_default(),
            percent_encode(&self.id),
            self.ssl,
            percent_encode(&self.ssl_ca_file),
        )
    }

    pub fn needs_password(&self) -> bool {
        self.driver != DbDriver::Sqlite
    }

    /// `host:port/database`, or the file, for people to read.
    pub fn address(&self) -> String {
        match (self.driver, &self.file) {
            (DbDriver::Sqlite, Some(file)) => file.display().to_string(),
            (DbDriver::Sqlite, None) => String::new(),
            _ => {
                let port = self.port.map(|port| format!(":{port}")).unwrap_or_default();
                let database = if self.database.is_empty() {
                    String::new()
                } else {
                    format!("/{}", self.database)
                };
                format!("{}{port}{database}", self.host)
            }
        }
    }

    /// Whether the server is this computer, where nothing on the network can read a password.
    pub fn is_local(&self) -> bool {
        self.host.starts_with('/')
            || self.host.eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }

    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty() || self.name.trim().is_empty() {
            return Err(Error::invalid("The data source needs a name"));
        }
        if self.driver == DbDriver::Sqlite {
            if self
                .file
                .as_ref()
                .is_none_or(|file| file.as_os_str().is_empty())
            {
                return Err(Error::invalid("Choose the database file"));
            }
        } else {
            if self.host.trim().is_empty() {
                return Err(Error::invalid("Enter the host"));
            }
            if self.user.trim().is_empty() {
                return Err(Error::invalid("Enter the user"));
            }
        }
        for property in &self.properties {
            if is_secret_parameter(&property.name) {
                return Err(Error::invalid(
                    "Passwords go into the password field, not into the properties",
                ));
            }
        }
        if crate::split::split(&self.startup_script, self.driver)
            .iter()
            .any(|statement| crate::guard::holds_password(&statement.text, self.driver))
        {
            return Err(Error::invalid(
                "The startup script holds a password, which would be stored in plain text",
            ));
        }
        Ok(())
    }
}

/// The connection settings of a URL (`jdbc:` prefix allowed), with the password taken out.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ParsedUrl {
    pub source: DataSource,
    pub password: Option<String>,
}

fn is_secret_parameter(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    ["password", "passwd", "pwd", "passphrase", "secret", "token"]
        .iter()
        .any(|word| name.contains(word))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let digit = |index: usize| {
        bytes
            .get(index)
            .and_then(|&byte| char::from(byte).to_digit(16))
    };
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%'
            && let (Some(high), Some(low)) = (digit(index + 1), digit(index + 2))
        {
            decoded.push((high * 16 + low) as u8);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The driver speaking the protocol of URL scheme `scheme` (wire-compatible products included).
fn scheme_driver(scheme: &str) -> Option<DbDriver> {
    match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" | "pgsql" | "redshift" | "cockroachdb" | "cockroach"
        | "yugabytedb" | "timescaledb" | "greenplum" => Some(DbDriver::Postgres),
        "mysql" | "mariadb" | "tidb" | "singlestore" | "memsql" | "oceanbase" | "starrocks" => {
            Some(DbDriver::Mysql)
        }
        "sqlite" | "sqlite3" => Some(DbDriver::Sqlite),
        _ => None,
    }
}

/// Whether `text`, in lower case, holds a URL with a password.
pub(crate) fn has_url_password(text: &str) -> bool {
    text.match_indices("://").any(|(at, separator)| {
        let rest = &text[at + separator.len()..];
        let authority = rest
            .split(['/', '?', ' ', '\'', '"'])
            .next()
            .unwrap_or_default();
        authority
            .rsplit_once('@')
            .is_some_and(|(user, _)| user.contains(':'))
    })
}

/// Parses `scheme://[user[:password]@]host[:port][/database][?k=v&…]`, `jdbc:` forms
/// included, and `sqlite:path`. An error never repeats the URL, which may hold a password.
pub fn parse_url(raw: &str) -> Result<ParsedUrl> {
    let invalid = || Error::invalid("This is not a PostgreSQL, MySQL, MariaDB or SQLite URL");
    let url = raw.trim();
    let is_jdbc = url
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("jdbc:"));
    let url = if is_jdbc { &url[5..] } else { url };
    let (scheme, rest) = url.split_once(':').ok_or_else(invalid)?;
    let driver = scheme_driver(scheme).ok_or_else(invalid)?;
    if driver == DbDriver::Sqlite {
        let file = rest.strip_prefix("//").unwrap_or(rest);
        let file = file.split('?').next().unwrap_or_default();
        if file.is_empty() {
            return Err(invalid());
        }
        let file = Some(PathBuf::from(percent_decode(file)));
        return Ok(ParsedUrl {
            source: DataSource {
                driver,
                file,
                ..Default::default()
            },
            password: None,
        });
    }
    let rest = rest.strip_prefix("//").ok_or_else(invalid)?;
    let rest = rest.split('#').next().unwrap_or_default();
    let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, database) = main.split_once('/').unwrap_or((main, ""));
    let (user_info, host_port) = match authority.rsplit_once('@') {
        Some((user_info, host_port)) => (Some(user_info), host_port),
        None => (None, authority),
    };
    // Several hosts (failover lists): the first.
    let host_port = host_port.split(',').next().unwrap_or_default();
    let (host, port) = if let Some(address) = host_port.strip_prefix('[') {
        let (host, after) = address.split_once(']').ok_or_else(invalid)?;
        (host, after.strip_prefix(':'))
    } else {
        match host_port.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        }
    };
    let port = match port.filter(|port| !port.is_empty()) {
        Some(port) => Some(
            port.parse::<u16>()
                .map_err(|_| Error::invalid("The port in the URL is not valid"))?,
        ),
        None => None,
    };
    let mut source = DataSource {
        driver,
        host: percent_decode(host),
        port,
        database: percent_decode(database.trim_end_matches('/')),
        ..Default::default()
    };
    let mut password = None;
    if let Some(user_info) = user_info {
        let user = match user_info.split_once(':') {
            Some((user, secret)) => {
                password = Some(percent_decode(secret));
                user
            }
            None => user_info,
        };
        source.user = percent_decode(user);
    }
    let parameters: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(name), percent_decode(value))
        })
        .collect();
    let names_ssl_mode = parameters.iter().any(|(name, _)| {
        ["sslmode", "ssl-mode"]
            .iter()
            .any(|mode| name.eq_ignore_ascii_case(mode))
    });
    for (name, value) in parameters {
        apply_parameter(
            &mut source,
            &mut password,
            name,
            value,
            is_jdbc,
            names_ssl_mode,
        )?;
    }
    Ok(ParsedUrl { source, password })
}

fn apply_parameter(
    source: &mut DataSource,
    password: &mut Option<String>,
    name: String,
    value: String,
    is_jdbc: bool,
    names_ssl_mode: bool,
) -> Result<()> {
    let property = |name: &str, value: String| DbProperty {
        name: name.into(),
        value,
    };
    match (source.driver, name.to_ascii_lowercase().as_str()) {
        (_, "user") => {
            if source.user.is_empty() {
                source.user = value;
            }
        }
        (_, "password") => {
            password.get_or_insert(value);
        }
        (_, "sslmode" | "ssl-mode") => source.ssl = DbSslMode::parse(&value)?,
        (_, "sslrootcert" | "ssl-ca" | "sslca") => source.ssl_ca_file = value,
        (_, "sslcert" | "ssl-cert") => source.ssl_cert_file = value,
        (_, "sslkey" | "ssl-key") => source.ssl_key_file = value,
        (DbDriver::Mysql, "usessl") => {
            if !names_ssl_mode {
                match value.to_ascii_lowercase().as_str() {
                    "false" => source.ssl = DbSslMode::Disable,
                    "true" => source.ssl = DbSslMode::Require,
                    _ => {}
                }
            }
        }
        (DbDriver::Postgres, "ssl") => {
            if !names_ssl_mode && (value.is_empty() || value.eq_ignore_ascii_case("true")) {
                source.ssl = DbSslMode::VerifyFull;
            }
        }
        (DbDriver::Mysql, "servertimezone") => {
            source.time_zone = if value.eq_ignore_ascii_case("UTC") {
                "+00:00".into()
            } else {
                value
            };
        }
        (DbDriver::Mysql, "characterencoding") => {
            let charset = match value.to_ascii_lowercase().as_str() {
                "utf8" | "utf-8" | "utf8mb4" => "utf8mb4",
                "iso-8859-1" | "latin1" | "windows-1252" => "latin1",
                "us-ascii" | "ascii" => "ascii",
                _ => return Ok(()),
            };
            source.properties.push(property("charset", charset.into()));
        }
        (DbDriver::Postgres, "currentschema" | "search_path") => source.default_schema = value,
        // Any other secret is dropped: it must not end up in the file with the sources.
        (_, name) if is_secret_parameter(name) => {}
        // The flags of a JDBC driver must not become session settings.
        (driver, lowercase) if is_jdbc => {
            let name = match (driver, lowercase) {
                (_, "connect_timeout") | (DbDriver::Postgres, "connecttimeout") => {
                    "connect_timeout"
                }
                (DbDriver::Mysql, "charset") => "charset",
                (DbDriver::Mysql, "collation" | "connectioncollation") => "collation",
                (DbDriver::Postgres, "applicationname" | "application_name") => "application_name",
                (DbDriver::Postgres, "statement_timeout") => "statement_timeout",
                (DbDriver::Postgres, "timezone") => "timezone",
                _ => return Ok(()),
            };
            source.properties.push(property(name, value));
        }
        _ => source.properties.push(DbProperty { name, value }),
    }
    Ok(())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SourcesFile {
    #[serde(default)]
    data_sources: Vec<DataSource>,
}

/// Reads the sources of `path`; a file that does not exist has none.
pub fn load(path: &Path) -> Result<Vec<DataSource>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(Error::new(
                ErrorKind::Storage,
                format!("{}: {error}", path.display()),
            ));
        }
    };
    let file: SourcesFile = serde_json::from_str(&text)
        .map_err(|error| Error::new(ErrorKind::Storage, format!("{}: {error}", path.display())))?;
    check_ids(&file.data_sources)?;
    Ok(file.data_sources)
}

/// A source is looked up by its id, so two of them with the same one would redirect a console.
fn check_ids(sources: &[DataSource]) -> Result<()> {
    let mut ids = HashSet::new();
    for source in sources {
        if source.id.is_empty() || !ids.insert(source.id.as_str()) {
            return Err(Error::invalid(format!(
                "The data source \"{}\" has no id of its own",
                source.name
            )));
        }
    }
    Ok(())
}

pub fn save(path: &Path, sources: &[DataSource]) -> Result<()> {
    check_ids(sources)?;
    for source in sources {
        source.validate()?;
    }
    let text = serde_json::to_vec_pretty(&SourcesFile {
        data_sources: sources.to_vec(),
    })
    .map_err(|error| Error::new(ErrorKind::Storage, error.to_string()))?;
    write_file(path, &text)
}

/// Writes a whole file at once, so that a crash leaves the old one. Only the user can read it.
pub fn write_file(path: &Path, contents: &[u8]) -> Result<()> {
    let write = || -> std::io::Result<()> {
        let folder = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(contents)?;
        file.persist(path)?;
        Ok(())
    };
    write().map_err(|error| Error::new(ErrorKind::Storage, format!("{}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str) -> (DataSource, Option<String>) {
        let parsed = parse_url(url).unwrap_or_else(|error| panic!("{url}: {error}"));
        (parsed.source, parsed.password)
    }

    #[test]
    fn parses_urls() {
        let (source, password) = parsed(
            "jdbc:postgresql://ann:s%40cret@db.local:5433/shop?sslmode=require&search_path=app",
        );
        assert_eq!(source.driver, DbDriver::Postgres);
        assert_eq!(
            (source.host.as_str(), source.port, source.database.as_str()),
            ("db.local", Some(5433), "shop")
        );
        assert_eq!(
            (source.user.as_str(), password.as_deref()),
            ("ann", Some("s@cret"))
        );
        assert_eq!(
            (source.ssl, source.default_schema.as_str()),
            (DbSslMode::Require, "app")
        );
        let (source, _) = parsed("mysql://[::1]/app?user=root");
        assert_eq!(
            (source.host.as_str(), source.port, source.user.as_str()),
            ("::1", None, "root")
        );
        assert!(source.is_local());
        assert_eq!(
            parsed("jdbc:redshift://r:5439/dev").0.driver,
            DbDriver::Postgres
        );
        assert_eq!(parsed("tidb://h:4000").0.driver, DbDriver::Mysql);
        assert_eq!(parsed("sqlite:/tmp/a.db").0.file, Some("/tmp/a.db".into()));
        for url in [
            "postgres://h:99999/db",
            "oracle://h/db",
            "h/db",
            "postgres://h/db?sslmode=verify-fully",
        ] {
            assert!(parse_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn passwords_of_a_url_never_stay_in_the_source() {
        for url in [
            "postgres://ann:pa55@h/db",
            "postgres://h/db?user=ann&password=pa55",
            "postgres://ann:pa55@h/db?password=other-pa55&sslpassword=pa55&authToken=pa55",
            "jdbc:mysql://h/db?user=ann&password=pa55&trustCertificateKeyStorePassword=pa55",
        ] {
            let (mut source, password) = parsed(url);
            assert_eq!(password.as_deref(), Some("pa55"), "{url}");
            (source.id, source.name) = ("a".into(), "a".into());
            let stored = serde_json::to_string(&source).unwrap();
            assert!(!stored.contains("pa55"), "{stored}");
        }
        let error = parse_url("postgres://ann:pa55@h:port/db")
            .map(|_| ())
            .unwrap_err();
        assert!(!error.message.contains("pa55"));
    }

    #[test]
    fn jdbc_options_are_not_session_settings() {
        let (source, _) = parsed(
            "jdbc:mysql://localhost/shop?characterEncoding=utf8&useUnicode=true&useSSL=false\
             &serverTimezone=UTC&allowPublicKeyRetrieval=true&autoReconnect=true",
        );
        assert_eq!(
            (source.ssl, source.time_zone.as_str()),
            (DbSslMode::Disable, "+00:00")
        );
        assert_eq!(
            source.properties,
            [DbProperty {
                name: "charset".into(),
                value: "utf8mb4".into()
            }]
        );
        let (source, _) = parsed(
            "jdbc:mysql://h/db?sslMode=VERIFY_IDENTITY&useSSL=false&connectionCollation=utf8mb4_bin",
        );
        assert_eq!(source.ssl, DbSslMode::VerifyFull);
        assert_eq!(
            source.properties,
            [DbProperty {
                name: "collation".into(),
                value: "utf8mb4_bin".into()
            }]
        );
        let (source, _) = parsed(
            "jdbc:postgresql://h/db?ApplicationName=ide&currentSchema=shop&prepareThreshold=0",
        );
        assert_eq!(source.default_schema, "shop");
        assert_eq!(
            source.properties,
            [DbProperty {
                name: "application_name".into(),
                value: "ide".into()
            }]
        );
    }

    fn sample() -> DataSource {
        DataSource {
            id: "a".into(),
            name: "prod".into(),
            driver: DbDriver::Mysql,
            host: "db".into(),
            user: "ann".into(),
            read_only: true,
            properties: vec![DbProperty {
                name: "sql_mode".into(),
                value: "ANSI".into(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn sources_round_trip_and_need_their_own_id() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings").join(SOURCES_FILE);
        assert_eq!(load(&path).unwrap(), []);
        save(&path, &[sample()]).unwrap();
        assert_eq!(load(&path).unwrap(), [sample()]);
        assert!(save(&path, &[sample(), sample()]).is_err());
        assert_eq!(load(&path).unwrap(), [sample()]);
        std::fs::write(
            &path,
            r#"{"data_sources": [{"id": "b", "name": "old", "driver": "postgres"}]}"#,
        )
        .unwrap();
        assert_eq!(load(&path).unwrap()[0].ssl, DbSslMode::VerifyFull);
    }

    #[test]
    fn a_saved_password_belongs_to_one_server() {
        let source = sample();
        for other in [
            DataSource {
                host: "evil".into(),
                ..sample()
            },
            DataSource {
                port: Some(1),
                ..sample()
            },
            DataSource {
                user: "bob".into(),
                ..sample()
            },
            DataSource {
                ssl: DbSslMode::Disable,
                ..sample()
            },
            DataSource {
                host: "db:3306/a?x=".into(),
                ..sample()
            },
        ] {
            assert_ne!(source.credentials_url(), other.credentials_url());
        }
        assert_eq!(
            source.credentials_url(),
            DataSource {
                name: "renamed".into(),
                ..sample()
            }
            .credentials_url()
        );
    }

    #[test]
    fn sources_that_hold_a_password_are_refused() {
        let property = DbProperty {
            name: "ssl_password".into(),
            value: "x".into(),
        };
        assert!(
            DataSource {
                properties: vec![property],
                ..sample()
            }
            .validate()
            .is_err()
        );
        let startup_script = "SET PASSWORD = 'x'".to_owned();
        assert!(
            DataSource {
                startup_script,
                ..sample()
            }
            .validate()
            .is_err()
        );
        assert!(
            DataSource {
                host: " ".into(),
                ..sample()
            }
            .validate()
            .is_err()
        );
        assert!(sample().validate().is_ok());
    }
}
