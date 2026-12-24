//! Response history: exchanges are saved in a folder of the data folder of the application, never
//! in the project, newest first. The number of entries and their size are limited.
//!
//! Credentials do not reach the disk: the values of [`SECRET_HEADERS`], of the private environment
//! file, the values that scripts set and the password in a URL are replaced. The body of a response
//! is saved as received.

use crate::exec::{HttpResponse, PreparedRequest};
use crate::script::{HttpPreScriptResult, HttpScriptResult};
use crate::{Error, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub const MAX_ENTRIES: usize = 100;
/// The oldest entries are dropped when all of them take more than this.
pub const MAX_TOTAL_BYTES: u64 = 100 << 20;
/// What the history has in place of a credential.
pub const REDACTED: &str = "***";

const SECRET_HEADERS: [&str; 7] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "cookie2",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
];
const INDEX: &str = "index.json";
const BODY_EXTENSION: &str = "body";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: String,
    /// Unix epoch, ms.
    pub time_ms: f64,
    pub name: Option<String>,
    pub method: String,
    pub url: String,
    /// `None` when the request failed.
    pub status: Option<u16>,
    pub total_ms: Option<f64>,
    /// The `.http` file the request came from.
    pub file: Option<PathBuf>,
    pub error: Option<String>,
}

/// One request with its outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpExchange {
    pub entry: HistoryEntry,
    pub request: PreparedRequest,
    pub response: Option<HttpResponse>,
    /// Response-handler script outcome; absent when the request had no handlers
    /// or when reading history written before scripts existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<HttpScriptResult>,
    /// Pre-request script logs. Absent when the request had no pre-request script,
    /// or when reading history written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_script: Option<HttpPreScriptResult>,
}

pub struct History {
    dir: PathBuf,
    max_total_bytes: u64,
    lock: Mutex<()>,
}

