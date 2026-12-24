//! Environments (`http-client.env.json`, `http-client.private.env.json`) and
//! `{{variable}}` substitution.
//!
//! ```json
//! { "$shared": { "version": "v1" }, "dev": { "host": "localhost:8080" } }
//! ```
//!
//! Lookup order for `{{name}}` with an environment selected: `run` overrides, the private
//! environment, the public environment, private `$shared`, public `$shared`, file variables
//! (`@name = …`), then dynamic variables. Without one, file variables come before `$shared`.
//! `{{var}}` inside an override value is resolved without the override layer.

use crate::{Error, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub const PUBLIC_FILE: &str = "http-client.env.json";
pub const PRIVATE_FILE: &str = "http-client.private.env.json";
const SHARED: &str = "$shared";

/// An environment file larger than this is a mistake.
const MAX_ENVIRONMENT_FILE_BYTES: u64 = 16 << 20;

type EnvMap = BTreeMap<String, BTreeMap<String, String>>;

/// The environment files that apply to a request file.
#[derive(Debug, Default, Clone)]
pub struct Environments {
    public: EnvMap,
    private: EnvMap,
}

/// Folders searched for env files: the request file's folder and its
/// ancestors up to (and including) `root`; `root` itself when the file is outside it.
fn search_dirs(file: Option<&Path>, root: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(mut dir) = file.and_then(Path::parent) {
        loop {
            dirs.push(dir.to_path_buf());
            if root.is_none_or(|r| dir == r || !dir.starts_with(r)) {
                break;
            }
            match dir.parent() {
                Some(p) => dir = p,
                None => break,
            }
        }
    }
    if let Some(r) = root
        && !dirs.iter().any(|d| d == r)
    {
        dirs.push(r.to_path_buf());
    }
    dirs
}

fn parse_env(text: &str) -> Result<EnvMap> {
    use serde_json::value::RawValue;

    let invalid = |e| Error::invalid(format!("invalid environment file: {e}"));
    // Editors on Windows (Notepad) save UTF-8 with a byte order mark, which serde_json rejects.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Box<RawValue> = serde_json::from_str(text).map_err(invalid)?;
    let mut out = EnvMap::new();
    if !value.get().starts_with('{') {
        return Ok(out);
    }
    let envs: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(value.get()).map_err(invalid)?;
    for (env, vars) in envs {
        if !vars.get().starts_with('{') {
            continue;
        }
        let vars: BTreeMap<String, Box<RawValue>> =
            serde_json::from_str(vars.get()).map_err(invalid)?;
        let mut map = BTreeMap::new();
        for (k, v) in vars {
            let raw = v.get();
            let s = match raw.as_bytes().first() {
                Some(b'"') => serde_json::from_str::<String>(raw).map_err(invalid)?,
                // Keep numeric tokens: Value::Number would round decimals and large integers.
                _ if is_variable(raw) => raw.to_owned(),
                // Objects configure other clients.
                _ => continue,
            };
            map.insert(k, s);
        }
        out.insert(env, map);
    }
    Ok(out)
}

/// Whether `value`, JSON text, is a string, a number or a boolean.
fn is_variable(value: &str) -> bool {
    matches!(
        value.as_bytes().first(),
        Some(b'"' | b'-' | b'0'..=b'9' | b't' | b'f')
    )
}

/// The nearest `name` in `dirs`, decoded like the editor opens it (a BOM, UTF-16, or a
/// legacy encoding such as GBK from Notepad's ANSI), so a file that shows fine in the editor
/// is never skipped as unreadable.
fn read_first(dirs: &[PathBuf], name: &str, budget: &crate::budget::Budget) -> Result<EnvMap> {
    for d in dirs {
        let p = d.join(name);
        if !p.is_file() {
            continue;
        }
        let bytes = budget.read_limited(&p, MAX_ENVIRONMENT_FILE_BYTES)?;
        let text = file_content::decode_text(bytes)
            .map_err(|_| Error::invalid(format!("{}: invalid environment file", p.display())))?
            .text;
        budget.check()?;
        return parse_env(&text)
            .map_err(|e| Error::invalid(format!("{}: {}", p.display(), e.message)));
    }
    Ok(EnvMap::new())
}

/// The public (or private) environment file that applies to `file`: the nearest existing one,
/// else a new one next to `file` holding a sample environment to fill in.
pub fn environment_file(file: &Path, root: Option<&Path>, private: bool) -> Result<PathBuf> {
    let name = if private { PRIVATE_FILE } else { PUBLIC_FILE };
    if let Some(found) = search_dirs(Some(file), root)
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
    {
        return Ok(found);
    }
    let dir = file
        .parent()
        .ok_or_else(|| Error::invalid("the request file has no folder"))?;
    let path = dir.join(name);
    std::fs::write(&path, "{\n  \"dev\": {\n    \"name\": \"value\"\n  }\n}\n")
        .map_err(|e| Error::internal(format!("cannot create {}: {e}", path.display())))?;
    Ok(path)
}

/// The key of a variable in an environment file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    pub path: PathBuf,
    /// 0-based.
    pub line: u32,
    /// In UTF-16 code units, with the quotes.
    pub columns: std::ops::Range<u32>,
}

