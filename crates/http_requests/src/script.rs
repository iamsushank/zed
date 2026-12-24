//! JetBrains-compatible response handler scripts (`> {% … %}`, `> file.js`) and
//! pre-request scripts (`< {% … %}`, `< file.js`, [`run_pre_request`]).
//!
//! Handler surface: `client.global`, `client.test` / `assert` / `log` / `exit`, and
//! `response.status` / `body` / `headers` / `contentType`. Scripts run in
//! QuickJS without any access to files, processes, the network or the
//! environment. `crypto` exists only in pre-request scripts.

mod pre_request;

pub(crate) use pre_request::{PreRequestError, PreRequestInput, run_pre_request};
#[cfg(test)]
pub(crate) use pre_request::{PreRequestOutcome, run_http_pre_request};

use crate::CancellationToken;
use crate::exec::HttpResponse;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use serde_json::value::RawValue;
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Wall-clock budget of one script, tests included.
pub(crate) const HANDLER_BUDGET: Duration = Duration::from_millis(500);
/// Heap and stack limits of one script's runtime.
const HANDLER_MEMORY: usize = crate::budget::MAX_BYTES;
const HANDLER_STACK: usize = 1 << 20;
/// The engine checks its own limit; unoptimized builds need more room per call.
const THREAD_STACK: usize = 8 << 20;

/// What the scripts of a request can log, and what their test results can take.
const MAX_LOG_BYTES: usize = 1 << 20;
const LOG_IS_FULL: &str = "… the rest is left out: scripts can log 1 MB for each request";
const MAX_TESTS: usize = 1000;
/// `client.global` stays in memory until the project is closed.
const MAX_GLOBAL_BYTES: usize = 16 << 20;
/// The history looks for each value that scripts set in everything it saves.
const MAX_VALUES: usize = 1000;
/// Values that are remembered even if they are replaced. Shorter ones are not private, and longer
/// ones would take too much memory.
const TRACKED_VALUE_LENGTHS: RangeInclusive<usize> = crate::exec::MIN_SECRET_LENGTH..=4096;

/// The engine looks for its time limit between instructions, and a few built-in functions can take
/// much longer than that. This is how long to wait before the thread is left behind.
const GRACE: Duration = Duration::from_secs(1);
const MAX_LEFT_BEHIND: usize = 4;
static LEFT_BEHIND: AtomicUsize = AtomicUsize::new(0);

enum Interrupted {
    Cancelled,
    TimedOut,
    Failed(String),
}

/// Tells [`supervised`] by when the running script has to end.
struct Watch(Mutex<Instant>);

impl Watch {
    fn set_deadline(&self, deadline: Instant) {
        *self.0.lock() = deadline;
    }
}

/// Counts the threads that nobody waits for any more, until they end.
#[derive(Default)]
struct Presence(AtomicBool);

impl Presence {
    /// Called once by the thread and once by the one that stops waiting for it.
    fn leave(&self) -> bool {
        self.0.swap(true, Ordering::AcqRel)
    }
}

struct EndOfThread(Arc<Presence>);

impl Drop for EndOfThread {
    fn drop(&mut self) {
        if self.0.leave() {
            LEFT_BEHIND.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Runs `work` on a thread of its own and blocks until it ends, is cancelled or takes too long.
fn supervised<T: Send + 'static>(
    cancel: &CancellationToken,
    work: impl FnOnce(&Watch) -> T + Send + 'static,
) -> Result<T, Interrupted> {
    if LEFT_BEHIND.load(Ordering::Acquire) >= MAX_LEFT_BEHIND {
        return Err(Interrupted::Failed(
            "earlier scripts did not stop yet: try again later".into(),
        ));
    }
    let watch = Arc::new(Watch(Mutex::new(Instant::now() + HANDLER_BUDGET)));
    let presence = Arc::new(Presence::default());
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("http-script".into())
        .stack_size(THREAD_STACK)
        .spawn({
            let watch = watch.clone();
            let end = EndOfThread(presence.clone());
            move || {
                let _end = end;
                // Nobody receives it after a stop.
                sender.send(work(&watch)).ok();
            }
        })
        .map_err(|error| Interrupted::Failed(format!("cannot start a thread: {error}")))?;
    let interrupted = loop {
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok(result) => return Ok(result),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Interrupted::Failed("the script engine failed".into()));
            }
            Err(RecvTimeoutError::Timeout) if cancel.is_cancelled() => {
                break Interrupted::Cancelled;
            }
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= *watch.0.lock() + GRACE {
                    break Interrupted::TimedOut;
                }
            }
        }
    };
    LEFT_BEHIND.fetch_add(1, Ordering::AcqRel);
    if presence.leave() {
        LEFT_BEHIND.fetch_sub(1, Ordering::AcqRel);
    }
    Err(interrupted)
}

/// Outcome of one `client.test(name, fn)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpScriptTest {
    pub name: String,
    pub passed: bool,
    pub message: Option<String>,
}

/// Logs, tests and errors from the handlers of one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HttpScriptResult {
    pub tests: Vec<HttpScriptTest>,
    pub logs: Vec<String>,
    pub error: Option<String>,
}

/// Logs from the pre-request scripts of one request. No tests and no error:
/// a script error prevents the request from being sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HttpPreScriptResult {
    pub logs: Vec<String>,
}

/// What handlers changed in `client.global`. Callers apply it to the live map instead of
/// replacing the map, so a request that finishes later does not undo keys a concurrent one set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GlobalsDelta {
    pub set: HashMap<String, String>,
    pub removed: Vec<String>,
}

