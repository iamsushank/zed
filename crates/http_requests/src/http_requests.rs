//! The HTTP Client: `.http` request files.
//!
//! [`parse`] splits a file into requests, [`env`] resolves `{{variables}}` from
//! `http-client(.private).env.json`, [`exec`] sends a request and [`history`] keeps the responses.
//! Nothing here sends a request except [`run`], [`execute_prepared`], [`send`] and [`Launch::run`],
//! and nothing runs a script except the first two, [`prepare_run`] and [`Launch::run`].
//!
//! Ported from OpenIDEA (Apache-2.0), see `NOTICE`.

mod body;
mod budget;
mod charset;
pub mod client;
mod crypto;
pub mod curl;
pub mod env;
mod error;
pub mod exec;
pub mod history;
mod import_run;
pub mod launch;
pub mod parse;
mod script;

pub use body::RequestBody;
pub use env::Environments;
pub use error::{Error, ErrorKind, Result};
pub use exec::{HttpResponse, PreparedRequest};
pub use history::{History, HistoryEntry, HttpExchange};
pub use import_run::{RunStep, resolve_run, resolve_run_cancellable};
pub use launch::{Launch, Progress, Source};
pub use parse::HttpRequestBlock;
pub use script::{Globals, GlobalsDelta, HttpPreScriptResult, HttpScriptResult, HttpScriptTest};
pub use tokio_util::sync::CancellationToken;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Where a request comes from and how to resolve it.
pub struct RunInput<'a> {
    pub text: &'a str,
    pub index: u32,
    /// The request file (`None` for an unsaved buffer). Body files, `< script.js`
    /// and `> file.js` resolve from this file's folder.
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

/// Prepared request plus the sources of the response handlers to run after the exchange.
pub struct PreparedRun {
    pub request: PreparedRequest,
    pub handlers: Vec<String>,
    /// `client.global` changes from the pre-request scripts, applied before handlers run.
    pub pre_globals: GlobalsDelta,
    /// Logs of the pre-request scripts. `None` when the request has none.
    pub pre_result: Option<HttpPreScriptResult>,
}

/// Prepares and sends request `index` of `text`, with its scripts. Preparation errors (bad
/// variables, missing includes, a script that fails) fail; transport errors are part of the
/// exchange. Dropping the future stops it.
/// `globals` is the snapshot the request starts from; what scripts changed in it comes
/// back as a delta for the caller to apply to the live map.
pub async fn run(
    client: &reqwest::Client,
    input: RunInput<'_>,
    globals: &HashMap<String, String>,
    cancel: &CancellationToken,
) -> Result<(HttpExchange, GlobalsDelta)> {
    let text = input.text.to_owned();
    let index = input.index;
    let file = input.file.map(Path::to_path_buf);
    let root = input.root.map(Path::to_path_buf);
    let env = input.env.map(str::to_owned);
    let overrides = input.overrides.to_vec();
    let env_file = input.env_file.map(Path::to_path_buf);
    let globals_prepare = globals.clone();
    // Cancelled when this future is dropped, so that the blocking preparation ends too.
    let cancel_prepare = cancel.child_token();
    let _cancel_on_drop = cancel_prepare.clone().drop_guard();
    let prepared = tokio::task::spawn_blocking(move || {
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
            &globals_prepare,
            &cancel_prepare,
        )
    })
    .await
    .map_err(|error| Error::internal(error.to_string()))??;
    execute_prepared(client, prepared, input.file, globals, cancel).await
}