/// Where `{{name}}` is defined in the environment files that apply to `file`: the key `name`
/// in each environment (and `$shared`) of the nearest private file, then of the nearest public
/// file — the lookup order. With `env`, only the key a request run in that environment reads.
pub fn variable_definitions(
    file: &Path,
    root: Option<&Path>,
    name: &str,
    env: Option<&str>,
) -> Vec<Definition> {
    let dirs = search_dirs(Some(file), root);
    let mut keys = Vec::new();
    for file_name in [PRIVATE_FILE, PUBLIC_FILE] {
        let Some(path) = dirs.iter().map(|d| d.join(file_name)).find(|p| p.is_file()) else {
            continue;
        };
        let budget = crate::budget::Budget::default();
        let Ok(bytes) = budget.read_limited(&path, MAX_ENVIRONMENT_FILE_BYTES) else {
            continue;
        };
        let Ok(text) = file_content::decode_text(bytes) else {
            continue;
        };
        let mut found = environment_keys(&text.text, name);
        if env.is_some() {
            // Of a key written twice, a run reads the last one.
            found.reverse();
        }
        for (key_env, range) in found {
            keys.push((
                key_env,
                Definition {
                    path: path.clone(),
                    line: range.0,
                    columns: range.1,
                },
            ));
        }
    }
    if let Some(env) = env {
        let used = [env, SHARED]
            .into_iter()
            .find_map(|wanted| keys.iter().position(|(e, _)| e == wanted));
        keys = used.map(|i| keys.swap_remove(i)).into_iter().collect();
    }
    keys.into_iter().map(|(_, location)| location).collect()
}

/// The environment and range of keys equal to `name` one level inside the top-level object (an
/// environment's variables), found by scanning the JSON text without building a value. Keys whose
/// value is not a variable (an object, an array or null) are left out.
fn environment_keys(text: &str, name: &str) -> Vec<(String, (u32, std::ops::Range<u32>))> {
    let mut found = Vec::new();
    let mut env = String::new();
    let (mut line, mut col) = (0u32, 0u32);
    let mut depth = 0usize;
    let mut chars = text.char_indices();
    // Whether a string may be a key: set after `{` or `,`.
    let mut expect_key = false;
    while let Some((from, c)) = chars.next() {
        match c {
            '"' => {
                let start = col;
                col += 1;
                let mut closing = None;
                let mut escaped = false;
                for (at, c) in chars.by_ref() {
                    col += c.len_utf16() as u32;
                    if escaped {
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == '"' {
                        closing = Some(at);
                        break;
                    }
                }
                if expect_key
                    && (depth == 1 || depth == 2)
                    && let Some(to) = closing
                    && let Some(value) = text[to + 1..].trim_start().strip_prefix(':')
                    && let Ok(key) = serde_json::from_str::<String>(&text[from..=to])
                {
                    if depth == 1 {
                        env = key;
                    } else if key == name && is_variable(value.trim_start()) {
                        found.push((env.clone(), (line, start..col)));
                    }
                }
                expect_key = false;
                continue;
            }
            '{' | '[' => {
                depth += 1;
                expect_key = c == '{';
            }
            '}' | ']' => depth = depth.saturating_sub(1),
            ',' => expect_key = true,
            ':' => expect_key = false,
            '\n' => {
                line += 1;
                col = 0;
                continue;
            }
            _ => {}
        }
        col += c.len_utf16() as u32;
    }
    found
}

impl Environments {
    pub fn load(file: Option<&Path>, root: Option<&Path>) -> Result<Self> {
        Self::load_with_budget(file, root, &Default::default())
    }

    pub(crate) fn load_with_budget(
        file: Option<&Path>,
        root: Option<&Path>,
        budget: &crate::budget::Budget,
    ) -> Result<Self> {
        let dirs = search_dirs(file, root);
        Ok(Self {
            public: read_first(&dirs, PUBLIC_FILE, budget)?,
            private: read_first(&dirs, PRIVATE_FILE, budget)?,
        })
    }

    pub fn from_json(public: &str, private: &str) -> Result<Self> {
        let p = |s: &str| {
            if s.trim().is_empty() {
                Ok(EnvMap::new())
            } else {
                parse_env(s)
            }
        };
        Ok(Self {
            public: p(public)?,
            private: p(private)?,
        })
    }

    /// Environment names (excluding `$shared`), sorted.
    pub fn names(&self) -> Vec<String> {
        let set: BTreeSet<&String> = self
            .public
            .keys()
            .chain(self.private.keys())
            .filter(|k| *k != SHARED)
            .collect();
        set.into_iter().cloned().collect()
    }

    /// Variables of `env` merged in lookup order (first wins).
    pub fn variables(&self, env: Option<&str>) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let mut layer = |m: Option<&BTreeMap<String, String>>| {
            for (k, v) in m.into_iter().flatten() {
                out.entry(k.clone()).or_insert_with(|| v.clone());
            }
        };
        if let Some(env) = env {
            layer(self.private.get(env));
            layer(self.public.get(env));
        }
        layer(self.private.get(SHARED));
        layer(self.public.get(SHARED));
        out
    }
}