impl GlobalsDelta {
    pub(crate) fn between(
        before: &HashMap<String, String>,
        after: &HashMap<String, String>,
    ) -> Self {
        let set = after
            .iter()
            .filter(|(k, v)| before.get(*k) != Some(*v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let removed = before
            .keys()
            .filter(|k| !after.contains_key(*k))
            .cloned()
            .collect();
        Self { set, removed }
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.removed.is_empty()
    }

    pub fn apply(&self, globals: &mut HashMap<String, String>) {
        for k in &self.removed {
            globals.remove(k);
        }
        globals.extend(self.set.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}

/// The variables that scripts share through `client.global`. They are never saved.
#[derive(Clone, Default)]
pub struct Globals(Arc<Mutex<HashMap<String, String>>>);

impl Globals {
    pub fn snapshot(&self) -> HashMap<String, String> {
        self.0.lock().clone()
    }

    pub fn names(&self) -> HashSet<String> {
        self.0.lock().keys().cloned().collect()
    }

    pub fn apply(&self, delta: &GlobalsDelta) {
        delta.apply(&mut self.0.lock());
    }
}

fn globals_size(globals: &HashMap<String, String>) -> usize {
    globals
        .iter()
        .map(|(name, value)| name.len() + value.len())
        .sum()
}

#[derive(Default)]
pub(crate) struct HandlerOutcome {
    pub result: HttpScriptResult,
    pub globals: HashMap<String, String>,
    /// Values that were set, with the ones that were replaced since.
    pub values: HashSet<String>,
}

/// Runs every handler against `response` on a thread of its own, and waits for them. `None` when
/// `cancel` fired.
pub(crate) fn run_handlers(
    handlers: Vec<String>,
    response: Option<&HttpResponse>,
    globals: HashMap<String, String>,
    cancel: &CancellationToken,
) -> Option<HandlerOutcome> {
    let failed = |error: String, globals| HandlerOutcome {
        result: HttpScriptResult {
            error: Some(error),
            ..HttpScriptResult::default()
        },
        globals,
        ..HandlerOutcome::default()
    };
    let Some(response) = response else {
        return Some(failed(
            "no response to run handlers against".into(),
            globals,
        ));
    };
    let response = match response_json(response) {
        Ok(response) => response,
        Err(error) => return Some(failed(error.to_string(), globals)),
    };
    let before = globals.clone();
    let result = supervised(cancel, {
        let cancel = cancel.clone();
        move |watch| {
            let mut outcome = HandlerOutcome {
                globals,
                ..HandlerOutcome::default()
            };
            for handler in handlers {
                let deadline = Instant::now() + HANDLER_BUDGET;
                watch.set_deadline(deadline);
                if let Err(error) =
                    eval_handler(&handler, &response, &mut outcome, &cancel, deadline)
                {
                    outcome.result.error = Some(error);
                }
                if outcome.result.error.is_some() || cancel.is_cancelled() {
                    break;
                }
            }
            limit_output(&mut outcome.result);
            outcome
        }
    });
    if cancel.is_cancelled() {
        return None;
    }
    match result {
        Ok(outcome) => Some(outcome),
        Err(Interrupted::Cancelled) => None,
        Err(Interrupted::TimedOut) => Some(failed("handler timed out".into(), before)),
        Err(Interrupted::Failed(error)) => Some(failed(error, before)),
    }
}

fn limit_output(result: &mut HttpScriptResult) {
    let mut room = MAX_LOG_BYTES;
    let mut fits = |length: usize| {
        room = room.saturating_sub(length + 1);
        room > 0
    };
    if let Some(end) = result.logs.iter().position(|line| !fits(line.len())) {
        result.logs.truncate(end);
        result.logs.push(LOG_IS_FULL.to_owned());
    }
    let mut room = MAX_LOG_BYTES;
    let end = result.tests.iter().position(|test| {
        room = room.saturating_sub(test.name.len() + test.message.as_ref().map_or(0, String::len));
        room == 0
    });
    let end = end.unwrap_or(result.tests.len()).min(MAX_TESTS);
    let left_out = result.tests.len() - end;
    if left_out > 0 {
        // A failed test must not disappear.
        let failed = result
            .tests
            .iter()
            .skip(end)
            .filter(|test| !test.passed)
            .count();
        result.tests.truncate(end);
        result.tests.push(HttpScriptTest {
            name: format!("{left_out} more tests"),
            passed: failed == 0,
            message: (failed > 0).then(|| format!("{failed} of them failed")),
        });
    }
    if let Some(error) = &mut result.error
        && error.len() > MAX_LOG_BYTES
    {
        error.truncate(error.floor_char_boundary(MAX_LOG_BYTES));
    }
}

fn eval_handler(
    source: &str,
    response: &str,
    outcome: &mut HandlerOutcome,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<(), String> {
    use rquickjs::{Context, Runtime};

    let runtime = Runtime::new().map_err(|e| format!("javascript runtime: {e}"))?;
    // A handler that allocates without bound fails with an out-of-memory error instead.
    runtime.set_memory_limit(HANDLER_MEMORY);
    runtime.set_max_stack_size(HANDLER_STACK);
    // A `while (true) {}` must not hang the request.
    let cancel = cancel.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        cancel.is_cancelled() || Instant::now() >= deadline
    })));
    let context = Context::full(&runtime).map_err(|e| format!("javascript context: {e}"))?;

    let program = format!(
        "{PRELUDE}\nvar __scriptError = null;\ntry {{\n{source}\n}} catch (e) {{\n  if (!__exited) __scriptError = String(e && e.message ? e.message : e);\n}}\n__finish();\n"
    );
    let globals = serde_json::to_string(&outcome.globals).map_err(|e| e.to_string())?;

    context.with(|ctx| {
        let failed = |e| {
            if Instant::now() >= deadline {
                "handler timed out".to_string()
            } else {
                format!("handler: {}", pre_request::describe(&ctx, e).2)
            }
        };
        // Parsed as JSON and not as a part of the program, where a `__proto__` has another meaning.
        ctx.globals()
            .set("__response", ctx.json_parse(response).map_err(failed)?)
            .map_err(failed)?;
        ctx.globals()
            .set("__savedGlobals", ctx.json_parse(globals).map_err(failed)?)
            .map_err(failed)?;
        ctx.eval::<(), _>(program).map_err(failed)?;
        let finish: String = ctx.eval("__result").map_err(failed)?;
        let parsed: Json =
            serde_json::from_str(&finish).map_err(|e| format!("handler result json: {e}"))?;
        let strings = |name: &str| {
            parsed
                .get(name)
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        outcome.values.extend(strings("values"));
        outcome.result.logs.extend(strings("logs"));
        outcome.result.tests.extend(
            parsed
                .get("tests")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| {
                    Some(HttpScriptTest {
                        name: v.get("name")?.as_str()?.to_owned(),
                        passed: v.get("passed")?.as_bool()?,
                        message: v.get("message").and_then(|m| m.as_str()).map(str::to_owned),
                    })
                }),
        );
        outcome.result.error = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let globals = parsed
            .get("globals")
            .and_then(|v| v.as_object())
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| json_to_string(v).map(|s| (k.clone(), s)))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        if globals_size(&globals) > MAX_GLOBAL_BYTES {
            return Err("client.global cannot hold more than 16 MB".into());
        }
        outcome.globals = globals;
        Ok(())
    })
}

