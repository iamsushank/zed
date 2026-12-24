//! Preparing (substitution, body includes) and executing requests.

use crate::body::RequestBody;
use crate::charset;
use crate::client::{describe, with_scheme};
use crate::env::{Environments, Resolver};
use crate::parse::{BodyPart, RawRequest};
use crate::{CancellationToken, Error, Result};
use async_compression::futures::bufread::{GzipDecoder, ZlibDecoder, ZstdDecoder};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::io::BufReader;
use futures::{AsyncRead, AsyncReadExt as _, TryStreamExt as _};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// Bodies above this are cut (the full size is still reported).
pub const MAX_BODY: usize = 16 * 1024 * 1024;

/// Redirects followed per request; beyond this the redirect response itself is
/// returned (the JetBrains HTTP Client follows the same number).
pub const MAX_REDIRECTS: usize = 50;

/// Responses whose `Location` is followed: 301, 302, 303, 307 and 308, the set
/// the JetBrains HTTP Client redirects on.
const REDIRECT_STATUSES: [u16; 5] = [301, 302, 303, 307, 308];

/// Request headers not re-sent to a redirect on another host. IntelliJ's HTTP
/// Client strips the same set and restores it when the redirect stays on the
/// original host.
const SENSITIVE_HEADERS: [&str; 6] = [
    "authorization",
    "cookie",
    "cookie2",
    "www-authenticate",
    "proxy-authorization",
    "host",
];

/// Request headers that describe a body, not re-sent when a redirect drops the body.
const BODY_HEADERS: [&str; 5] = [
    "content-type",
    "content-length",
    "content-encoding",
    "transfer-encoding",
    "expect",
];

/// A request ready to send: variables substituted, includes read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedRequest {
    pub name: Option<String>,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<RequestBody>,
    /// Values of the private environment file, and values that scripts set, which the history must
    /// not keep. Never saved.
    #[serde(skip)]
    pub secrets: Vec<String>,
}

/// One followed redirect: the response and the `Location` it pointed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedirectHop {
    pub status: u16,
    pub status_text: String,
    pub location: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpResponse {
    pub status: u16,
    pub status_text: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub content_type: Option<String>,
    /// Followed redirects, first hop first; empty when not redirected.
    #[serde(default)]
    pub redirects: Vec<RedirectHop>,
    /// Body as text, in the encoding the response declares (UTF-8 when it declares none); `None`
    /// for binary bodies.
    pub body: Option<String>,
    /// The body as received (after decompression), when it differs from [`Self::body`]. The history
    /// keeps it in a file of its own.
    #[serde(skip)]
    pub bytes: Option<Arc<[u8]>>,
    /// The `Content-Encoding` that is not supported, when the body is still compressed.
    #[serde(default)]
    pub undecoded: Option<String>,
    /// Size in bytes as received (after decompression).
    pub size: f64,
    pub truncated: bool,
    /// Request start → response headers.
    pub ttfb_ms: f64,
    /// Request start → body fully read.
    pub total_ms: f64,
}

impl HttpResponse {
    /// The body as received, up to [`MAX_BODY`].
    pub fn body_bytes(&self) -> &[u8] {
        match (&self.bytes, &self.body) {
            (Some(bytes), _) => bytes,
            (None, Some(body)) => body.as_bytes(),
            (None, None) => &[],
        }
    }
}

/// Variable layers for one request run, including the dynamic-variable cache shared
/// with a pre-request script's `tryGetSubstituted`.
pub(crate) struct Substitution<'a> {
    pub budget: Rc<crate::budget::Budget>,
    pub file_vars: &'a [(String, String)],
    pub envs: &'a Environments,
    pub env: Option<&'a str>,
    pub globals: &'a HashMap<String, String>,
    pub base_dir: Option<&'a Path>,
    pub request_vars: &'a HashMap<String, String>,
    pub dynamic: &'a Rc<RefCell<HashMap<String, String>>>,
    pub overrides: &'a [(String, String)],
}

/// Substitutes variables and reads `< file` includes (relative to the request
/// file's folder). Fails on unresolved variables.
pub(crate) fn prepare_with(raw: &RawRequest, sub: &Substitution<'_>) -> Result<PreparedRequest> {
    let resolver = resolver_for(sub, raw);
    let mut missing = BTreeSet::new();
    let url = resolver.substitute(&raw.block.url, &mut missing);
    let headers = substituted_headers(raw, &resolver, &mut missing);
    resolver.budget.check()?;
    let body = fill_body(
        &raw.body,
        &headers,
        &resolver,
        sub.base_dir,
        &mut missing,
        Files::Sent,
    )?;
    resolver.budget.check()?;
    if !missing.is_empty() {
        let names: Vec<_> = missing.into_iter().collect();
        let hint = if sub.env.is_none() {
            " (no environment selected)"
        } else {
            ""
        };
        return Err(Error::invalid(format!(
            "unresolved variable(s): {}{hint}",
            names.join(", ")
        )));
    }
    let url = finalize_url(&url, &headers)?;
    Ok(PreparedRequest {
        name: raw.block.name.clone(),
        method: raw.block.method.clone(),
        url,
        headers,
        body: (!raw.body.is_empty()).then_some(body),
        secrets: secrets(sub, &resolver),
    })
}

/// A shorter value is likely to be part of unrelated text.
pub(crate) const MIN_SECRET_LENGTH: usize = 4;

fn secrets(sub: &Substitution<'_>, resolver: &Resolver<'_>) -> Vec<String> {
    let mut secrets: Vec<String> = sub
        .envs
        .private_values(sub.env)
        .map(|value| resolver.substitute(value, &mut BTreeSet::new()))
        .filter(|value| value.len() >= MIN_SECRET_LENGTH)
        .collect();
    sort_secrets(&mut secrets);
    secrets
}

fn sort_secrets(secrets: &mut Vec<String>) {
    // A secret that contains another one has to be replaced first.
    secrets.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    secrets.dedup();
}

impl PreparedRequest {
    /// Treats `values` like the values of the private environment file.
    pub(crate) fn add_secrets(&mut self, values: impl IntoIterator<Item = String>) {
        let values = values
            .into_iter()
            .filter(|value| value.len() >= MIN_SECRET_LENGTH);
        self.secrets.extend(values);
        sort_secrets(&mut self.secrets);
    }
}