impl Environments {
    /// The values of the private file that a request in `env` can use.
    pub(crate) fn private_values(&self, env: Option<&str>) -> impl Iterator<Item = &str> {
        env.and_then(|env| self.private.get(env))
            .into_iter()
            .chain(self.private.get(SHARED))
            .flat_map(|variables| variables.values().map(String::as_str))
    }
}

/// Whether `name` is a variable that is computed for each request.
pub fn is_dynamic(name: &str) -> bool {
    dynamic(name).is_some()
}

fn dynamic(name: &str) -> Option<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    match name {
        "$uuid" | "$random.uuid" => Some(uuid::Uuid::new_v4().to_string()),
        "$timestamp" => Some(now.as_secs().to_string()),
        "$isoTimestamp" => Some(iso8601(now.as_secs())),
        "$randomInt" | "$random.integer" | "$random.integer()" => Some(random_in(0, 1000)),
        _ => random_integer_in(name),
    }
}

/// `$random.integer(from, to)` with integer bounds and `from < to`; `None` for any other form.
fn random_integer_in(name: &str) -> Option<String> {
    let args = name.strip_prefix("$random.integer(")?.strip_suffix(')')?;
    let (from, to) = args.split_once(',')?;
    let (from, to) = (
        from.trim().parse::<i64>().ok()?,
        to.trim().parse::<i64>().ok()?,
    );
    (from < to).then(|| random_in(from, to))
}

/// A random integer in `[from, to)`. Needs `from < to`.
fn random_in(from: i64, to: i64) -> String {
    // The low 64 bits of a v4 UUID start with two fixed variant bits: take the 62 random bits
    // below them from two UUIDs, so a span up to 2^64 is covered evenly.
    const LOW_62: u128 = (1 << 62) - 1;
    let bits =
        (uuid::Uuid::new_v4().as_u128() & LOW_62) << 62 | uuid::Uuid::new_v4().as_u128() & LOW_62;
    let span = (i128::from(to) - i128::from(from)) as u128;
    (i128::from(from) + (bits % span) as i128).to_string()
}

/// `secs` since the epoch as `YYYY-MM-DDTHH:MM:SSZ` (UTC).
fn iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Resolves `{{name}}` references. File variables may reference other
/// variables; unresolved names are collected in `missing` and left as written.
pub struct Resolver<'a> {
    /// `(@name=value)` from `run`, closest to the user first. Above every other layer.
    /// Empty for an ordinary request.
    pub overrides: &'a [(String, String)],
    pub file_vars: &'a [(String, String)],
    pub env: Rc<HashMap<String, String>>,
    /// An environment is selected: its values override file variables.
    pub env_first: bool,
    pub(crate) budget: Rc<crate::budget::Budget>,
}