/// Sends an already prepared request; `file` is the request file it came from, for the history.
/// Runs response handlers against a copy of `globals` and returns what the scripts changed.
pub async fn execute_prepared(
    client: &reqwest::Client,
    prepared: PreparedRun,
    file: Option<&Path>,
    globals: &HashMap<String, String>,
    cancel: &CancellationToken,
) -> Result<(HttpExchange, GlobalsDelta)> {
    // A request that cannot be built is a preparation error: it stops a `run`, leaves no history
    // entry and applies nothing its pre-request script set.
    exec::check_sendable(client, &prepared.request)?;
    let mut exchange = send(client, prepared.request, file, cancel).await?;
    exchange.pre_script = prepared.pre_result;
    if prepared.handlers.is_empty() {
        return Ok((exchange, prepared.pre_globals));
    }
    let mut before_handlers = globals.clone();
    prepared.pre_globals.apply(&mut before_handlers);
    let cancel_handlers = cancel.child_token();
    let _cancel_on_drop = cancel_handlers.clone().drop_guard();
    let (mut exchange, outcome) = tokio::task::spawn_blocking(move || {
        let outcome = script::run_handlers(
            prepared.handlers,
            exchange.response.as_ref(),
            before_handlers,
            &cancel_handlers,
        );
        (exchange, outcome)
    })
    .await
    .map_err(|error| Error::internal(error.to_string()))?;
    let outcome = outcome.ok_or_else(Error::cancelled)?;
    exchange
        .request
        .add_secrets(outcome.globals.values().cloned().chain(outcome.values));
    exchange.script = Some(outcome.result);
    Ok((exchange, GlobalsDelta::between(globals, &outcome.globals)))
}

/// Sends without running handlers (prefer [`execute_prepared`] / [`run`]).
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
        script: None,
        pre_script: None,
    })
}

/// Request `index` of `text` with its variables substituted and includes read, to be shown and not
/// sent. No script runs for that, so a request that needs one fails.
pub fn prepare(
    input: &RunInput<'_>,
    globals: &HashMap<String, String>,
    cancel: &CancellationToken,
) -> Result<PreparedRequest> {
    prepare_with_scripts(input, globals, cancel, false).map(|run| run.request)
}

/// Like [`prepare`], for a request that is sent: runs its pre-request scripts, and also returns the
/// response handlers for [`execute_prepared`]. A script file outside the project fails.
pub fn prepare_run(
    input: &RunInput<'_>,
    globals: &HashMap<String, String>,
    cancel: &CancellationToken,
) -> Result<PreparedRun> {
    prepare_with_scripts(input, globals, cancel, true)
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

fn prepare_with_scripts(
    input: &RunInput<'_>,
    globals: &HashMap<String, String>,
    cancel: &CancellationToken,
    run_scripts: bool,
) -> Result<PreparedRun> {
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
    if !run_scripts && !raw.pre_scripts.is_empty() {
        return Err(Error::invalid(
            "this request has a pre-request script, which only runs when the request is sent",
        ));
    }
    let envs = Environments::load_with_budget(input.env_file.or(input.file), input.root, &budget)?;
    let file_dir = input.file.and_then(Path::parent);
    // An unsaved buffer has no folder of its own: its relative paths start at the project root.
    let base_dir = file_dir.or(input.root).map(Path::to_path_buf);
    // Without a project the folder of the request file is the boundary.
    let root = input.root.or(base_dir.as_deref());
    let handlers = if run_scripts && !raw.handlers.is_empty() {
        let budget = budget::Budget::new(cancel);
        load_scripts(
            ScriptKind::Handler,
            &raw.handlers,
            base_dir.as_deref(),
            root,
            &budget,
        )?
        .into_iter()
        .map(|source| source.text)
        .collect()
    } else {
        Vec::new()
    };
    let mut request_globals = globals.clone();
    let mut request_vars = HashMap::new();
    let mut dynamic = HashMap::new();
    let mut pre_globals = GlobalsDelta::default();
    let mut pre_result = None;
    let mut script_values: Vec<String> = globals.values().cloned().collect();
    if !raw.pre_scripts.is_empty() {
        let budget = budget::Budget::new(cancel);
        let scripts = load_scripts(
            ScriptKind::PreRequest,
            &raw.pre_scripts,
            base_dir.as_deref(),
            root,
            &budget,
        )?;
        let outcome = script::run_pre_request(script::PreRequestInput {
            scripts,
            method: raw.block.method.clone(),
            url: raw.block.url.clone(),
            headers: raw.headers.clone(),
            body: raw.body.clone(),
            file_vars: parsed.variables.clone(),
            env: envs.variables(input.env),
            env_first: input.env.is_some(),
            globals: globals.clone(),
            base_dir: base_dir.clone(),
            root: root.map(Path::to_path_buf),
            overrides: input.overrides.to_vec(),
            budget,
        })
        .map_err(|error| match error {
            script::PreRequestError::Cancelled => Error::cancelled(),
            script::PreRequestError::Failed(message) => Error::invalid(message),
        })?;
        pre_globals = GlobalsDelta::between(globals, &outcome.globals);
        script_values.extend(outcome.values);
        script_values.extend(outcome.request_vars.values().cloned());
        script_values.extend(pre_globals.set.values().cloned());
        request_globals = outcome.globals;
        request_vars = outcome.request_vars;
        dynamic = outcome.dynamic;
        pre_result = Some(HttpPreScriptResult { logs: outcome.logs });
    }
    let mut substitution = exec::Substitution {
        budget: Rc::clone(&budget),
        file_vars: &parsed.variables,
        envs: &envs,
        env: input.env,
        globals: &request_globals,
        base_dir: base_dir.as_deref(),
        request_vars: &request_vars,
        dynamic: &Rc::new(RefCell::new(dynamic)),
        overrides: input.overrides,
    };
    let mut request = exec::prepare_with(raw, &substitution)?;
    budget.check()?;
    // What this takes must not make a request fail that was prepared.
    substitution.budget = Rc::new(budget::Budget::new(cancel));
    let substituted = exec::substituted_values(raw, &substitution, &script_values);
    request.add_secrets(script_values.into_iter().chain(substituted));
    Ok(PreparedRun {
        request,
        handlers,
        pre_globals,
        pre_result,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptKind {
    PreRequest,
    Handler,
}

impl std::fmt::Display for ScriptKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            ScriptKind::PreRequest => "pre-request script",
            ScriptKind::Handler => "handler",
        })
    }
}