/// `values` of scripts that name variables, as they are sent.
pub(crate) fn substituted_values(
    raw: &RawRequest,
    sub: &Substitution<'_>,
    values: &[String],
) -> Vec<String> {
    let resolver = resolver_for(sub, raw);
    values
        .iter()
        .filter(|value| value.contains("{{"))
        .map(|value| resolver.substitute(value, &mut BTreeSet::new()))
        .collect()
}

fn resolver_for<'a>(sub: &'a Substitution<'_>, raw: &RawRequest) -> Resolver<'a> {
    Resolver {
        file_vars: sub.file_vars,
        env: Rc::new(sub.envs.variables(sub.env)),
        globals: sub.globals,
        request_vars: sub.request_vars,
        env_first: sub.env.is_some(),
        dynamic: (!raw.pre_scripts.is_empty()).then(|| Rc::clone(sub.dynamic)),
        overrides: sub.overrides,
        budget: Rc::clone(&sub.budget),
    }
}

/// The body `request.body.tryGetSubstituted()` returns: what will be sent, with
/// non-UTF-8 file bytes shown as U+FFFD. Unknown `{{name}}` stay as written.
pub(crate) fn preview_substituted_body(
    body: &[BodyPart],
    headers: &[(String, String)],
    resolver: &Resolver<'_>,
    base_dir: Option<&Path>,
    root: Option<&Path>,
) -> std::result::Result<String, String> {
    if body.is_empty() {
        return Ok(String::new());
    }
    let mut missing = BTreeSet::new();
    let headers = preview_dependency(headers, "content-type", resolver);
    let files = Files::ShownToScript { root };
    let filled = fill_body(body, &headers, resolver, base_dir, &mut missing, files)
        .map_err(|e| e.message)?;
    Ok(filled.display())
}

/// Header value as it will be sent, including `Authorization: Basic` encoding.
pub(crate) fn preview_header(name: &str, value: &str, resolver: &Resolver<'_>) -> String {
    substituted_header(name, value, resolver, &mut BTreeSet::new())
}

/// URL as it will be sent. A relative URL without a `Host` header stays substituted.
pub(crate) fn preview_url(
    raw_url: &str,
    raw_headers: &[(String, String)],
    resolver: &Resolver<'_>,
) -> String {
    let mut missing = BTreeSet::new();
    let url = resolver.substitute(raw_url, &mut missing);
    if !url.starts_with('/') {
        return with_scheme(&url);
    }
    let headers = preview_dependency(raw_headers, "host", resolver);
    finalize_url(&url, &headers).unwrap_or(url)
}

fn preview_dependency(
    headers: &[(String, String)],
    name: &str,
    resolver: &Resolver<'_>,
) -> Vec<(String, String)> {
    headers
        .iter()
        .take_while(|_| resolver.budget.active())
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(key, value)| (key.clone(), preview_header(key, value, resolver)))
        .into_iter()
        .collect()
}

fn substituted_header(
    name: &str,
    value: &str,
    resolver: &Resolver<'_>,
    missing: &mut BTreeSet<String>,
) -> String {
    let mut substitute = |text: &str| resolver.substitute(text, missing);
    if name.eq_ignore_ascii_case("authorization")
        && let Some(basic) = basic_credentials(value, &mut substitute, &resolver.budget)
    {
        return basic;
    }
    substitute(value)
}

fn substituted_headers(
    raw: &RawRequest,
    resolver: &Resolver<'_>,
    missing: &mut BTreeSet<String>,
) -> Vec<(String, String)> {
    raw.headers
        .iter()
        .take_while(|(k, _)| {
            resolver
                .budget
                .charge(k.len() + size_of::<(String, String)>())
        })
        .map(|(k, v)| (k.clone(), substituted_header(k, v, resolver, missing)))
        .collect()
}

fn finalize_url(url: &str, headers: &[(String, String)]) -> Result<String> {
    if url.starts_with('/') {
        match headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host")) {
            Some((_, host)) => Ok(format!("http://{host}{url}")),
            None => Err(Error::invalid(format!(
                "relative URL {url} needs a Host header"
            ))),
        }
    } else {
        Ok(with_scheme(url))
    }
}

fn media_type(headers: &[(String, String)]) -> String {
    let content_type = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// What the files of a body are read for.
#[derive(Clone, Copy)]
enum Files<'a> {
    Sent,
    /// As text, and only the files in `root`: a script can choose the path through a variable, and
    /// must not read other files that way.
    ShownToScript {
        root: Option<&'a Path>,
    },
}

fn read_for_script(
    path: &Path,
    written: &str,
    root: Option<&Path>,
    budget: &crate::budget::Budget,
) -> Result<Vec<u8>> {
    let resolved = std::fs::canonicalize(path)
        .map_err(|e| Error::not_found(format!("cannot read {written}: {e}")))?;
    let is_inside = root
        .and_then(|root| std::fs::canonicalize(root).ok())
        .is_some_and(|root| resolved.starts_with(root));
    if !is_inside {
        return Err(Error::invalid(format!(
            "a script cannot read `{written}`: it is outside the project"
        )));
    }
    budget.read(&resolved)
}

fn fill_body(
    raw: &[BodyPart],
    headers: &[(String, String)],
    resolver: &Resolver<'_>,
    base_dir: Option<&Path>,
    missing: &mut BTreeSet<String>,
    files: Files<'_>,
) -> Result<RequestBody> {
    let media = media_type(headers);
    let form;
    let (parts, eol): (&[BodyPart], &str) = if media == "application/x-www-form-urlencoded" {
        form = form_parts(raw, &resolver.budget)?;
        (&form, "")
    } else if media.starts_with("multipart/") {
        // Multipart bodies delimit parts with CRLF per RFC 2046 §5.1; joining
        // with bare LF leaves servers (e.g. Tomcat) unable to find the boundary.
        (raw, "\r\n")
    } else {
        (raw, "\n")
    };
    let mut body = RequestBody::default();
    for (i, part) in parts.iter().enumerate() {
        resolver.budget.check()?;
        if i > 0 {
            resolver.budget.charge(eol.len());
            body.push_text(eol);
        }
        match part {
            BodyPart::Text(t) => {
                let text = resolver.substitute(t, missing);
                resolver.budget.check()?;
                body.push_text(&text);
            }
            BodyPart::File(p) => {
                let written = resolver.substitute(p, missing);
                let path = match base_dir {
                    Some(d) if Path::new(&written).is_relative() => d.join(&written),
                    _ => PathBuf::from(&written),
                };
                match files {
                    Files::Sent => body.push_file(&written, resolver.budget.read(&path)?),
                    Files::ShownToScript { root } => {
                        let bytes = read_for_script(&path, &written, root, &resolver.budget)?;
                        let text = String::from_utf8_lossy(&bytes);
                        resolver
                            .budget
                            .charge(text.len().saturating_sub(bytes.len()));
                        resolver.budget.check()?;
                        body.push_text(&text);
                    }
                }
            }
        }
    }
    Ok(body)
}