impl Resolver<'_> {
    fn push(&self, out: &mut String, part: &str) {
        if self.budget.charge(part.len()) {
            out.push_str(part);
        }
    }

    fn lookup(&self, name: &str, allow_overrides: bool) -> Option<(&str, bool)> {
        let matches = |(key, _): &&(String, String)| key == name;
        if allow_overrides
            && let Some((_, value)) = self
                .overrides
                .iter()
                .take_while(|_| self.budget.active())
                .find(matches)
        {
            return Some((value, false));
        }
        let file = || {
            self.file_vars
                .iter()
                .rev()
                .take_while(|_| self.budget.active())
                .find(matches)
                .map(|(_, v)| v)
        };
        let env = || self.env.get(name);
        let value = if self.env_first {
            env().or_else(file)
        } else {
            file().or_else(env)
        }?;
        Some((value, allow_overrides))
    }

    // Append directly into one output, even across recursive references. Charge
    // each lookup too: a tree of empty values can do exponential work.
    fn substitute_inner(
        &self,
        mut rest: &str,
        depth: u32,
        missing: &mut BTreeSet<String>,
        allow_overrides: bool,
        out: &mut String,
    ) {
        while self.budget.active() {
            let Some((prefix, after)) = rest.split_once("{{") else {
                break;
            };
            let Some((key, tail)) = after.split_once("}}") else {
                break;
            };
            self.push(out, prefix);
            if !self.budget.charge(size_of::<String>() + key.len()) {
                return;
            }
            let name = key.trim();
            if let Some((value, allow)) = self.lookup(name, allow_overrides) {
                if depth < 8 {
                    self.substitute_inner(value, depth + 1, missing, allow, out);
                } else {
                    self.push(out, value);
                }
            } else if let Some(value) = dynamic(name) {
                self.push(out, &value);
            } else {
                missing.insert(name.to_owned());
                self.push(out, &rest[prefix.len()..rest.len() - tail.len()]);
            }
            rest = tail;
        }
        self.push(out, rest);
    }

    pub fn substitute(&self, text: &str, missing: &mut BTreeSet<String>) -> String {
        let mut out = String::new();
        self.substitute_inner(text, 0, missing, true, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_exact_numeric_environment_tokens() {
        for token in [
            "0",
            "-0",
            "0.0",
            "-0.000",
            "1",
            "-1",
            "9007199254740991",
            "9007199254740992",
            "9007199254740993",
            "9223372036854775807",
            "-9223372036854775808",
            "18446744073709551615",
            "18446744073709551616",
            "123456789012345678901234567890",
            "-123456789012345678901234567890",
            "1.0000000000000000002",
            "-1.0000000000000000002",
            "0.12345678901234567890123456789",
            "-0.0000000000000000000000000001",
            "1e-400",
            "-1e-400",
            "1e400",
            "-1e400",
            "1.2300e+20",
            "1.2300E+020",
        ] {
            let json = format!(r#"{{"dev":{{"value":{token}}}}}"#);
            let envs = Environments::from_json(&json, "").unwrap();
            let vars = envs.variables(Some("dev"));
            assert_eq!(vars["value"], token);
            let resolver = Resolver {
                overrides: &[],
                file_vars: &[],
                env: Rc::new(vars),
                env_first: true,
                budget: Default::default(),
            };
            let mut missing = BTreeSet::new();
            assert_eq!(
                resolver.substitute("{\"value\":{{value}}}", &mut missing),
                format!(r#"{{"value":{token}}}"#)
            );
            assert!(missing.is_empty());
        }
    }

    #[test]
    fn rejects_malformed_numeric_environment_tokens() {
        for token in [
            "01", "+1", "1.", ".1", "NaN", "Infinity", "--1", "1e", "1e+", "1e--2", "0xFF",
        ] {
            let json = format!(r#"{{"dev":{{"value":{token}}}}}"#);
            assert!(
                Environments::from_json(&json, "").is_err(),
                "accepted {token}"
            );
        }
        assert!(Environments::from_json(r#"{"dev":{"ssl":{"invalid":01}}}"#, "").is_err());
    }

    #[test]
    fn reads_numeric_tokens_with_whitespace_and_escaped_names() {
        let envs = Environments::from_json(
            "\u{feff} \n { \"de\\u0076\": \n {\"va\\u006cue\": \t 1.2300E+020, \"value\": 1.0000000000000000002 }} \n",
            "",
        )
        .unwrap();
        assert_eq!(envs.names(), vec!["dev"]);
        assert_eq!(
            envs.variables(Some("dev"))["value"],
            "1.0000000000000000002"
        );
    }

    #[test]
    fn exact_environment_parsing_keeps_types_and_precedence() {
        let envs = Environments::from_json(
            r#"{"$shared":{"shared":1.0000000000000000002},"dev":{"v":1,"v":9007199254740993,"enabled":true,"disabled":false,"s":"a\n\"b","null":null,"ssl":{},"arr":[]},"other":42}"#,
            r#"{"dev":{"v":9223372036854775807}}"#,
        ).unwrap();
        let vars = envs.variables(Some("dev"));
        assert_eq!(vars["v"], "9223372036854775807");
        assert_eq!(vars["shared"], "1.0000000000000000002");
        assert_eq!(vars["enabled"], "true");
        assert_eq!(vars["disabled"], "false");
        assert_eq!(vars["s"], "a\n\"b");
        assert!(!vars.contains_key("null"));
        assert!(!vars.contains_key("ssl"));
        assert!(!vars.contains_key("arr"));
        assert_eq!(
            Environments::from_json("[]", "").unwrap().names(),
            Vec::<String>::new()
        );
        assert!(Environments::from_json(r#"{"dev":{"v":01}}"#, "").is_err());
    }

    #[test]
    fn finds_variable_keys_in_every_environment_private_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("api")).unwrap();
        std::fs::write(
            root.join(PUBLIC_FILE),
            "{\n  \"$shared\": { \"host\": \"shared\" },\n  \"dev\": {\n    \"name\": \"host\",\n    \"host\": \"localhost\",\n    \"ssl\": { \"host\": \"nested\" }\n  },\n  \"prod\": { \"hostname\": \"x\", \"host\": \"example.com\" }\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("api").join(PRIVATE_FILE),
            "{ \"dev\": { \"😀\": 1, \"host\": \"secret\" } }",
        )
        .unwrap();
        let file = root.join("api").join("requests.http");
        let found = variable_definitions(&file, Some(root), "host", None);
        let at: Vec<_> = found
            .iter()
            .map(|l| {
                (
                    l.path.file_name().unwrap().to_string_lossy().into_owned(),
                    l.line,
                    l.columns.start,
                    l.columns.end,
                )
            })
            .collect();
        assert_eq!(
            at,
            vec![
                (PRIVATE_FILE.to_owned(), 0, 20, 26),
                (PUBLIC_FILE.to_owned(), 1, 15, 21),
                (PUBLIC_FILE.to_owned(), 4, 4, 10),
                (PUBLIC_FILE.to_owned(), 7, 29, 35),
            ],
            "values and nested objects are not definitions"
        );
        assert!(variable_definitions(&file, Some(root), "missing", None).is_empty());
    }

    #[test]
    fn finds_the_variable_key_the_selected_environment_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let private = r#"{
            "$shared": { "host": 1, "key": 1 },
            "stage": { "token": 1 },
            "dev": { "token": 1, "ssl": { "x": 1 }, "empty": null }
        }"#;
        let public = r#"{
            "$shared": { "key": 1, "name": 1 },
            "dev": { "host": 1, "token": 1, "ssl": "x", "empty": true },
            "stage": { "token": 1 },
            "prod": { "host": 1, "only": 1 },
            "\u6d4b\u8bd5": {
                "na\u006de": 1
            },
            "twice": {
                "host": 1,
                "host": 2
            }
        }"#;
        std::fs::write(root.join(PRIVATE_FILE), private).unwrap();
        std::fs::write(root.join(PUBLIC_FILE), public).unwrap();
        let file = root.join("requests.http");
        let at = |name: &str, env: &str| {
            let found = variable_definitions(&file, Some(root), name, Some(env));
            found
                .iter()
                .map(|l| {
                    (
                        l.path.file_name().unwrap().to_string_lossy().into_owned(),
                        l.line,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(at("host", "prod"), [(PUBLIC_FILE.to_owned(), 4)]);
        assert_eq!(
            at("host", "dev"),
            [(PUBLIC_FILE.to_owned(), 2)],
            "the environment comes before private $shared"
        );
        assert_eq!(at("host", "stage"), [(PRIVATE_FILE.to_owned(), 1)]);
        assert_eq!(
            at("token", "dev"),
            [(PRIVATE_FILE.to_owned(), 3)],
            "private comes before public"
        );
        assert_eq!(at("key", "prod"), [(PRIVATE_FILE.to_owned(), 1)]);
        assert_eq!(at("only", "dev"), []);
        assert_eq!(
            at("ssl", "dev"),
            [(PUBLIC_FILE.to_owned(), 2)],
            "an object is not a variable"
        );
        assert_eq!(
            at("empty", "dev"),
            [(PUBLIC_FILE.to_owned(), 2)],
            "null is not a variable"
        );
        assert_eq!(
            at("name", "测试"),
            [(PUBLIC_FILE.to_owned(), 6)],
            "keys may be escaped"
        );
        assert_eq!(
            at("host", "twice"),
            [(PUBLIC_FILE.to_owned(), 10)],
            "the last duplicate wins"
        );

        // Half-typed files.
        std::fs::write(
            root.join(PUBLIC_FILE),
            r#"{ "prod": { "host": 1 }, "dev": { "测"#,
        )
        .unwrap();
        assert_eq!(at("host", "prod"), [(PUBLIC_FILE.to_owned(), 0)]);
    }

    #[test]
    fn merges_private_public_and_shared() {
        let envs = Environments::from_json(
            r#"{"$shared":{"v":"1","host":"shared"},"dev":{"host":"localhost","port":8080,"ssl":{"x":1}},"prod":{}}"#,
            r#"{"dev":{"token":"secret"},"$shared":{"v":"2"}}"#,
        )
        .unwrap();
        assert_eq!(envs.names(), vec!["dev", "prod"]);
        let vars = envs.variables(Some("dev"));
        assert_eq!(vars["host"], "localhost");
        assert_eq!(vars["port"], "8080");
        assert_eq!(vars["token"], "secret");
        assert_eq!(vars["v"], "2");
        assert!(!vars.contains_key("ssl"));
        assert_eq!(envs.variables(None)["host"], "shared");
    }

    #[test]
    fn substitutes_file_env_and_dynamic_variables() {
        let file_vars = vec![
            ("host".to_owned(), "localhost".to_owned()),
            ("base".to_owned(), "https://{{host}}".to_owned()),
        ];
        let env = HashMap::from([("host".to_owned(), "example.com".to_owned())]);
        let r = Resolver {
            overrides: &[],
            file_vars: &file_vars,
            env: Rc::new(env.clone()),
            env_first: true,
            budget: Default::default(),
        };
        let mut missing = BTreeSet::new();
        // The environment's `host` overrides the file's, also inside a file variable.
        assert_eq!(
            r.substitute("{{ base }}/a?x={{nope}}", &mut missing),
            "https://example.com/a?x={{nope}}"
        );
        let file_first = Resolver {
            overrides: &[],
            file_vars: &file_vars,
            env: Rc::new(env),
            env_first: false,
            budget: Default::default(),
        };
        assert_eq!(
            file_first.substitute("{{base}}", &mut BTreeSet::new()),
            "https://localhost"
        );
        assert_eq!(missing.into_iter().collect::<Vec<_>>(), vec!["nope"]);
        let mut missing = BTreeSet::new();
        let id = r.substitute("{{$uuid}}", &mut missing);
        assert_eq!(id.len(), 36);
        assert!(missing.is_empty());
        assert_eq!(
            r.substitute("{{unterminated", &mut missing),
            "{{unterminated"
        );
    }

    #[test]
    fn self_reference_terminates() {
        let file_vars = vec![("a".to_owned(), "{{a}}".to_owned())];
        let r = Resolver {
            overrides: &[],
            file_vars: &file_vars,
            env: Rc::new(HashMap::new()),
            env_first: true,
            budget: Default::default(),
        };
        let mut missing = BTreeSet::new();
        assert_eq!(r.substitute("{{a}}", &mut missing), "{{a}}");
    }

    #[test]
    fn random_integer_with_bounds_stays_in_the_half_open_range() {
        for _ in 0..200 {
            let v: i64 = dynamic("$random.integer(100, 105)")
                .unwrap()
                .parse()
                .unwrap();
            assert!((100..105).contains(&v), "{v}");
            let v: i64 = dynamic("$random.integer( -3 ,-1 )")
                .unwrap()
                .parse()
                .unwrap();
            assert!((-3..-1).contains(&v), "{v}");
        }
        assert_eq!(dynamic("$random.integer(7, 8)").as_deref(), Some("7"));
        let wide = format!("$random.integer({}, {})", i64::MIN, i64::MAX);
        assert!(dynamic(&wide).unwrap().parse::<i64>().is_ok());
        // A power-of-two span reaches both halves (UUID variant bits are fixed).
        let half = format!("$random.integer({}, {})", -(1_i64 << 62), 1_i64 << 62);
        let signs: BTreeSet<bool> = (0..64)
            .map(|_| dynamic(&half).unwrap().starts_with('-'))
            .collect();
        assert_eq!(signs.len(), 2);
        for _ in 0..200 {
            let v: i64 = dynamic("$randomInt").unwrap().parse().unwrap();
            assert!((0..1000).contains(&v), "{v}");
        }
        for bad in [
            "$random.integer(5, 5)",
            "$random.integer(9, 1)",
            "$random.integer(1)",
            "$random.integer(1, 2, 3)",
            "$random.integer(a, 10)",
            "$random.integer(1.5, 10)",
            "$random.integer(1, 10",
            "$random.integer(, 10)",
            "$random.integer(1, 99999999999999999999)",
        ] {
            assert_eq!(dynamic(bad), None, "{bad}");
        }
    }

    #[test]
    fn random_integer_with_bounds_is_substituted_and_bad_bounds_are_reported_missing() {
        let r = Resolver {
            overrides: &[],
            file_vars: &[],
            env: Rc::new(HashMap::new()),
            env_first: true,
            budget: Default::default(),
        };
        let mut missing = BTreeSet::new();
        let page: i64 = r
            .substitute("{{ $random.integer(1, 3) }}", &mut missing)
            .parse()
            .unwrap();
        assert!((1..3).contains(&page), "{page}");
        assert!(missing.is_empty());
        assert_eq!(
            r.substitute("n={{$random.integer(3, 1)}}", &mut missing),
            "n={{$random.integer(3, 1)}}"
        );
        assert_eq!(
            missing.into_iter().collect::<Vec<_>>(),
            vec!["$random.integer(3, 1)"]
        );
    }

    #[test]
    fn iso_timestamps() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn rejects_oversized_environment_files() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.http");
        std::fs::File::create(tmp.path().join(PUBLIC_FILE))
            .unwrap()
            .set_len(MAX_ENVIRONMENT_FILE_BYTES + 1)
            .unwrap();
        let error = Environments::load(Some(&file), Some(tmp.path())).unwrap_err();
        assert!(error.message.contains("too large"), "{}", error.message);
    }

    #[test]
    fn finds_env_files_in_ancestors_up_to_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("api/v1")).unwrap();
        std::fs::write(root.join(PUBLIC_FILE), r#"{"dev":{"host":"root"}}"#).unwrap();
        std::fs::write(
            root.join("api").join(PRIVATE_FILE),
            r#"{"dev":{"token":"t"}}"#,
        )
        .unwrap();
        let envs = Environments::load(Some(&root.join("api/v1/a.http")), Some(root)).unwrap();
        let vars = envs.variables(Some("dev"));
        assert_eq!(vars["host"], "root");
        assert_eq!(vars["token"], "t");
        // A scratch file outside the project still sees the project's environments.
        let other = tempfile::tempdir().unwrap();
        let envs = Environments::load(Some(&other.path().join("s.http")), Some(root)).unwrap();
        assert_eq!(envs.names(), vec!["dev"]);
    }

    #[test]
    fn reads_env_files_in_the_encodings_windows_editors_save() {
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                "{\"dev\":{\"name\":\"测试环境\"}}"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        // Notepad's "ANSI" on a Chinese system: GBK.
        let gbk: Vec<u8> = [
            &b"{\"dev\":{\"name\":\""[..],
            &[0xB2, 0xE2, 0xCA, 0xD4, 0xBB, 0xB7, 0xBE, 0xB3],
            b"\"}}",
        ]
        .concat();
        for bytes in [
            "\u{feff}{\"dev\":{\"name\":\"测试环境\"}}"
                .as_bytes()
                .to_vec(),
            utf16,
            gbk,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::write(tmp.path().join(PUBLIC_FILE), &bytes).unwrap();
            let envs =
                Environments::load(Some(&tmp.path().join("a.http")), Some(tmp.path())).unwrap();
            assert_eq!(envs.names(), vec!["dev"]);
            assert_eq!(envs.variables(Some("dev"))["name"], "测试环境");
        }
    }

    #[test]
    fn an_environment_file_is_found_up_the_tree_or_created_next_to_the_request() {
        let tmp = tempfile::tempdir().unwrap();
        let api = tmp.path().join("api");
        std::fs::create_dir_all(&api).unwrap();
        let request = api.join("a.http");
        std::fs::write(tmp.path().join(PUBLIC_FILE), "{}").unwrap();
        assert_eq!(
            environment_file(&request, Some(tmp.path()), false).unwrap(),
            tmp.path().join(PUBLIC_FILE)
        );
        let private = environment_file(&request, Some(tmp.path()), true).unwrap();
        assert_eq!(private, api.join(PRIVATE_FILE));
        let envs = Environments::load(Some(&request), Some(tmp.path())).unwrap();
        assert_eq!(
            envs.names(),
            vec!["dev"],
            "the new file is a valid environment file"
        );
    }

    #[test]
    fn override_wins_over_private_and_public_env_shared_and_file_variables() {
        let envs = Environments::from_json(
            r#"{"$shared":{"host":"public-shared","only_public_shared":"ps"},"dev":{"host":"public","only_public":"public"}}"#,
            r#"{"$shared":{"host":"private-shared","only_private_shared":"prs"},"dev":{"host":"private","only_private":"private"}}"#,
        )
        .unwrap();
        let overrides = [
            ("host".to_owned(), "override".to_owned()),
            ("only_override".to_owned(), "override".to_owned()),
        ];
        let file_vars = vec![
            ("host".to_owned(), "file".to_owned()),
            ("only_file".to_owned(), "file".to_owned()),
        ];
        let resolver = Resolver {
            overrides: &overrides,
            file_vars: &file_vars,
            env: Rc::new(envs.variables(Some("dev"))),
            env_first: true,
            budget: Default::default(),
        };
        let mut missing = BTreeSet::new();
        assert_eq!(resolver.substitute("{{host}}", &mut missing), "override");
        assert_eq!(
            resolver.substitute("{{only_override}}", &mut missing),
            "override"
        );
        assert_eq!(
            resolver.substitute("{{only_private}}", &mut missing),
            "private"
        );
        assert_eq!(
            resolver.substitute("{{only_public}}", &mut missing),
            "public"
        );
        assert_eq!(
            resolver.substitute("{{only_private_shared}}", &mut missing),
            "prs"
        );
        assert_eq!(
            resolver.substitute("{{only_public_shared}}", &mut missing),
            "ps"
        );
        assert_eq!(resolver.substitute("{{only_file}}", &mut missing), "file");
        assert!(missing.is_empty());
    }

    #[test]
    fn var_inside_override_value_is_substituted() {
        let overrides = [
            ("host".to_owned(), "{{base}}".to_owned()),
            ("base".to_owned(), "from-override".to_owned()),
        ];
        let env = HashMap::from([("base".to_owned(), "from-env".to_owned())]);
        let resolver = Resolver {
            overrides: &overrides,
            file_vars: &[],
            env: Rc::new(env),
            env_first: true,
            budget: Default::default(),
        };
        assert_eq!(
            resolver.substitute("{{host}}", &mut BTreeSet::new()),
            "from-env"
        );
    }

    #[test]
    fn environment_resolves_from_env_file_while_bodies_resolve_from_file() {
        let tmp = tempfile::tempdir().unwrap();
        let caller = tmp.path().join("orders.http");
        std::fs::write(&caller, "GET https://example.test/\n").unwrap();
        std::fs::write(
            tmp.path().join(PUBLIC_FILE),
            r#"{"dev":{"host":"from-caller"}}"#,
        )
        .unwrap();
        let nested = tmp.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join(PUBLIC_FILE), r#"{"dev":{"host":"from-leaf"}}"#).unwrap();
        std::fs::write(nested.join("body.txt"), "BODY").unwrap();
        let leaf = nested.join("leaf.http");
        let text = "GET https://{{host}}/x\n\n< ./body.txt\n";
        std::fs::write(&leaf, text).unwrap();
        let prepared = crate::prepare(
            &crate::RunInput {
                text,
                index: 0,
                file: Some(&leaf),
                root: Some(tmp.path()),
                env: Some("dev"),
                overrides: &[],
                env_file: Some(&caller),
            },
            &crate::CancellationToken::new(),
        )
        .unwrap();
        assert!(prepared.url.contains("from-caller"), "{}", prepared.url);
        assert!(!prepared.url.contains("from-leaf"), "{}", prepared.url);
        assert_eq!(prepared.body.unwrap().display(), "BODY");
    }
}
