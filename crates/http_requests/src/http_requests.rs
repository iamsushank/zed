//! The HTTP Client: `.http` request files.
//!
//! [`parse`] splits a file into requests, [`env`] resolves `{{variables}}` from
//! `http-client(.private).env.json`, [`exec`] sends a request and [`history`] keeps the responses.
//! Nothing here sends a request except [`run`] and [`send`].
//!
//! Ported from OpenIDEA (Apache-2.0), see `NOTICE`. Scripts in request files are recognized but
//! not run.

mod body;
mod budget;
mod charset;
pub mod client;
pub mod curl;
pub mod env;
mod error;
pub mod exec;
pub mod history;
mod import_run;
pub mod parse;

pub use body::RequestBody;
pub use env::Environments;
pub use error::{Error, ErrorKind, Result};
pub use exec::{HttpResponse, PreparedRequest};
pub use history::{History, HistoryEntry, HttpExchange};
pub use import_run::{RunStep, resolve_run, resolve_run_cancellable};
pub use parse::HttpRequestBlock;
pub use tokio_util::sync::CancellationToken;

use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Where a request comes from and how to resolve it.
pub struct RunInput<'a> {
    pub text: &'a str,
    pub index: u32,
    /// The request file (`None` for an unsaved buffer). Body files resolve
    /// from this file's folder.
    pub file: Option<&'a Path>,
    pub root: Option<&'a Path>,
    pub env: Option<&'a str>,
    /// `(@name=value)` from `run`, closest to the user first. Looked up before every other layer.
    pub overrides: &'a [(String, String)],
    /// Folder whose environment files apply. `None` means [`Self::file`].
    pub env_file: Option<&'a Path>,
}

impl<'a> RunInput<'a> {
    /// No `run` overrides; environments load from `file`.
    pub fn new(
        text: &'a str,
        index: u32,
        file: Option<&'a Path>,
        root: Option<&'a Path>,
        env: Option<&'a str>,
    ) -> Self {
        Self {
            text,
            index,
            file,
            root,
            env,
            overrides: &[],
            env_file: None,
        }
    }
}

/// Prepares and sends request `index` of `text`. Preparation errors (bad variables, missing
/// includes) fail; transport errors are part of the exchange. Dropping the future stops it.
pub async fn run(
    client: &reqwest::Client,
    input: RunInput<'_>,
    cancel: &CancellationToken,
) -> Result<HttpExchange> {
    let text = input.text.to_owned();
    let index = input.index;
    let file = input.file.map(Path::to_path_buf);
    let root = input.root.map(Path::to_path_buf);
    let env = input.env.map(str::to_owned);
    let overrides = input.overrides.to_vec();
    let env_file = input.env_file.map(Path::to_path_buf);
    // Cancelled when this future is dropped, so that the blocking preparation ends too.
    let cancel_prepare = cancel.child_token();
    let _cancel_on_drop = cancel_prepare.clone().drop_guard();
    let (request, has_handlers) = tokio::task::spawn_blocking(move || {
        prepare_run(
            &RunInput {
                text: &text,
                index,
                file: file.as_deref(),
                root: root.as_deref(),
                env: env.as_deref(),
                overrides: &overrides,
                env_file: env_file.as_deref(),
            },
            &cancel_prepare,
        )
    })
    .await
    .map_err(|error| Error::internal(error.to_string()))??;
    // A request that cannot be built is a preparation error: it stops a `run` and leaves no
    // history entry.
    exec::check_sendable(client, &request)?;
    let mut exchange = send(client, request, input.file, cancel).await?;
    exchange.skipped_handlers = has_handlers;
    Ok(exchange)
}