struct ScriptSource {
    text: String,
    remaining: std::time::Duration,
}

/// The sources of the scripts, all read before any of them runs. A file is checked
/// against the project and read through one resolved path, so it cannot be swapped in between.
fn load_scripts(
    kind: ScriptKind,
    scripts: &[parse::Script],
    base_dir: Option<&Path>,
    root: Option<&Path>,
    budget: &budget::Budget,
) -> Result<Vec<ScriptSource>> {
    let boundary = root.map(|dir| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
    scripts
        .iter()
        .map(|source| {
            let deadline = std::time::Instant::now() + script::HANDLER_BUDGET;
            if kind == ScriptKind::PreRequest {
                budget.deadline.set(Some(deadline));
            }
            let full = || Error::invalid(format!("{kind}: out of memory loading sources"));
            if !budget.charge(size_of::<ScriptSource>()) {
                return Err(if budget.cancel.is_cancelled() {
                    Error::cancelled()
                } else {
                    full()
                });
            }
            let text = match source {
                parse::Script::Inline(source) => {
                    if !budget.charge(source.len()) {
                        return Err(full());
                    }
                    source.clone()
                }
                parse::Script::File(written) => {
                    let refused = || {
                        Error::invalid(format!(
                            "{kind} file `{written}` is outside the project or not found"
                        ))
                    };
                    let is_absolute =
                        Path::new(written).has_root() || Path::new(written).is_absolute();
                    if is_absolute && kind == ScriptKind::PreRequest {
                        return Err(Error::invalid(format!(
                            "{kind} file `{written}`: absolute paths are not supported"
                        )));
                    }
                    let Some(boundary) = boundary.as_deref().filter(|_| !written.contains("{{"))
                    else {
                        return Err(refused());
                    };
                    let resolved =
                        std::fs::canonicalize(base_dir.unwrap_or(boundary).join(written))
                            .map_err(|_| refused())?;
                    if !resolved.starts_with(boundary) {
                        return Err(refused());
                    }
                    let bytes = budget.read(&resolved).map_err(|e| {
                        if budget.cancel.is_cancelled() || std::time::Instant::now() >= deadline {
                            e
                        } else if budget.active() {
                            refused()
                        } else {
                            full()
                        }
                    })?;
                    String::from_utf8(bytes).map_err(|_| refused())?
                }
            };
            budget.check()?;
            budget.deadline.set(None);
            Ok(ScriptSource {
                text,
                remaining: deadline.saturating_duration_since(std::time::Instant::now()),
            })
        })
        .collect()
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
pub fn curl(
    input: &RunInput<'_>,
    globals: &HashMap<String, String>,
    cancel: &CancellationToken,
) -> Result<String> {
    prepare(input, globals, cancel).map(|r| curl::to_curl(&r))
}