const PRELUDE: &str = r#"
var __logs = [];
var __tests = [];
var __exited = false;
var __finishing = false;
var __EXIT = { exit: true };
// Without a prototype, `__proto__` is a name like the others.
var __globals = Object.assign(Object.create(null), __savedGlobals);
var __values = Object.create(null);
var __valueCount = 0;
var __result = "";

function __stringify(v) {
  if (v === null || v === undefined) return "";
  if (typeof v === "string") return v;
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  try { return JSON.stringify(v); } catch (e) { return String(v); }
}

var response = {
  status: __response.status,
  statusText: __response.statusText,
  body: __response.body,
  headers: {
    valueOf: function(name) {
      name = String(name).toLowerCase();
      for (var i = 0; i < __response.headers.length; i++) {
        if (__response.headers[i][0].toLowerCase() === name) return __response.headers[i][1];
      }
      return null;
    },
    valuesOf: function(name) {
      name = String(name).toLowerCase();
      var out = [];
      for (var i = 0; i < __response.headers.length; i++) {
        if (__response.headers[i][0].toLowerCase() === name) out.push(__response.headers[i][1]);
      }
      return out;
    }
  },
  contentType: {
    mimeType: __response.contentType.mimeType || "",
    charset: __response.contentType.charset || ""
  }
};

var client = {
  global: {
    set: function(name, value) {
      value = __stringify(value);
      if (value.length >= 4 && value.length <= 4096 && !(value in __values)) {
        if (__valueCount >= 1000) throw new Error("a script cannot set more than 1000 values");
        __values[value] = true;
        __valueCount++;
      }
      __globals[String(name)] = value;
    },
    get: function(name) {
      name = String(name);
      return Object.prototype.hasOwnProperty.call(__globals, name) ? __globals[name] : undefined;
    },
    clear: function(name) { delete __globals[String(name)]; },
    clearAll: function() { __globals = Object.create(null); },
    isEmpty: function() { return Object.keys(__globals).length === 0; }
  },
  test: function(name, fn) { __tests.push({ name: String(name), fn: fn }); },
  assert: function(condition, message) {
    if (!condition) throw new Error(message == null ? "assertion failed" : String(message));
  },
  log: function(text) { __logs.push(__stringify(text)); },
  // Stops the script, but not the tests it already registered: they run in __finish.
  exit: function() { __exited = true; if (!__finishing) throw __EXIT; }
};

var console = { log: function(text) { client.log(text); } };

function __finish() {
  var tests = [];
  __finishing = true;
  if (!__scriptError) {
    for (var i = 0; i < __tests.length; i++) {
      var t = __tests[i];
      try {
        t.fn();
        tests.push({ name: t.name, passed: true, message: null });
      } catch (e) {
        tests.push({ name: t.name, passed: false, message: String(e && e.message ? e.message : e) });
      }
    }
  }
  __result = JSON.stringify({ globals: __globals, values: Object.keys(__values), logs: __logs, tests: tests, error: __scriptError });
}
"#;