/// `Basic user password` encoded for the wire, as the JetBrains HTTP Client does. Split before
/// substitution: the value of a variable may contain spaces.
fn basic_credentials(
    value: &str,
    mut substitute: impl FnMut(&str) -> String,
    budget: &crate::budget::Budget,
) -> Option<String> {
    let mut words = vec![String::new()];
    let mut rest = value;
    let mut unmatched = false;
    while let Some(c) = rest.chars().next() {
        if words.len() > 3 || !budget.active() {
            return None;
        }
        let variable = if !unmatched && rest.starts_with("{{") {
            let end = rest.find("}}");
            unmatched = end.is_none();
            end.map(|end| end + 2)
        } else {
            None
        };
        let (text, after) = rest.split_at(variable.unwrap_or(c.len_utf8()));
        rest = after;
        match words.last_mut() {
            Some(word) if !c.is_whitespace() => word.push_str(text),
            Some(word) if word.is_empty() => {}
            _ => words.push(String::new()),
        }
    }
    let [scheme, user, password] = words.as_slice() else {
        return None;
    };
    if !substitute(scheme).eq_ignore_ascii_case("basic") {
        return None;
    }
    let user = substitute(user);
    let password = substitute(password);
    let len = user.len() + 1 + password.len();
    if !budget.charge(6 + len.div_ceil(3) * 4) {
        return Some(String::new());
    }
    Some(format!(
        "Basic {}",
        STANDARD.encode(format!("{user}:{password}"))
    ))
}

/// A form's body lines, to be joined with nothing between them. Forms are laid out one parameter
/// per line with spaces around `=` and `&` (`key1 = value1 &`, then `key2 = value2`, as IntelliJ
/// IDEA's "Put form-urlencoded parameters on separate lines" writes them), so each run of text
/// lines drops the whitespace around every `&` and the first `=` of a parameter. Whitespace inside
/// names and values, variable values and included files are sent as they are.
fn form_parts(parts: &[BodyPart], budget: &crate::budget::Budget) -> Result<Vec<BodyPart>> {
    let mut runs: Vec<BodyPart> = Vec::new();
    for part in parts {
        budget.check()?;
        match (runs.last_mut(), part) {
            (Some(BodyPart::Text(run)), BodyPart::Text(line)) => {
                run.push('\n');
                run.push_str(line);
            }
            _ => runs.push(part.clone()),
        }
    }
    for run in &mut runs {
        if let BodyPart::Text(text) = run {
            let mut trimmed = String::new();
            for (i, parameter) in text.split('&').enumerate() {
                budget.check()?;
                if i != 0 {
                    trimmed.push('&');
                }
                if let Some((name, value)) = parameter.split_once('=') {
                    trimmed.push_str(name.trim_ascii());
                    trimmed.push('=');
                    trimmed.push_str(value.trim_ascii());
                } else {
                    trimmed.push_str(parameter.trim_ascii());
                }
            }
            *text = trimmed;
        }
    }
    Ok(runs)
}

fn looks_textual(content_type: Option<&str>, bytes: &[u8]) -> bool {
    if let Some(ct) = content_type {
        let ct = ct.to_ascii_lowercase();
        if ct.starts_with("text/")
            || [
                "json",
                "xml",
                "html",
                "javascript",
                "x-www-form-urlencoded",
                "yaml",
                "csv",
                "graphql",
            ]
            .iter()
            .any(|k| ct.contains(k))
        {
            return true;
        }
        if ct.starts_with("image/")
            || ct.starts_with("audio/")
            || ct.starts_with("video/")
            || ct.contains("octet-stream")
        {
            return false;
        }
    }
    // Valid text in the declared encoding (UTF-8 when none) up to a possibly cut last character.
    let encoding = content_type
        .and_then(charset::from_content_type)
        .unwrap_or(encoding_rs::UTF_8);
    charset::starts_as_text(encoding, &bytes[..bytes.len().min(4096)])
}

/// Whether `url` has the same origin (scheme, host, and port) as `original`.
fn same_origin(original: &reqwest::Url, url: &reqwest::Url) -> bool {
    url.scheme() == original.scheme()
        && url.host_str() == original.host_str()
        && url.port_or_known_default() == original.port_or_known_default()
}

/// An `Accept-Encoding` value without Brotli, which cannot be decoded here. Commands copied from a
/// browser ask for it.
fn supported_encodings(value: &str) -> String {
    let supported: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|encoding| {
            let name = encoding.split(';').next().unwrap_or_default().trim();
            !name.eq_ignore_ascii_case("br")
        })
        .collect();
    if supported.is_empty() {
        "identity".to_owned()
    } else {
        supported.join(", ")
    }
}

/// The request for one hop: `req`'s headers and body against `url`, the
/// sensitive headers dropped when the redirect crosses to another origin
/// (different scheme, host, or port).
fn request_to(
    client: &reqwest::Client,
    method: &reqwest::Method,
    req: &PreparedRequest,
    body: Option<&RequestBody>,
    original: &reqwest::Url,
    url: &reqwest::Url,
) -> Result<reqwest::Request> {
    let keep_sensitive = same_origin(original, url);
    // The first request has every header as written.
    let is_redirect = original != url;
    let drop_body_headers = is_redirect && body.is_none() && req.body.is_some();
    let mut builder = client.request(method.clone(), url.clone());
    for (k, v) in &req.headers {
        let is_any_of = |names: &[&str]| names.iter().any(|name| k.eq_ignore_ascii_case(name));
        if !keep_sensitive
            && (is_any_of(&SENSITIVE_HEADERS)
                || req.secrets.iter().any(|secret| v.contains(secret)))
        {
            continue;
        }
        if drop_body_headers && is_any_of(&BODY_HEADERS) {
            continue;
        }
        if k.eq_ignore_ascii_case("accept-encoding") {
            builder = builder.header(k, supported_encodings(v));
        } else {
            builder = builder.header(k, v);
        }
    }
    if let Some(body) = body {
        builder = builder.body(body.to_bytes());
    }
    builder
        .build()
        .map_err(|e| Error::invalid(format!("invalid request: {}", describe(&e.without_url()))))
}