/// Sends a prepared request; `file` is the request file it came from, for the history.
pub async fn send(
    client: &reqwest::Client,
    request: PreparedRequest,
    file: Option<&Path>,
    cancel: &CancellationToken,
) -> Result<HttpExchange> {
    let time_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or_default();
    let result = exec::execute(client, &request, cancel).await;
    if let Err(e) = &result
        && e.kind == ErrorKind::Cancelled
    {
        return Err(e.clone());
    }
    let (response, error) = match result {
        Ok(r) => (Some(r), None),
        Err(e) => (None, Some(e.message)),
    };
    Ok(HttpExchange {
        entry: HistoryEntry {
            id: uuid::Uuid::new_v4().simple().to_string(),
            time_ms,
            name: request.name.clone(),
            method: request.method.clone(),
            url: request.url.clone(),
            status: response.as_ref().map(|r| r.status),
            total_ms: response.as_ref().map(|r| r.total_ms),
            file: file.map(PathBuf::from),
            error,
        },
        request,
        response,
        skipped_handlers: false,
    })
}

/// Request `index` of `text` with its variables substituted and includes read.
pub fn prepare(input: &RunInput<'_>, cancel: &CancellationToken) -> Result<PreparedRequest> {
    prepare_run(input, cancel).map(|(request, _)| request)
}

/// The first of `paths` (relative to `base`) that does not resolve, symlinks followed, to a
/// file under `root`; a `{{variable}}` path counts as outside since it cannot be checked.
pub fn outside_project<'a>(paths: &'a [String], base: &Path, root: &Path) -> Option<&'a str> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    paths
        .iter()
        .find(|p| {
            p.contains("{{")
                || !std::fs::canonicalize(base.join(p.as_str()))
                    .is_ok_and(|resolved| resolved.starts_with(&root))
        })
        .map(String::as_str)
}

/// The prepared request, and whether it has response handlers, which are not run.
fn prepare_run(
    input: &RunInput<'_>,
    cancel: &CancellationToken,
) -> Result<(PreparedRequest, bool)> {
    let budget = Rc::new(budget::Budget::for_request(cancel));
    budget.check()?;
    let parsed = parse::parse_cancellable(input.text, cancel)?;
    let entry = parsed
        .entries
        .get(input.index as usize)
        .ok_or_else(|| Error::not_found(format!("no request #{}", input.index + 1)))?;
    let raw = match entry {
        parse::Entry::Run(run) => {
            return Err(Error::invalid(format!(
                "line {} is a run directive, not a request",
                run.block.line + 1
            )));
        }
        parse::Entry::Request(raw) => raw,
    };
    if !raw.pre_scripts.is_empty() {
        // The script may sign the request or set its variables, so sending it as written could do
        // something else than its author meant.
        return Err(Error::invalid(
            "this request has a pre-request script, and scripts are not supported: the request was not sent",
        ));
    }
    let envs = Environments::load_with_budget(input.env_file.or(input.file), input.root, &budget)?;
    let file_dir = input.file.and_then(Path::parent);
    // An unsaved buffer has no folder of its own: its relative paths start at the project root.
    let base_dir = file_dir.or(input.root).map(Path::to_path_buf);
    let request = exec::prepare_with(
        raw,
        &exec::Substitution {
            budget: Rc::clone(&budget),
            file_vars: &parsed.variables,
            envs: &envs,
            env: input.env,
            base_dir: base_dir.as_deref(),
            overrides: input.overrides,
        },
    )?;
    budget.check()?;
    Ok((request, !raw.handlers.is_empty()))
}

/// Raw `< file` include paths of request `index` of `text`, as written (unsubstituted).
pub fn body_files(text: &str, index: u32) -> Vec<String> {
    let Ok(parsed) = parse::parse(text) else {
        return Vec::new();
    };
    match parsed.entries.get(index as usize) {
        Some(parse::Entry::Request(request)) => request
            .body
            .iter()
            .filter_map(|part| match part {
                parse::BodyPart::File(file) => Some(file.clone()),
                parse::BodyPart::Text(_) => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Convert to cURL and Copy: request `index` of `text`, resolved, as a cURL command.
pub fn curl(input: &RunInput<'_>, cancel: &CancellationToken) -> Result<String> {
    prepare(input, cancel).map(|r| curl::to_curl(&r))
}

/// Environment names available to `file`.
pub fn environments(file: Option<&Path>, root: Option<&Path>) -> Result<Vec<String>> {
    Ok(Environments::load(file, root)?.names())
}