impl History {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_total_bytes: MAX_TOTAL_BYTES,
            lock: Mutex::new(()),
        }
    }

    fn read_index(&self) -> Result<Vec<HistoryEntry>> {
        let path = self.dir.join(INDEX);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                Error::internal(format!(
                    "cannot read the request history {}: {error}",
                    path.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(file_error(&path, error)),
        }
    }

    fn file(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(Error::invalid("invalid history id"));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    pub fn list(&self) -> Result<Vec<HistoryEntry>> {
        let _guard = self.lock.lock();
        self.read_index()
    }

    pub fn get(&self, id: &str) -> Result<HttpExchange> {
        let _guard = self.lock.lock();
        let path = self.file(id)?;
        let text = std::fs::read_to_string(&path).map_err(|error| file_error(&path, error))?;
        let mut exchange: HttpExchange = serde_json::from_str(&text)
            .map_err(|error| Error::internal(format!("corrupt history entry: {error}")))?;
        if let Some(response) = &mut exchange.response {
            let path = path.with_extension(BODY_EXTENSION);
            match std::fs::read(&path) {
                Ok(bytes) => response.bytes = Some(bytes.into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(file_error(&path, error)),
            }
        }
        Ok(exchange)
    }

    /// Saves `exchange` without its credentials, dropping the oldest entries beyond
    /// [`MAX_ENTRIES`] and [`MAX_TOTAL_BYTES`]. Returns the saved entries.
    pub fn add(&self, exchange: &HttpExchange) -> Result<Vec<HistoryEntry>> {
        let _guard = self.lock.lock();
        create_private_dir(&self.dir).map_err(|error| file_error(&self.dir, error))?;
        let mut index = self.read_index()?;
        let exchange = redacted(exchange);
        let json =
            serde_json::to_string(&exchange).map_err(|error| Error::internal(error.to_string()))?;
        let path = self.file(&exchange.entry.id)?;
        self.write_private(&path, json.as_bytes())?;
        if let Some(bytes) = exchange
            .response
            .as_ref()
            .and_then(|response| response.bytes.as_ref())
        {
            self.write_private(&path.with_extension(BODY_EXTENSION), bytes)?;
        }
        index.insert(0, exchange.entry);
        let mut total = 0;
        let mut kept = 0;
        for entry in index.iter().take(MAX_ENTRIES) {
            let path = self.file(&entry.id)?;
            total += file_size(&path) + file_size(&path.with_extension(BODY_EXTENSION));
            if total > self.max_total_bytes && kept > 0 {
                break;
            }
            kept += 1;
        }
        let dropped = index.split_off(kept);
        // The index goes first: an entry without its files would be shown and fail to open.
        self.write_index(&index)?;
        for entry in dropped {
            self.remove_files(&entry.id)?;
        }
        Ok(index)
    }

    fn write_index(&self, index: &[HistoryEntry]) -> Result<()> {
        let json = serde_json::to_string_pretty(index)
            .map_err(|error| Error::internal(error.to_string()))?;
        self.write_private(&self.dir.join(INDEX), json.as_bytes())
    }

    /// The temporary file is readable by its owner only, and so is the file it becomes.
    fn write_private(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let write = || {
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            file.write_all(bytes)?;
            file.persist(path)?;
            Ok(())
        };
        write().map_err(|error| file_error(path, error))
    }

    fn remove_files(&self, id: &str) -> Result<()> {
        let path = self.file(id)?;
        for path in [path.with_extension(BODY_EXTENSION), path] {
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(file_error(&path, error));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Deletes the folder, with files that a damaged index no longer names.
    pub fn clear(&self) -> Result<()> {
        let _guard = self.lock.lock();
        match std::fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(file_error(&self.dir, error))
            }
            _ => Ok(()),
        }
    }
}

fn file_error(path: &Path, error: std::io::Error) -> Error {
    Error::internal(format!("{}: {error}", path.display()))
}

fn file_size(path: &Path) -> u64 {
    path.metadata().map_or(0, |metadata| metadata.len())
}

fn redacted(exchange: &HttpExchange) -> HttpExchange {
    let mut exchange = exchange.clone();
    let secrets = with_encoded_forms(std::mem::take(&mut exchange.request.secrets));
    let text = |text: &str| {
        secrets.iter().fold(text.to_owned(), |text, secret| {
            text.replace(secret, REDACTED)
        })
    };
    let url = |url: &str| without_password(&text(url));
    let headers = |headers: &mut Vec<(String, String)>| {
        for (name, value) in headers {
            *value = if SECRET_HEADERS
                .iter()
                .any(|secret| name.eq_ignore_ascii_case(secret))
            {
                REDACTED.to_owned()
            } else {
                text(value)
            };
        }
    };
    exchange.entry.url = url(&exchange.entry.url);
    exchange.entry.error = exchange.entry.error.as_deref().map(text);
    exchange.request.url = url(&exchange.request.url);
    headers(&mut exchange.request.headers);
    exchange.request.body = exchange
        .request
        .body
        .map(|body| text(&body.display()).into());
    if let Some(response) = &mut exchange.response {
        headers(&mut response.headers);
        for redirect in &mut response.redirects {
            redirect.location = url(&redirect.location);
        }
    }
    let texts = |texts: &mut Vec<String>| {
        for line in texts {
            *line = text(line);
        }
    };
    if let Some(script) = &mut exchange.pre_script {
        texts(&mut script.logs);
    }
    if let Some(script) = &mut exchange.script {
        texts(&mut script.logs);
        script.error = script.error.as_deref().map(text);
        for test in &mut script.tests {
            test.name = text(&test.name);
            test.message = test.message.as_deref().map(text);
        }
    }
    exchange
}

/// A redirect can bring back a value that was sent, as it is written in a URL.
fn with_encoded_forms(secrets: Vec<String>) -> Vec<String> {
    let mut forms = Vec::new();
    for secret in secrets {
        if let Ok(mut url) = reqwest::Url::parse("https://localhost/") {
            url.set_query(Some(&secret));
            forms.extend(url.query().map(str::to_owned));
            url.set_query(None);
            url.query_pairs_mut().append_key_only(&secret);
            if let Some(encoded) = url.query() {
                forms.push(encoded.to_owned());
                forms.push(encoded.replace('+', "%20"));
            }
        }
        forms.push(secret);
    }
    // A form that contains another one has to be replaced first.
    forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    forms.dedup();
    forms
}

fn without_password(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    match authority.rsplit_once('@') {
        Some((credentials, host)) => match credentials.split_once(':') {
            Some((user, _)) => format!("{scheme}://{user}:{REDACTED}@{host}{path}"),
            None => url.to_owned(),
        },
        None => url.to_owned(),
    }
}

/// Bodies can hold credentials too: keep them owner-only.
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(id: &str) -> HttpExchange {
        HttpExchange {
            entry: HistoryEntry {
                id: id.into(),
                time_ms: 1.0,
                name: None,
                method: "GET".into(),
                url: "http://x".into(),
                status: Some(200),
                total_ms: Some(3.0),
                file: None,
                error: None,
            },
            request: PreparedRequest {
                name: None,
                method: "GET".into(),
                url: "http://x".into(),
                headers: vec![],
                body: None,
                secrets: vec![],
            },
            response: None,
            script: None,
            pre_script: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn history_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("h");
        History::new(dir.clone()).add(&exchange("a")).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("a.json")), 0o600);
        assert_eq!(mode(&dir.join(INDEX)), 0o600);
    }

    #[test]
    fn stores_newest_first_and_caps() {
        let tmp = tempfile::tempdir().unwrap();
        let h = History::new(tmp.path().join("h"));
        for i in 0..MAX_ENTRIES + 3 {
            h.add(&exchange(&format!("e{i}"))).unwrap();
        }
        let list = h.list().unwrap();
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0].id, format!("e{}", MAX_ENTRIES + 2));
        assert!(h.get("e0").is_err());
        assert_eq!(h.get("e5").unwrap().entry.id, "e5");
        assert!(h.get("../x").is_err());
        h.clear().unwrap();
        assert!(h.list().unwrap().is_empty());
    }

    #[test]
    fn history_without_pre_script_reads_as_none() {
        let json = r#"{"entry":{"id":"e1","timeMs":1.0,"name":null,"method":"GET","url":"http://x","status":200,"totalMs":3.0,"file":null,"error":null},"request":{"name":null,"method":"GET","url":"http://x","headers":[],"body":null},"response":null,"skippedHandlers":true}"#;
        let exchange: HttpExchange = serde_json::from_str(json).unwrap();
        assert!(exchange.pre_script.is_none() && exchange.script.is_none());
        assert!(!serde_json::to_string(&exchange).unwrap().contains("cript"));
    }

    #[test]
    fn the_output_of_scripts_is_saved_without_the_values_they_set() {
        let tmp = tempfile::tempdir().unwrap();
        let h = History::new(tmp.path().join("h"));
        let mut saved = exchange("p1");
        saved.request.secrets = vec!["token-1".into()];
        saved.pre_script = Some(HttpPreScriptResult {
            logs: vec!["signed".into(), "with token-1".into()],
        });
        saved.script = Some(HttpScriptResult {
            tests: vec![crate::HttpScriptTest {
                name: "has token-1".into(),
                passed: false,
                message: Some("not token-1".into()),
            }],
            logs: vec!["got token-1".into()],
            error: Some("no token-1".into()),
        });
        h.add(&saved).unwrap();
        let loaded = h.get("p1").unwrap();
        assert_eq!(loaded.pre_script.unwrap().logs, ["signed", "with ***"]);
        let script = loaded.script.unwrap();
        assert_eq!(script.logs, ["got ***"]);
        assert_eq!(script.error.as_deref(), Some("no ***"));
        assert_eq!(script.tests[0].name, "has ***");
        assert_eq!(script.tests[0].message.as_deref(), Some("not ***"));
    }

    fn response(bytes: &[u8]) -> HttpResponse {
        HttpResponse {
            status: 200,
            status_text: "OK".into(),
            version: "HTTP/1.1".into(),
            headers: vec![("Set-Cookie".into(), "session=cookie-value".into())],
            content_type: Some("image/png".into()),
            redirects: vec![],
            body: None,
            bytes: Some(bytes.into()),
            undecoded: None,
            size: bytes.len() as f64,
            truncated: false,
            ttfb_ms: 1.0,
            total_ms: 1.0,
        }
    }

    #[test]
    fn credentials_do_not_reach_the_disk() {
        let folder = tempfile::tempdir().unwrap();
        let history = History::new(folder.path().join("history"));
        let mut saved = exchange("a");
        saved.request.secrets = vec!["private-value".into()];
        saved.request.url = "https://bob:url-password@x.test/?key=private-value".into();
        saved.entry.url = saved.request.url.clone();
        saved.request.headers = vec![
            ("authorization".into(), "Bearer token-value".into()),
            ("Cookie".into(), "id=cookie-value".into()),
            ("X-Signature".into(), "v1 private-value".into()),
            ("Accept".into(), "text/plain".into()),
        ];
        saved.request.body = Some("{\"password\": \"private-value\"}".into());
        saved.entry.error = Some("cannot use private-value".into());
        saved.response = Some(response(b"\x89PNG"));
        history.add(&saved).unwrap();

        for file in std::fs::read_dir(folder.path().join("history")).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            for secret in [
                "private-value",
                "url-password",
                "token-value",
                "cookie-value",
            ] {
                assert!(!text.contains(secret), "{secret} in {text}");
            }
        }
        let loaded = history.get("a").unwrap();
        assert_eq!(loaded.request.url, "https://bob:***@x.test/?key=***");
        assert_eq!(loaded.request.headers[3].1, "text/plain");
        assert_eq!(loaded.response.unwrap().body_bytes(), b"\x89PNG");
    }

    #[test]
    fn credentials_in_the_url_of_a_redirect_do_not_reach_the_disk() {
        let folder = tempfile::tempdir().unwrap();
        let history = History::new(folder.path().join("history"));
        let mut saved = exchange("a");
        saved.request.secrets = vec!["p@ss w/rd+1".into()];
        let mut with_redirects = response(b"");
        with_redirects.redirects = [
            "https://x.test/?key=p@ss w/rd+1",
            "https://x.test/?key=p@ss%20w/rd+1",
            "https://x.test/?key=p%40ss+w%2Frd%2B1",
            "https://x.test/?key=p%40ss%20w%2Frd%2B1",
        ]
        .map(|location| crate::exec::RedirectHop {
            status: 302,
            status_text: "Found".into(),
            location: location.into(),
        })
        .into();
        saved.response = Some(with_redirects);
        history.add(&saved).unwrap();

        for redirect in history.get("a").unwrap().response.unwrap().redirects {
            assert_eq!(redirect.location, "https://x.test/?key=***");
        }
    }

    #[test]
    fn the_total_size_is_limited() {
        let folder = tempfile::tempdir().unwrap();
        let mut history = History::new(folder.path().join("history"));
        history.max_total_bytes = 25_000;
        for id in ["a", "b", "c"] {
            let mut saved = exchange(id);
            saved.response = Some(response(&[0; 10_000]));
            history.add(&saved).unwrap();
        }
        let ids: Vec<String> = history
            .list()
            .unwrap()
            .into_iter()
            .map(|entry| entry.id)
            .collect();
        assert_eq!(ids, ["c", "b"]);
        assert!(!folder.path().join("history/a.json").exists());
        assert!(!folder.path().join("history/a.body").exists());
        // One entry over the limit is still kept.
        let mut saved = exchange("d");
        saved.response = Some(response(&[0; 30_000]));
        history.add(&saved).unwrap();
        assert_eq!(history.list().unwrap().len(), 1);
    }
}