/// Fails as [`execute`] would when `req` cannot be put on the wire at all.
pub(crate) fn check_sendable(client: &reqwest::Client, req: &PreparedRequest) -> Result<()> {
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|_| Error::invalid(format!("invalid method {}", req.method)))?;
    let url = req
        .url
        .parse::<reqwest::Url>()
        .map_err(|e| Error::invalid(format!("invalid request: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::invalid(format!(
            "invalid request: unsupported URL scheme {}",
            url.scheme()
        )));
    }
    request_to(client, &method, req, None, &url, &url).map(drop)
}

/// Sends `request`; cancelled when `cancel` fires.
async fn send(
    client: &reqwest::Client,
    request: reqwest::Request,
    cancel: &CancellationToken,
) -> Result<reqwest::Response> {
    let send = client.execute(request);
    tokio::select! {
        r = send => r.map_err(|e| Error::transport(describe(&e.without_url()))),
        () = cancel.cancelled() => Err(Error::cancelled()),
    }
}

/// Sends `req`, following redirects the way the JetBrains HTTP Client does:
/// 301, 302, 303, 307 and 308 up to [`MAX_REDIRECTS`] times, `303` continuing
/// as `GET` without the body, the other statuses keeping the method and body —
/// so a `POST` redirected to `https` on the same host is re-sent as a `POST`.
/// Sensitive headers (Authorization, cookies, proxy credentials) are not
/// re-sent across hosts. The followed hops are reported in the response.
/// Cancelled when `cancel` fires.
pub async fn execute(
    client: &reqwest::Client,
    req: &PreparedRequest,
    cancel: &CancellationToken,
) -> Result<HttpResponse> {
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|_| Error::invalid(format!("invalid method {}", req.method)))?;
    let original = req
        .url
        .parse::<reqwest::Url>()
        .map_err(|e| Error::invalid(format!("invalid request: {e}")))?;
    let mut url = original.clone();
    let mut method = method;
    let mut body = req.body.as_ref();
    let mut redirects = Vec::new();
    let started = Instant::now();
    let mut response;
    loop {
        let request = request_to(client, &method, req, body, &original, &url)?;
        response = send(client, request, cancel).await?;
        let status = response.status();
        if redirects.len() >= MAX_REDIRECTS || !REDIRECT_STATUSES.contains(&status.as_u16()) {
            break;
        }
        let next = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|location| url.join(location).ok())
            .filter(|next| matches!(next.scheme(), "http" | "https"));
        let Some(next) = next else { break };
        redirects.push(RedirectHop {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_owned(),
            location: next.to_string(),
        });
        let downgrade = url.scheme() == "https" && next.scheme() == "http";
        let cross_origin_post = !same_origin(&original, &next)
            && method == reqwest::Method::POST
            && matches!(
                status,
                reqwest::StatusCode::MOVED_PERMANENTLY | reqwest::StatusCode::FOUND
            );
        if status == reqwest::StatusCode::SEE_OTHER || downgrade || cross_origin_post {
            method = reqwest::Method::GET;
            body = None;
        }
        url = next;
    }
    let ttfb = started.elapsed();
    let status = response.status();
    let version = format!("{:?}", response.version());
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut undecoded = None;
    let encoding = response
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let stream = BufReader::new(
        response
            .bytes_stream()
            .map_err(std::io::Error::other)
            .into_async_read(),
    );
    let mut reader: Pin<Box<dyn AsyncRead + Send>> = match encoding.as_str() {
        "gzip" | "x-gzip" => Box::pin(GzipDecoder::new(stream)),
        "deflate" => Box::pin(ZlibDecoder::new(stream)),
        "zstd" => Box::pin(ZstdDecoder::new(stream)),
        "" | "identity" => Box::pin(stream),
        _ => {
            undecoded = Some(encoding.clone());
            Box::pin(stream)
        }
    };
    let mut bytes = Vec::new();
    let mut size = 0usize;
    let mut buffer = vec![0; 32 * 1024];
    loop {
        let read = tokio::select! {
            read = reader.read(&mut buffer) => read,
            () = cancel.cancelled() => return Err(Error::cancelled()),
        };
        let read = match read {
            Ok(read) => read,
            // There is no body to decode, as in the response to a HEAD request.
            Err(error) if size == 0 && error.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(error) => {
                let message = match error.downcast::<reqwest::Error>() {
                    Ok(error) => describe(&error.without_url()),
                    Err(error) => describe(&error),
                };
                return Err(Error::transport(message));
            }
        };
        if read == 0 {
            break;
        }
        size += read;
        let kept = read.min(MAX_BODY.saturating_sub(bytes.len()));
        bytes.extend_from_slice(buffer.get(..kept).unwrap_or_default());
    }
    let total = started.elapsed();
    let body = (undecoded.is_none() && looks_textual(content_type.as_deref(), &bytes))
        .then(|| charset::decode(content_type.as_deref(), &bytes));
    let truncated = size > bytes.len();
    let bytes = body
        .as_ref()
        .is_none_or(|body| body.as_bytes() != bytes)
        .then(|| bytes.into());
    Ok(HttpResponse {
        status: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("").to_owned(),
        version,
        headers,
        content_type,
        redirects,
        body,
        bytes,
        undecoded,
        size: size as f64,
        truncated,
        ttfb_ms: ttfb.as_secs_f64() * 1000.0,
        total_ms: total.as_secs_f64() * 1000.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(text: &str) -> crate::parse::HttpFile {
        crate::parse::parse(text).unwrap()
    }

    fn client() -> reqwest::Client {
        crate::client::build(None, "test").unwrap()
    }

    fn prepare(
        raw: &RawRequest,
        file_vars: &[(String, String)],
        envs: &Environments,
        env: Option<&str>,
        base_dir: Option<&Path>,
    ) -> Result<PreparedRequest> {
        prepare_with(
            raw,
            &Substitution {
                budget: Default::default(),
                file_vars,
                envs,
                env,
                globals: &HashMap::new(),
                base_dir,
                request_vars: &HashMap::new(),
                dynamic: &Default::default(),
                overrides: &[],
            },
        )
    }

    #[test]
    fn preflight_validates_headers_with_an_upload() {
        let mut req = PreparedRequest {
            name: None,
            method: "POST".into(),
            url: "https://example.com".into(),
            headers: vec![],
            body: Some("upload".to_owned().into()),
            secrets: vec![],
        };
        check_sendable(&client(), &req).unwrap();
        req.headers.push(("Bad Header".into(), "x".into()));
        assert!(check_sendable(&client(), &req).is_err());
    }

    #[test]
    fn prepares_with_env_and_includes() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("body.json"), "{\"id\": \"{{id}}\"}\n").unwrap();
        let f = parse(
            "@id = 7\nPOST {{host}}/items\nAuthorization: Bearer {{token}}\n\n< ./body.json\n",
        );
        let envs =
            Environments::from_json(r#"{"dev":{"host":"https://api.test","token":"abc"}}"#, "")
                .unwrap();
        let p = prepare(
            f.request(0).unwrap(),
            &f.variables,
            &envs,
            Some("dev"),
            Some(tmp.path()),
        )
        .unwrap();
        assert_eq!(p.url, "https://api.test/items");
        assert_eq!(
            p.headers,
            vec![("Authorization".into(), "Bearer abc".into())]
        );
        // Included files are inserted verbatim (no substitution inside them).
        assert_eq!(p.body, Some("{\"id\": \"{{id}}\"}\n".into()));
    }

    #[test]
    fn selected_environment_overrides_file_variables() {
        let f = parse(
            "@host = localhost:8080\n@path = {{host}}/v1\nGET http://{{path}}/x?env={{name}}\n",
        );
        let envs = Environments::from_json(
            r#"{"$shared":{"host":"shared","name":"none"},"dev":{"host":"dev.test"}}"#,
            "",
        )
        .unwrap();
        let url = |env| {
            prepare(f.request(0).unwrap(), &f.variables, &envs, env, None)
                .unwrap()
                .url
        };
        assert_eq!(url(Some("dev")), "http://dev.test/v1/x?env=none");
        // No environment: the file's value wins over `$shared`.
        assert_eq!(url(None), "http://localhost:8080/v1/x?env=none");
    }

    #[test]
    fn basic_authorization_is_encoded() {
        let envs = Environments::from_json(
            r#"{"dev":{"user":"bob","password":"se cret","encoded":"Ym9iOng="}}"#,
            "",
        )
        .unwrap();
        for (header, sent) in [
            ("Authorization: Basic bob secret", "Basic Ym9iOnNlY3JldA=="),
            (
                "authorization: basic  bob   secret",
                "Basic Ym9iOnNlY3JldA==",
            ),
            (
                "Authorization: Basic {{user}} {{ password }}",
                "Basic Ym9iOnNlIGNyZXQ=",
            ),
            ("Authorization: Basic {{encoded}}", "Basic Ym9iOng="),
            ("Authorization: Basic Ym9iOng=", "Basic Ym9iOng="),
            ("Authorization: Bearer a b", "Bearer a b"),
            ("X-Other: Basic bob secret", "Basic bob secret"),
        ] {
            let f = parse(&format!("GET https://api.test/\n{header}\n"));
            let p = prepare(
                f.request(0).unwrap(),
                &f.variables,
                &envs,
                Some("dev"),
                None,
            )
            .unwrap();
            assert_eq!(p.headers[0].1, sent, "{header}");
        }
        let f = parse("GET https://api.test/\nAuthorization: Basic {{user}} {{nope}}\n");
        let err = prepare(
            f.request(0).unwrap(),
            &f.variables,
            &envs,
            Some("dev"),
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("nope"), "{}", err.message);
    }

    #[test]
    fn reports_unresolved_variables() {
        let f = parse("GET https://{{host}}/x\n");
        let err = prepare(
            f.request(0).unwrap(),
            &f.variables,
            &Environments::default(),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.message.contains("host"), "{}", err.message);
    }

    #[test]
    fn multipart_bodies_join_lines_with_crlf() {
        let f = parse(
            "POST https://api.test/upload\nContent-Type: multipart/form-data; boundary=xyz\n\n--xyz\nfield\n--xyz--\n",
        );
        let p = prepare(
            f.request(0).unwrap(),
            &f.variables,
            &Environments::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(p.body, Some("--xyz\r\nfield\r\n--xyz--".into()));
    }

    #[test]
    fn non_multipart_bodies_join_lines_with_lf() {
        let f =
            parse("POST https://api.test/x\nContent-Type: application/json\n\n{\n\"a\": 1\n}\n");
        let p = prepare(
            f.request(0).unwrap(),
            &f.variables,
            &Environments::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(p.body, Some("{\n\"a\": 1\n}".into()));
    }

    #[test]
    fn form_bodies_drop_the_whitespace_around_separators() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("rest.txt"), "c = 3\n").unwrap();
        let envs = Environments::from_json(r#"{"dev":{"name":" Ada  Lovelace "}}"#, "").unwrap();
        for (body, sent) in [
            ("a = 1 &\nb = 2", "a=1&b=2"),
            ("  a=1\n  & b=2\n  &\tc=3", "a=1&b=2&c=3"),
            ("a = 1 & b = 2", "a=1&b=2"),
            // Inside a name or a value, spaces, line breaks and a further `=` are sent.
            ("q = a b & expr = x = y\nz", "q=a b&expr=x = y\nz"),
            // So are the values of variables and the content of included files.
            ("name = {{name}} &\nflag", "name= Ada  Lovelace &flag"),
            ("a = 1 & b = 2 &\n< ./rest.txt", "a=1&b=2&c = 3\n"),
        ] {
            let f = parse(&format!(
                "POST https://api.test/x\nContent-Type: Application/X-WWW-Form-Urlencoded; charset=UTF-8\n\n{body}\n"
            ));
            let p = prepare(
                f.request(0).unwrap(),
                &f.variables,
                &envs,
                Some("dev"),
                Some(tmp.path()),
            )
            .unwrap();
            assert_eq!(p.body, Some(sent.into()), "{body:?}");
        }
    }

    #[test]
    fn relative_urls_use_the_host_header() {
        let f = parse("GET /status\nHost: localhost:9000\n");
        let p = prepare(
            f.request(0).unwrap(),
            &f.variables,
            &Environments::default(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(p.url, "http://localhost:9000/status");
    }

    #[test]
    fn urls_without_a_scheme_default_to_http() {
        let url = |text: &str| {
            let f = parse(text);
            prepare(
                f.request(0).unwrap(),
                &f.variables,
                &Environments::default(),
                None,
                None,
            )
            .unwrap()
            .url
        };
        assert_eq!(
            url("GET localhost:8080/health\n"),
            "http://localhost:8080/health"
        );
        assert_eq!(
            url("GET localhost:8080/login?next=http://localhost:3000/\n"),
            "http://localhost:8080/login?next=http://localhost:3000/"
        );
        assert_eq!(
            url("GET https://api.test/cb?u=http://x\n"),
            "https://api.test/cb?u=http://x"
        );
    }

    /// A loopback server answering each accepted connection with the next of
    /// `responses`, returning every request as its head and body.
    async fn scripted(
        responses: Vec<String>,
    ) -> (u16, tokio::task::JoinHandle<Vec<(String, String)>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let mut seen = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let (head, body) = loop {
                    let mut buffer = [0u8; 4096];
                    let read = socket.read(&mut buffer).await.unwrap();
                    assert!(read > 0, "request ended before its body");
                    request.extend_from_slice(&buffer[..read]);
                    let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&request[..end]).into_owned();
                    let length: usize = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break (
                            head,
                            String::from_utf8_lossy(&request[end + 4..end + 4 + length])
                                .into_owned(),
                        );
                    }
                };
                seen.push((head, body));
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            seen
        });
        (port, handle)
    }

    fn response(status_line: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status_line}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn sends_exact_environment_numbers_to_a_local_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let (headers, body) = loop {
                let mut buffer = [0u8; 4096];
                let read = socket.read(&mut buffer).await.unwrap();
                assert!(read > 0, "request ended before its body");
                request.extend_from_slice(&buffer[..read]);
                let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..end]);
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .unwrap();
                if request.len() >= end + 4 + length {
                    break (
                        String::from_utf8(request[..end].to_vec()).unwrap(),
                        String::from_utf8(request[end + 4..end + 4 + length].to_vec()).unwrap(),
                    );
                }
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            (headers, body)
        });
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(crate::env::PUBLIC_FILE),
            r#"{"dev":{"id":123456789012345678901234567890,"amount":1.0000000000000000002,"tiny":1e-400}}"#,
        )
        .unwrap();
        let file = tmp.path().join("precision.http");
        let text = format!(
            "POST http://{addr}/echo?id={{{{id}}}}\nContent-Type: application/json\nX-Exact-Amount: {{{{amount}}}}\n\n{{\"id\":{{{{id}}}},\"amount\":{{{{amount}}}},\"tiny\":{{{{tiny}}}}}}\n"
        );
        let input = crate::RunInput::new(&text, 0, Some(&file), Some(tmp.path()), Some("dev"));
        let exchange = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::run(&client(), input, &HashMap::new(), &CancellationToken::new()),
        )
        .await
        .unwrap()
        .unwrap()
        .0;
        let expected =
            r#"{"id":123456789012345678901234567890,"amount":1.0000000000000000002,"tiny":1e-400}"#;
        let (headers, body) = server.await.unwrap();
        assert_eq!(
            headers.lines().next().unwrap(),
            "POST /echo?id=123456789012345678901234567890 HTTP/1.1"
        );
        assert!(
            headers
                .lines()
                .any(|line| line.eq_ignore_ascii_case("x-exact-amount: 1.0000000000000000002"))
        );
        assert_eq!(body, expected);
        assert_eq!(exchange.request.body, Some(expected.into()));
        assert_eq!(exchange.response.unwrap().body.as_deref(), Some(expected));
    }

    #[tokio::test]
    async fn executes_against_a_local_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("POST /echo HTTP/1.1"), "{req}");
            let body = "{\"ok\":true}";
            let resp = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-A: b\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).await.unwrap();
        });
        let req = PreparedRequest {
            name: None,
            method: "POST".into(),
            url: format!("http://{addr}/echo"),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: Some("{}".into()),
            secrets: vec![],
        };
        let r = execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r.status, 201);
        assert_eq!(r.status_text, "Created");
        assert_eq!(r.body.as_deref(), Some("{\"ok\":true}"));
        assert!(r.headers.iter().any(|(k, v)| k == "x-a" && v == "b"));
        assert!(r.redirects.is_empty());
        assert!(r.total_ms >= r.ttfb_ms);
    }

    #[tokio::test]
    async fn cancels() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accepts but never answers.
        tokio::spawn(async move {
            let _conn = listener.accept().await;
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        });
        let req = PreparedRequest {
            name: None,
            method: "GET".into(),
            url: format!("http://{addr}/"),
            headers: vec![],
            body: None,
            secrets: vec![],
        };
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            c.cancel();
        });
        let err = execute(&client(), &req, &cancel).await.unwrap_err();
        assert_eq!(err.kind, crate::ErrorKind::Cancelled);
    }

    #[tokio::test]
    async fn post_keeps_method_and_body_on_301_302_307_308() {
        for status_line in [
            "301 Moved Permanently",
            "302 Found",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
        ] {
            let status: u16 = status_line[..3].parse().unwrap();
            let (port, server) = scripted(vec![
                response(status_line, "Location: /landing\r\n", ""),
                response("200 OK", "", "ok"),
            ])
            .await;
            let req = PreparedRequest {
                name: None,
                method: "POST".into(),
                url: format!("http://127.0.0.1:{port}/submit"),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: Some("{\"a\":1}".into()),
                secrets: vec![],
            };
            let r = execute(&client(), &req, &CancellationToken::new())
                .await
                .unwrap();
            let seen = server.await.unwrap();
            let (head, body) = &seen[1];
            assert_eq!(
                head.lines().next().unwrap(),
                "POST /landing HTTP/1.1",
                "{status_line}"
            );
            assert!(
                head.to_ascii_lowercase()
                    .contains("content-type: application/json"),
                "{head}"
            );
            assert_eq!(body, "{\"a\":1}", "{status_line}");
            assert_eq!(r.status, 200, "{status_line}");
            assert_eq!(r.body.as_deref(), Some("ok"), "{status_line}");
            assert_eq!(
                r.redirects,
                vec![RedirectHop {
                    status,
                    status_text: status_line[4..].to_owned(),
                    location: format!("http://127.0.0.1:{port}/landing"),
                }],
                "{status_line}"
            );
        }
    }

    #[tokio::test]
    async fn see_other_303_resends_as_get_without_the_body() {
        let (port, server) = scripted(vec![
            response("303 See Other", "Location: /after\r\n", ""),
            response("200 OK", "", "done"),
        ])
        .await;
        let req = PreparedRequest {
            name: None,
            method: "POST".into(),
            url: format!("http://127.0.0.1:{port}/submit"),
            headers: vec![],
            body: Some("{\"a\":1}".into()),
            secrets: vec![],
        };
        let r = execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        let seen = server.await.unwrap();
        assert_eq!(seen[1].0.lines().next().unwrap(), "GET /after HTTP/1.1");
        assert_eq!(seen[1].1, "");
        assert_eq!(r.status, 200);
        assert_eq!(r.body.as_deref(), Some("done"));
        assert_eq!(r.redirects[0].status, 303);
    }

    #[tokio::test]
    async fn same_host_redirect_keeps_authorization() {
        let (port, server) = scripted(vec![
            response("301 Moved Permanently", "Location: /landing\r\n", ""),
            response("200 OK", "", "ok"),
        ])
        .await;
        let req = PreparedRequest {
            name: None,
            method: "GET".into(),
            url: format!("http://127.0.0.1:{port}/start"),
            headers: vec![("Authorization".into(), "Bearer secret".into())],
            body: None,
            secrets: vec![],
        };
        execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        let seen = server.await.unwrap();
        assert!(
            seen[1]
                .0
                .to_ascii_lowercase()
                .contains("authorization: bearer secret"),
            "{}",
            seen[1].0
        );
    }

    #[tokio::test]
    async fn cross_host_301_redirect_drops_authorization_and_converts_post_to_get() {
        let (port_b, server_b) = scripted(vec![response("200 OK", "", "moved")]).await;
        let (port_a, server_a) = scripted(vec![response(
            "301 Moved Permanently",
            &format!("Location: http://127.0.0.1:{port_b}/x\r\n"),
            "",
        )])
        .await;
        let req = PreparedRequest {
            name: None,
            method: "POST".into(),
            url: format!("http://localhost:{port_a}/start"),
            headers: vec![("Authorization".into(), "Bearer secret".into())],
            body: Some("{\"a\":1}".into()),
            secrets: vec![],
        };
        let r = execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        let seen_a = server_a.await.unwrap();
        let seen_b = server_b.await.unwrap();
        assert!(
            seen_a[0]
                .0
                .to_ascii_lowercase()
                .contains("authorization: bearer secret"),
            "{}",
            seen_a[0].0
        );
        assert_eq!(seen_b[0].0.lines().next().unwrap(), "GET /x HTTP/1.1");
        assert!(
            !seen_b[0].0.to_ascii_lowercase().contains("authorization"),
            "{}",
            seen_b[0].0
        );
        assert_eq!(seen_b[0].1, "");
        assert_eq!(r.status, 200);
        assert_eq!(r.body.as_deref(), Some("moved"));
        assert_eq!(r.redirects.len(), 1);
    }

    #[tokio::test]
    async fn cross_port_redirect_on_same_host_drops_authorization() {
        let (port_b, server_b) = scripted(vec![response("200 OK", "", "ok")]).await;
        let (port_a, server_a) = scripted(vec![response(
            "302 Found",
            &format!("Location: http://127.0.0.1:{port_b}/target\r\n"),
            "",
        )])
        .await;
        let req = PreparedRequest {
            name: None,
            method: "GET".into(),
            url: format!("http://127.0.0.1:{port_a}/start"),
            headers: vec![("Authorization".into(), "Bearer secret".into())],
            body: None,
            secrets: vec![],
        };
        let r = execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        let seen_a = server_a.await.unwrap();
        let seen_b = server_b.await.unwrap();
        assert!(
            seen_a[0]
                .0
                .to_ascii_lowercase()
                .contains("authorization: bearer secret"),
            "{}",
            seen_a[0].0
        );
        assert!(
            !seen_b[0].0.to_ascii_lowercase().contains("authorization"),
            "{}",
            seen_b[0].0
        );
        assert_eq!(r.status, 200);
    }

    #[test]
    fn same_origin_requires_matching_scheme_host_and_port() {
        let https = reqwest::Url::parse("https://api.example.com/a").unwrap();
        assert!(same_origin(
            &https,
            &reqwest::Url::parse("https://api.example.com:443/b").unwrap()
        ));
        assert!(!same_origin(
            &https,
            &reqwest::Url::parse("http://api.example.com/b").unwrap()
        ));
        assert!(!same_origin(
            &https,
            &reqwest::Url::parse("https://api.example.com:8443/b").unwrap()
        ));
        assert!(!same_origin(
            &https,
            &reqwest::Url::parse("https://other.example.com/b").unwrap()
        ));
    }

    #[tokio::test]
    async fn redirects_beyond_the_limit_return_the_last_redirect_response() {
        let responses =
            vec![response("301 Moved Permanently", "Location: /loop\r\n", ""); MAX_REDIRECTS + 1];
        let (port, server) = scripted(responses).await;
        let req = PreparedRequest {
            name: None,
            method: "GET".into(),
            url: format!("http://127.0.0.1:{port}/start"),
            headers: vec![],
            body: None,
            secrets: vec![],
        };
        let r = execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        let seen = server.await.unwrap();
        assert_eq!(r.status, 301);
        assert_eq!(r.status_text, "Moved Permanently");
        assert_eq!(r.redirects.len(), MAX_REDIRECTS);
        assert_eq!(seen.len(), MAX_REDIRECTS + 1);
    }

    #[tokio::test]
    async fn redirect_chain_is_recorded_across_hops() {
        let (port, server) = scripted(vec![
            response("302 Found", "Location: /b\r\n", ""),
            response("302 Found", "Location: /c\r\n", ""),
            response("200 OK", "", "end"),
        ])
        .await;
        let req = PreparedRequest {
            name: None,
            method: "GET".into(),
            url: format!("http://127.0.0.1:{port}/a"),
            headers: vec![],
            body: None,
            secrets: vec![],
        };
        let r = execute(&client(), &req, &CancellationToken::new())
            .await
            .unwrap();
        let seen = server.await.unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body.as_deref(), Some("end"));
        assert_eq!(r.redirects.len(), 2);
        assert_eq!(r.redirects[0].status, 302);
        assert_eq!(
            r.redirects[0].location,
            format!("http://127.0.0.1:{port}/b")
        );
        assert_eq!(r.redirects[1].status, 302);
        assert_eq!(
            r.redirects[1].location,
            format!("http://127.0.0.1:{port}/c")
        );
        assert_eq!(seen[2].0.lines().next().unwrap(), "GET /c HTTP/1.1");
    }

    #[tokio::test]
    async fn sends_query_parameters_written_on_separate_lines() {
        let (port, server) = scripted(vec![response("200 OK", "", "ok")]).await;
        let text = format!(
            "GET http://127.0.0.1:{port}/api/get/html?\n    firstname=John&\n    lastname=Doe&\n    town=Freetown\nAccept: */*\n"
        );
        let input = crate::RunInput::new(&text, 0, None, None, None);
        let (exchange, _) =
            crate::run(&client(), input, &HashMap::new(), &CancellationToken::new())
                .await
                .unwrap();
        let (head, _) = &server.await.unwrap()[0];
        assert_eq!(
            head.lines().next().unwrap(),
            "GET /api/get/html?firstname=John&lastname=Doe&town=Freetown HTTP/1.1"
        );
        assert!(
            head.to_ascii_lowercase().contains("\r\naccept: */*"),
            "{head}"
        );
        assert_eq!(exchange.response.unwrap().status, 200);
    }

    fn get(url: String, headers: &[(&str, &str)]) -> PreparedRequest {
        PreparedRequest {
            name: None,
            method: "GET".into(),
            url,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: None,
            secrets: vec![],
        }
    }

    #[tokio::test]
    async fn a_redirect_to_another_host_gets_no_credentials() {
        let (other_port, other) = scripted(vec![response("200 OK", "", "ok")]).await;
        let location = format!("Location: http://127.0.0.1:{other_port}/x\r\n");
        let (port, server) = scripted(vec![response("302 Found", &location, "")]).await;
        let mut request = get(
            format!("http://localhost:{port}/"),
            &[
                ("Host", "first.test"),
                ("authorization", "Bearer one"),
                ("Cookie", "id=two"),
                ("Proxy-Authorization", "three"),
                ("X-Signature", "v1 private-value"),
                ("X-Plain", "four"),
            ],
        );
        request.secrets = vec!["private-value".into()];
        execute(&client(), &request, &CancellationToken::new())
            .await
            .unwrap();
        let first = server.await.unwrap()[0].0.to_ascii_lowercase();
        let second = other.await.unwrap()[0].0.to_ascii_lowercase();
        for text in [
            "bearer one",
            "id=two",
            "three",
            "private-value",
            "first.test",
            "four",
        ] {
            assert!(first.contains(text), "{text} in {first}");
            assert_eq!(second.contains(text), text == "four", "{text} in {second}");
        }
    }

    #[tokio::test]
    async fn a_redirect_without_the_body_drops_the_headers_of_the_body() {
        let (port, server) = scripted(vec![
            response("303 See Other", "Location: /after\r\n", ""),
            response("200 OK", "", "done"),
        ])
        .await;
        let mut request = get(
            format!("http://127.0.0.1:{port}/"),
            &[("Content-Type", "text/plain"), ("Content-Length", "2")],
        );
        request.method = "POST".into();
        request.body = Some("hi".into());
        execute(&client(), &request, &CancellationToken::new())
            .await
            .unwrap();
        let second = server.await.unwrap()[1].0.to_ascii_lowercase();
        assert!(!second.contains("content-"), "{second}");
    }

    /// Answers one connection with `parts`.
    async fn answer(parts: Vec<Vec<u8>>) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let read = socket.read(&mut [0; 4096]).await.unwrap();
            assert!(read > 0);
            for part in parts {
                if socket.write_all(&part).await.is_err() {
                    return;
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn a_large_body_is_cut_visibly() {
        let chunk = vec![b'a'; 1 << 20];
        let length = 20 * chunk.len();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {length}\r\n\r\n"
        );
        let mut parts = vec![head.into_bytes()];
        parts.extend(std::iter::repeat_n(chunk, 20));
        let port = answer(parts).await;
        let request = get(format!("http://127.0.0.1:{port}/"), &[]);
        let response = execute(&client(), &request, &CancellationToken::new())
            .await
            .unwrap();
        assert!(response.truncated);
        assert_eq!(response.size, length as f64);
        assert_eq!(response.body_bytes().len(), MAX_BODY);
        assert!(response.bytes.is_none(), "the text is not kept twice");
    }

    #[tokio::test]
    async fn compressed_bodies_are_decoded_within_the_limit() {
        use futures::AsyncWriteExt as _;
        let mut encoder = async_compression::futures::write::GzipEncoder::new(
            futures::io::Cursor::new(Vec::new()),
        );
        encoder.write_all(&vec![b'a'; MAX_BODY + 10]).await.unwrap();
        encoder.close().await.unwrap();
        let compressed = encoder.into_inner().into_inner();
        let head = |encoding: &str, length: usize| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Encoding: {encoding}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        };
        let port = answer(vec![head("gzip", compressed.len()), compressed]).await;
        let request = get(format!("http://127.0.0.1:{port}/"), &[]);
        let response = execute(&client(), &request, &CancellationToken::new())
            .await
            .unwrap();
        assert!(response.truncated);
        assert!(response.body.unwrap().bytes().all(|byte| byte == b'a'));

        let port = answer(vec![head("br", 3), b"abc".to_vec()]).await;
        let request = get(format!("http://127.0.0.1:{port}/"), &[]);
        let response = execute(&client(), &request, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(response.undecoded.as_deref(), Some("br"));
        assert_eq!(response.body, None);
        assert_eq!(response.body_bytes(), b"abc");
    }

    #[test]
    fn encodings_that_cannot_be_decoded_are_not_asked_for() {
        assert_eq!(
            supported_encodings("gzip, deflate, br, zstd"),
            "gzip, deflate, zstd"
        );
        assert_eq!(supported_encodings("br;q=1.0"), "identity");
    }

    #[tokio::test]
    async fn errors_do_not_show_the_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let request = get(format!("http://127.0.0.1:{port}/?key=secret"), &[]);
        let error = execute(&client(), &request, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Transport);
        assert!(!error.message.contains("secret"), "{}", error.message);
    }
}