/// What `response` is made from in a handler.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScriptResponse<'a> {
    status: u16,
    status_text: &'a str,
    body: ScriptBody<'a>,
    headers: &'a [(String, String)],
    content_type: ScriptContentType,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ScriptBody<'a> {
    Json(&'a RawValue),
    Text(&'a str),
    None,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScriptContentType {
    mime_type: String,
    charset: String,
}

fn response_json(response: &HttpResponse) -> serde_json::Result<String> {
    let body = match response.body.as_deref() {
        Some(text) if is_json_response(response) => {
            serde_json::from_str(text).map_or(ScriptBody::Text(text), ScriptBody::Json)
        }
        Some(text) => ScriptBody::Text(text),
        None => ScriptBody::None,
    };
    let (mime_type, charset) = content_type_parts(response.content_type.as_deref());
    serde_json::to_string(&ScriptResponse {
        status: response.status,
        status_text: &response.status_text,
        body,
        headers: &response.headers,
        content_type: ScriptContentType { mime_type, charset },
    })
}

fn is_json_response(response: &HttpResponse) -> bool {
    response
        .content_type
        .as_deref()
        .map(|ct| {
            let mime = ct
                .split(';')
                .next()
                .unwrap_or(ct)
                .trim()
                .to_ascii_lowercase();
            mime == "application/json" || mime.ends_with("+json")
        })
        .unwrap_or(false)
}

fn content_type_parts(raw: Option<&str>) -> (String, String) {
    let Some(raw) = raw else {
        return (String::new(), String::new());
    };
    let mut mime = String::new();
    let mut charset = String::new();
    for (i, part) in raw.split(';').enumerate() {
        let part = part.trim();
        if i == 0 {
            mime = part.to_owned();
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("charset=") {
            charset = v.trim().trim_matches('"').to_owned();
        }
    }
    (mime, charset)
}

fn json_to_string(v: &Json) -> Option<String> {
    match v {
        Json::Null => Some(String::new()),
        Json::Bool(b) => Some(b.to_string()),
        Json::Number(n) => Some(n.to_string()),
        Json::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
pub(crate) fn run_inline_handlers(
    sources: &[&str],
    response: &HttpResponse,
    globals: &mut HashMap<String, String>,
) -> HttpScriptResult {
    let sources = sources.iter().map(|source| source.to_string()).collect();
    let outcome = run_handlers(
        sources,
        Some(response),
        globals.clone(),
        &CancellationToken::new(),
    )
    .unwrap();
    *globals = outcome.globals;
    outcome.result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_response(body: &str) -> HttpResponse {
        HttpResponse {
            status: 201,
            status_text: "Created".into(),
            version: "HTTP/1.1".into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            content_type: Some("application/json".into()),
            redirects: vec![],
            body: Some(body.into()),
            bytes: None,
            undecoded: None,
            size: body.len() as f64,
            truncated: false,
            ttfb_ms: 1.0,
            total_ms: 2.0,
        }
    }

    #[test]
    fn sets_global_from_json_body() {
        let mut globals = HashMap::new();
        let response = json_response(r#"{"access_token":"tok-1"}"#);
        let result = run_inline_handlers(
            &[r#"
                client.test("ok", function() {
                    client.assert(response.status === 201, "bad status");
                });
                client.global.set("access_token", response.body.access_token);
                "#],
            &response,
            &mut globals,
        );
        assert_eq!(
            globals.get("access_token").map(String::as_str),
            Some("tok-1")
        );
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.tests.len(), 1);
        assert!(result.tests[0].passed);
    }

    #[test]
    fn failed_assert_marks_test_failed() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let result = run_inline_handlers(
            &[
                r#"client.test("status", function() { client.assert(response.status === 200, "nope"); });"#,
            ],
            &response,
            &mut globals,
        );
        assert!(!result.tests[0].passed);
        assert!(
            result.tests[0]
                .message
                .as_deref()
                .is_some_and(|m| m.contains("nope"))
        );
    }

    #[test]
    fn runaway_handler_times_out() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let started = std::time::Instant::now();
        let result = run_inline_handlers(&["while (true) {}"], &response, &mut globals);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(result.error.as_deref(), Some("handler timed out"));
    }

    #[test]
    fn unbounded_allocation_fails_instead_of_growing() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let result = run_inline_handlers(
            &["var a = []; while (true) a.push(new Array(1 << 16).fill(1));"],
            &response,
            &mut globals,
        );
        assert!(result.error.is_some());
    }

    #[test]
    fn unbounded_recursion_fails() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let result = run_inline_handlers(&["function f() { f(); } f();"], &response, &mut globals);
        assert!(result.error.is_some());
    }

    #[test]
    fn runaway_loop_in_a_test_times_out() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let result = run_inline_handlers(
            &[r#"client.test("spin", function() { while (true) {} });"#],
            &response,
            &mut globals,
        );
        assert_eq!(result.error.as_deref(), Some("handler timed out"));
    }

    #[test]
    fn exit_runs_registered_tests_and_stops_the_script() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let result = run_inline_handlers(
            &[r#"
                client.test("before", function() { client.assert(response.status === 201); });
                client.exit();
                client.test("after", function() {});
                client.global.set("late", "1");
                "#],
            &response,
            &mut globals,
        );
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(
            result
                .tests
                .iter()
                .map(|t| (t.name.as_str(), t.passed))
                .collect::<Vec<_>>(),
            [("before", true)]
        );
        assert!(!globals.contains_key("late"));
    }

    fn run_js(source: &str) -> Result<PreRequestOutcome, String> {
        let http = format!("< {{%\n{source}\n%}}\nGET https://example.com/\n");
        run_http(&http, &HashMap::new(), &HashMap::new(), false, None)
    }

    fn run_http(
        http: &str,
        env: &HashMap<String, String>,
        globals: &HashMap<String, String>,
        env_first: bool,
        base_dir: Option<&std::path::Path>,
    ) -> Result<PreRequestOutcome, String> {
        match run_http_pre_request(
            http,
            env,
            globals,
            env_first,
            base_dir,
            &CancellationToken::new(),
        ) {
            Ok(outcome) => Ok(outcome),
            Err(PreRequestError::Failed(message)) => Err(message),
            Err(PreRequestError::Cancelled) => Err("cancelled".into()),
        }
    }

    #[test]
    fn promise_rejections_fail_like_throws() {
        let expected = run_js("client.log('before'); throw new Error('x');").unwrap_err();
        for source in [
            "client.log('before'); (async () => { throw new Error('x'); })();",
            "Promise.resolve().then(() => { client.log('before'); throw new Error('x'); }); 0;",
        ] {
            assert_eq!(run_js(source).unwrap_err(), expected);
        }
    }

    #[test]
    fn promise_jobs_can_handle_rejections() {
        let out = run_js("const p = Promise.reject('x'); Promise.resolve().then(() => p.catch(e => client.log(e)));")
            .unwrap();
        assert_eq!(out.logs, ["x"]);
    }

    #[test]
    fn promise_jobs_must_finish() {
        assert!(
            run_js("new Promise(() => {});")
                .unwrap_err()
                .contains("pending")
        );
        assert!(
            run_js("function again() { Promise.resolve().then(again); } again();")
                .unwrap_err()
                .contains("timed out")
        );
    }

    #[test]
    fn request_variables_pass_to_the_next_script() {
        let http = r#"< {%
request.variables.set("a", "1");
client.global.set("g", "1");
%}
< {%
if (request.variables.get("a") !== "1") throw new Error("var");
if (client.global.get("g") !== "1") throw new Error("global");
request.variables.set("b", "2");
%}
GET https://example.com/
"#;
        let out = run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
        assert_eq!(out.request_vars.get("a").map(String::as_str), Some("1"));
        assert_eq!(out.request_vars.get("b").map(String::as_str), Some("2"));
        assert_eq!(out.globals.get("g").map(String::as_str), Some("1"));
    }

    #[test]
    fn variable_get_and_environment_get_return_null_when_missing() {
        run_js(
            r#"
if (request.variables.get("missing") !== null) throw new Error("var " + request.variables.get("missing"));
if (request.environment.get("missing") !== null) throw new Error("env");
"#,
        )
        .unwrap();
    }

    #[test]
    fn is_empty_clear_and_clear_all() {
        let out = run_js(
            r#"
if (!request.variables.isEmpty()) throw new Error("start");
request.variables.set("a", "1");
request.variables.set("b", "2");
if (request.variables.isEmpty()) throw new Error("full");
request.variables.clear("a");
if (request.variables.get("a") !== null) throw new Error("a");
if (request.variables.get("b") !== "2") throw new Error("b");
request.variables.clearAll();
if (!request.variables.isEmpty()) throw new Error("all");
request.variables.set("c", "3");
"#,
        )
        .unwrap();
        assert_eq!(out.request_vars.get("c").map(String::as_str), Some("3"));
        assert!(!out.request_vars.contains_key("a"));
    }

    #[test]
    fn a_number_is_stringified() {
        let out = run_js(r#"request.variables.set("n", 5);"#).unwrap();
        assert_eq!(out.request_vars.get("n").map(String::as_str), Some("5"));
    }

    #[test]
    fn an_array_is_rejected() {
        let err = run_js(r#"request.variables.set("a", [1, 2]);"#).unwrap_err();
        assert!(err.contains("collections are not supported"), "{err}");
    }

    #[test]
    fn an_exception_includes_logs_recorded_before_it() {
        let err = run_js(r#"client.log("alpha"); client.log("beta"); throw new Error("boom");"#)
            .unwrap_err();
        assert_eq!(
            err,
            "pre-request script: Error: boom\nclient.log output:\nalpha\nbeta"
        );
    }

    #[test]
    fn an_exception_without_logs_only_shows_the_error() {
        let err = run_js(r#"throw new Error("boom");"#).unwrap_err();
        assert_eq!(err, "pre-request script: Error: boom");
    }

    #[test]
    fn a_timeout_includes_the_log_line() {
        let err = run_js(r#"client.log("a"); while (true) {}"#).unwrap_err();
        assert!(err.contains("timed out after 500 ms"), "{err}");
        assert!(err.lines().skip(1).any(|line| line == "a"), "{err}");
    }

    #[test]
    fn out_of_memory_includes_the_log_line() {
        let err = run_js(r#"client.log("before-oom"); var a = []; while (true) a.push(new Array(1 << 16).fill(1));"#)
            .unwrap_err();
        assert!(err.to_ascii_lowercase().contains("out of memory"), "{err}");
        assert!(err.contains("before-oom"), "{err}");
    }

    #[test]
    fn two_scripts_of_300ms_each_finish() {
        let http = r#"< {%
var start = Date.now(); while (Date.now() - start < 300) {}
request.variables.set("a", "1");
%}
< {%
var start = Date.now(); while (Date.now() - start < 300) {}
if (request.variables.get("a") !== "1") throw new Error("missing");
request.variables.set("b", "2");
%}
GET https://example.com/
"#;
        let started = std::time::Instant::now();
        let out = run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(out.request_vars.get("b").map(String::as_str), Some("2"));
    }

    #[test]
    fn client_exit_keeps_what_was_set_before_it() {
        let http = r#"< {%
request.variables.set("kept", "1");
client.global.set("keptg", "1");
client.exit();
request.variables.set("late", "1");
client.global.set("lateg", "1");
%}
< {%
request.variables.set("second", "1");
%}
GET https://example.com/
"#;
        let out = run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
        assert_eq!(out.request_vars.get("kept").map(String::as_str), Some("1"));
        assert_eq!(out.globals.get("keptg").map(String::as_str), Some("1"));
        assert!(!out.request_vars.contains_key("late"));
        assert!(!out.globals.contains_key("lateg"));
        assert_eq!(
            out.request_vars.get("second").map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn iso_timestamp_in_code_is_a_reference_error() {
        let err = run_js("var x = $isoTimestamp;").unwrap_err();
        assert!(err.contains("ReferenceError"), "{err}");
    }

    #[test]
    fn top_level_await_is_rejected_before_the_script_runs() {
        let err = run_js("client.log(\"before\");\nawait sleep(100);").unwrap_err();
        assert!(
            err.contains("await is not supported in pre-request scripts"),
            "{err}"
        );
        assert!(
            !err.lines().skip(1).any(|line| line.contains("before")),
            "{err}"
        );
    }

    #[test]
    fn await_inside_a_string_template_or_comment_is_allowed() {
        let out = run_js(
            r#"
var s = "await";
var t = `await ${1}`;
// await
/* await */
client.log(s + t);
"#,
        )
        .unwrap();
        assert_eq!(out.logs, vec!["awaitawait 1".to_owned()]);
    }

    #[test]
    fn an_async_function_with_await_is_allowed() {
        let out = run_js(
            r#"
async function f() { await 1; }
client.log("ok");
"#,
        )
        .unwrap();
        assert_eq!(out.logs, vec!["ok".to_owned()]);
    }

    #[test]
    fn try_get_substituted_sees_a_variable_set_above() {
        let http = "< {%\nrequest.variables.set(\"id\", \"42\");\nvar body = request.body.tryGetSubstituted();\nif (body !== \"id=42\") throw new Error(JSON.stringify(body));\n%}\nPOST https://example.com/x\nContent-Type: text/plain\n\nid={{id}}\n";
        run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
    }

    #[test]
    fn a_header_exposes_raw_and_substituted_values() {
        let http = r#"< {%
request.variables.set("tok", "abc");
var h = request.headers.findByName("x-token");
if (!h || h.name !== "X-Token") throw new Error("name");
if (h.getRawValue() !== "{{tok}}") throw new Error(h.getRawValue());
if (h.tryGetSubstitutedValue() !== "abc") throw new Error(h.tryGetSubstitutedValue());
var all = request.headers.all();
if (all.length !== 2 || all[1].name !== "Accept" || all[1].getRawValue() !== "application/json") throw new Error("all");
%}
GET https://example.com/
X-Token: {{tok}}
Accept: application/json
"#;
        run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
    }

    #[test]
    fn find_by_name_is_case_insensitive_or_null() {
        let http = r#"< {%
var h = request.headers.findByName("AcCePt");
if (!h || h.name !== "Accept" || h.getRawValue() !== "text/plain") throw new Error("found");
if (typeof h.tryGetSubstitutedValue !== "function") throw new Error("method");
if (request.headers.findByName("missing") !== null) throw new Error("null");
%}
GET https://example.com/
Accept: text/plain
"#;
        run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
    }

    #[test]
    fn substituted_bodies_match_what_is_sent() {
        let form = "< {%\nvar body = request.body.tryGetSubstituted();\nif (body !== \"a=1&b=2\") throw new Error(JSON.stringify(body));\n%}\nPOST https://example.com/\nContent-Type: application/x-www-form-urlencoded\n\na = 1 &\nb = 2\n";
        run_http(form, &HashMap::new(), &HashMap::new(), false, None).unwrap();
        let multipart = "< {%\nvar body = request.body.tryGetSubstituted();\nif (body !== \"--xyz\\r\\nfield\\r\\n--xyz--\") throw new Error(JSON.stringify(body));\n%}\nPOST https://example.com/\nContent-Type: multipart/form-data; boundary=xyz\n\n--xyz\nfield\n--xyz--\n";
        run_http(multipart, &HashMap::new(), &HashMap::new(), false, None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("payload.txt"), "hello {{name}}\n").unwrap();
        let file = "< {%\nvar body = request.body.tryGetSubstituted();\nif (body !== \"hello {{name}}\\n\") throw new Error(JSON.stringify(body));\n%}\nPOST https://example.com/\nContent-Type: text/plain\n\n< ./payload.txt\n";
        run_http(
            file,
            &HashMap::new(),
            &HashMap::new(),
            false,
            Some(dir.path()),
        )
        .unwrap();
        std::fs::write(dir.path().join("bin.dat"), [0xff, 0xfe, b'A']).unwrap();
        let binary = "< {%\nvar body = request.body.tryGetSubstituted();\nif (body.indexOf(\"\\uFFFD\") < 0 || body.indexOf(\"A\") < 0) throw new Error(JSON.stringify(body));\n%}\nPOST https://example.com/\nContent-Type: application/octet-stream\n\n< ./bin.dat\n";
        run_http(
            binary,
            &HashMap::new(),
            &HashMap::new(),
            false,
            Some(dir.path()),
        )
        .unwrap();
    }

    #[test]
    fn basic_authorization_is_base64() {
        let http = r#"< {%
var h = request.headers.findByName("Authorization");
if (h.tryGetSubstitutedValue() !== "Basic dXNlcjpwYXNz") throw new Error(h.tryGetSubstitutedValue());
if (h.getRawValue() !== "Basic user pass") throw new Error(h.getRawValue());
%}
GET https://example.com/
Authorization: Basic user pass
"#;
        run_http(http, &HashMap::new(), &HashMap::new(), false, None).unwrap();
    }

    #[test]
    fn environment_get_sees_the_selected_environment_and_shared_only() {
        let envs = crate::env::Environments::from_json(
            r#"{"$shared":{"shared":"s","name":"public-shared"},"dev":{"host":"public-host"}}"#,
            r#"{"$shared":{"name":"private-shared"},"dev":{"token":"secret","host":"private-host"}}"#,
        )
        .unwrap();
        let env = envs.variables(Some("dev"));
        let globals = HashMap::from([("ghost".into(), "from-global".into())]);
        let http = r#"@filevar = fromfile
< {%
if (request.environment.get("host") !== "private-host") throw new Error("host " + request.environment.get("host"));
if (request.environment.get("token") !== "secret") throw new Error("token");
if (request.environment.get("name") !== "private-shared") throw new Error("name " + request.environment.get("name"));
if (request.environment.get("shared") !== "s") throw new Error("shared");
if (request.environment.get("filevar") !== null) throw new Error("file");
if (request.environment.get("ghost") !== null) throw new Error("global");
if (request.environment.get("missing") !== null) throw new Error("missing");
var url = request.url.tryGetSubstituted();
if (url !== "https://private-host/fromfile") throw new Error(url);
request.variables.set("host", "override");
if (request.url.tryGetSubstituted() !== "https://private-host/fromfile") throw new Error("overrode");
%}
GET https://{{host}}/{{filevar}}
"#;
        run_http(http, &env, &globals, true, None).unwrap();
    }

    fn unsupported(source: &str, needle: &str) {
        let err = run_js(source).unwrap_err();
        assert!(err.contains(needle), "{err}");
        assert!(
            err.contains("is not supported in pre-request scripts"),
            "{err}"
        );
    }

    #[test]
    fn client_test_is_not_supported() {
        unsupported(r#"client.test("x", function() {})"#, "client.test");
    }

    #[test]
    fn client_assert_is_not_supported() {
        unsupported("client.assert(true)", "client.assert");
    }

    #[test]
    fn crypto_subtle_is_not_supported() {
        unsupported("crypto.subtle.digest()", "crypto.subtle");
    }

    #[test]
    fn crypto_hmac_sha3_is_not_supported() {
        unsupported("crypto.hmac.sha3()", "crypto.hmac.sha3");
    }

    #[test]
    fn jwt_is_not_supported() {
        unsupported("jwt.sign()", "jwt");
    }

    #[test]
    fn client_global_headers_is_not_supported() {
        unsupported(
            r#"client.global.headers.add("A", "b")"#,
            "client.global.headers",
        );
    }

    #[test]
    fn client_variables_is_not_supported() {
        unsupported(r#"client.variables.set("a", "b")"#, "client.variables");
    }

    #[test]
    fn sleep_is_not_supported() {
        unsupported("sleep(1)", "sleep");
    }

    #[test]
    fn set_timeout_is_not_supported() {
        unsupported("setTimeout(function() {}, 1)", "setTimeout");
    }

    #[test]
    fn clear_timeout_is_not_supported() {
        unsupported("clearTimeout(1)", "clearTimeout");
    }

    #[test]
    fn request_iteration_is_not_supported() {
        unsupported("request.iteration()", "request.iteration");
    }

    #[test]
    fn request_template_value_is_not_supported() {
        unsupported("request.templateValue()", "request.templateValue");
    }

    #[test]
    fn uuid_in_code_hints_at_the_placeholder() {
        let err = run_js("var x = $uuid;").unwrap_err();
        assert!(
            err.contains(
                "$uuid is not supported in pre-request scripts; use {{$uuid}} in the request"
            ),
            "{err}"
        );
    }

    #[test]
    fn env_user_names_env() {
        let err = run_js("var x = $env.USER;").unwrap_err();
        assert!(
            err.contains("$env is not supported in pre-request scripts"),
            "{err}"
        );
    }

    #[test]
    fn random_uuid_names_random() {
        let err = run_js("var x = $random.uuid;").unwrap_err();
        assert!(
            err.contains("$random is not supported in pre-request scripts"),
            "{err}"
        );
    }

    #[test]
    fn a_handler_sees_the_response_as_it_is() {
        let mut globals = HashMap::from([("__proto__".to_owned(), "a".to_owned())]);
        let mut response = json_response(r#"{"__proto__": {"id": 7}, "text": "\u2028%}"}"#);
        response.headers.push(("X-Many".into(), "1".into()));
        response.headers.push(("x-many".into(), "2".into()));
        response.content_type = Some("application/problem+json; charset=UTF-8".into());
        let source = r#"
            client.log(Object.keys(response.body));
            client.log(response.body["__proto__"].id);
            client.log(response.headers.valueOf("X-MANY") + response.headers.valuesOf("x-many").length);
            client.log(response.contentType.mimeType + " " + response.contentType.charset);
            client.log(response.statusText);
            client.log(client.global.get("__proto__"));
        "#;
        let result = run_inline_handlers(&[source], &response, &mut globals);
        assert_eq!(result.error, None);
        assert_eq!(
            result.logs,
            [
                r#"["__proto__","text"]"#,
                "7",
                "12",
                "application/problem+json utf-8",
                "Created",
                "a"
            ]
        );
        response.body = Some("{not json".into());
        let result = run_inline_handlers(&["client.log(response.body)"], &response, &mut globals);
        assert_eq!(result.logs, ["{not json"]);
        response.body = None;
        let result = run_inline_handlers(
            &["client.log(response.body === null)"],
            &response,
            &mut globals,
        );
        assert_eq!(result.logs, ["true"]);
    }

    #[test]
    fn an_error_ends_the_handlers_after_it_and_names_the_problem() {
        let mut globals = HashMap::new();
        let response = json_response("{}");
        let result = run_inline_handlers(
            &[
                "client.global.set('a', '1'); client.log('one'); throw new Error('boom');",
                "client.log('two');",
            ],
            &response,
            &mut globals,
        );
        assert_eq!(result.error.as_deref(), Some("boom"));
        assert_eq!(result.logs, ["one"]);
        assert_eq!(globals["a"], "1");
        let result = run_inline_handlers(&["let = ;"], &response, &mut globals);
        let error = result.error.unwrap();
        assert!(error.contains("SyntaxError"), "{error}");
    }

    const OUTSIDE_WORLD: &str = r#"
        const names = ["require", "process", "std", "os", "fetch", "XMLHttpRequest", "WebSocket", "Deno", "Worker", "load"];
        for (const name of names) if (typeof globalThis[name] !== "undefined") throw new Error(name);
        client.log("alone");
    "#;

    #[test]
    fn scripts_cannot_reach_files_processes_or_the_network() {
        let response = json_response("{}");
        let result = run_inline_handlers(&[OUTSIDE_WORLD], &response, &mut HashMap::new());
        assert_eq!(
            (result.error, result.logs),
            (None, vec!["alone".to_owned()])
        );
        assert_eq!(run_js(OUTSIDE_WORLD).unwrap().logs, ["alone"]);
        for module in ["std", "os", "qjs:std", "fs", "./sign.js", "/etc/passwd"] {
            let error = run_js(&format!("import({module:?});")).unwrap_err();
            assert!(error.contains("could not load module"), "{module}: {error}");
        }
    }

    #[test]
    fn the_output_of_scripts_is_limited() {
        let response = json_response("{}");
        let source = "for (let i = 0; i < 100; i++) client.log('x'.repeat(100000));";
        let result = run_inline_handlers(&[source], &response, &mut HashMap::new());
        assert_eq!(result.error, None);
        for logs in [result.logs, run_js(source).unwrap().logs] {
            assert_eq!(logs.last().map(String::as_str), Some(LOG_IS_FULL));
            assert_eq!(logs.len(), 11);
        }
        let source =
            "for (let i = 0; i < 1500; i++) client.test('t', () => client.assert(i != 1400));";
        let tests = run_inline_handlers(&[source], &response, &mut HashMap::new()).tests;
        assert_eq!(tests.len(), MAX_TESTS + 1);
        let rest = tests.last().unwrap();
        assert_eq!((rest.name.as_str(), rest.passed), ("500 more tests", false));
    }

    #[test]
    fn the_variables_of_scripts_are_limited() {
        let response = json_response("{}");
        let many = "for (let i = 0; i < 1001; i++) client.global.set('k', 'value' + i);";
        let mut globals = HashMap::new();
        let error = run_inline_handlers(&[many], &response, &mut globals)
            .error
            .unwrap();
        assert!(error.contains("more than 1000 values"), "{error}");
        assert_eq!(globals["k"], "value999");
        let error = run_js(many).unwrap_err();
        assert!(error.contains("more than 1000 values"), "{error}");
        let large = "for (let i = 0; i < 17; i++) client.global.set('k' + i, 'x'.repeat(1 << 20));";
        let mut globals = HashMap::from([("kept".to_owned(), "1".to_owned())]);
        let error = run_inline_handlers(&[large], &response, &mut globals)
            .error
            .unwrap();
        assert!(error.contains("more than 16 MB"), "{error}");
        assert_eq!(globals.len(), 1);
        let error = run_js(large).unwrap_err();
        assert!(error.contains("more than 16 MB"), "{error}");
    }

    #[test]
    fn values_that_were_replaced_are_remembered() {
        let source = "client.global.set('t', 'first'); client.global.set('t', 'second'); client.global.set('t', 'abc');";
        let expected = HashSet::from(["first".to_owned(), "second".to_owned()]);
        let response = json_response("{}");
        let outcome = run_handlers(
            vec![source.into()],
            Some(&response),
            HashMap::new(),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(outcome.values, expected);
        assert_eq!(run_js(source).unwrap().values, expected);
    }

    #[test]
    fn a_handler_can_be_stopped() {
        let cancel = CancellationToken::new();
        let stop = std::thread::spawn({
            let cancel = cancel.clone();
            move || {
                std::thread::sleep(Duration::from_millis(50));
                cancel.cancel();
            }
        });
        let started = Instant::now();
        let response = json_response("{}");
        let outcome = run_handlers(
            vec!["while (true) {}".into()],
            Some(&response),
            HashMap::new(),
            &cancel,
        );
        assert!(outcome.is_none());
        assert!(
            started.elapsed() < Duration::from_millis(450),
            "{:?}",
            started.elapsed()
        );
        stop.join().unwrap();
    }

    /// The engine cannot interrupt this function.
    #[test]
    fn a_long_built_in_function_does_not_hold_up_the_request() {
        let started = Instant::now();
        let source = "Array.prototype.reverse.call({ length: 1e9 });";
        let mut globals = HashMap::from([("kept".to_owned(), "1".to_owned())]);
        let result = run_inline_handlers(&[source], &json_response("{}"), &mut globals);
        assert_eq!(result.error.as_deref(), Some("handler timed out"));
        assert_eq!(globals.len(), 1);
        let error = run_js(source).unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        let limit = 2 * (HANDLER_BUDGET + GRACE) + Duration::from_secs(1);
        assert!(started.elapsed() < limit, "{:?}", started.elapsed());
    }

    #[test]
    fn work_that_does_not_end_is_left_behind() {
        let (release, wait) = mpsc::channel::<()>();
        let started = Instant::now();
        let result = supervised(&CancellationToken::new(), move |_| wait.recv().ok());
        assert!(matches!(result, Err(Interrupted::TimedOut)));
        assert!(started.elapsed() >= HANDLER_BUDGET + GRACE);
        assert!(LEFT_BEHIND.load(Ordering::Acquire) >= 1);
        release.send(()).unwrap();
        let panicked = supervised(&CancellationToken::new(), |_| -> () {
            panic!("on purpose")
        });
        assert!(matches!(panicked, Err(Interrupted::Failed(_))));
    }
}
