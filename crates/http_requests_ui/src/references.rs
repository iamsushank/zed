//! What the text of a request file at a position means: a header to complete, a variable or a
//! file to go to.

use crate::syntax;
use http_requests::{env, parse::METHODS};
use std::ops::Range;

const HEADERS: &[&str] = &[
    "Accept",
    "Accept-Charset",
    "Accept-Encoding",
    "Accept-Language",
    "Access-Control-Request-Headers",
    "Access-Control-Request-Method",
    "Authorization",
    "Cache-Control",
    "Connection",
    "Content-Disposition",
    "Content-Encoding",
    "Content-Language",
    "Content-Length",
    "Content-Type",
    "Cookie",
    "Date",
    "Expect",
    "Forwarded",
    "From",
    "Host",
    "If-Match",
    "If-Modified-Since",
    "If-None-Match",
    "If-Range",
    "If-Unmodified-Since",
    "Max-Forwards",
    "Origin",
    "Pragma",
    "Proxy-Authorization",
    "Range",
    "Referer",
    "TE",
    "Upgrade",
    "User-Agent",
    "Via",
    "X-Correlation-ID",
    "X-CSRF-Token",
    "X-Forwarded-For",
    "X-Forwarded-Host",
    "X-Forwarded-Proto",
    "X-Request-ID",
    "X-Requested-With",
];

const MEDIA_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/x-www-form-urlencoded",
    "multipart/form-data",
    "text/plain",
    "text/html",
    "text/xml",
    "text/csv",
    "application/octet-stream",
    "application/graphql",
    "application/x-ndjson",
    "application/problem+json",
    "*/*",
];

/// What can be typed at a position in the headers of a request.
#[derive(Debug, PartialEq, Eq)]
pub struct HeaderCompletion {
    /// How many bytes before the position are replaced.
    pub prefix_length: usize,
    pub items: &'static [&'static str],
    /// The items are names, to be followed by a colon.
    pub is_name: bool,
}

fn header_values(name: &str) -> &'static [&'static str] {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "content-type" => MEDIA_TYPES,
        "accept-encoding" => &["gzip, deflate, zstd", "gzip", "deflate", "zstd", "identity"],
        "content-encoding" => &["gzip", "deflate", "br"],
        "accept-charset" => &["utf-8", "iso-8859-1"],
        "accept-language" => &["en-US", "en", "zh-CN", "zh"],
        "authorization" | "proxy-authorization" => &["Bearer ", "Basic "],
        "cache-control" => &["no-cache", "no-store", "max-age=0", "must-revalidate"],
        "pragma" => &["no-cache"],
        "connection" => &["keep-alive", "close", "Upgrade"],
        "upgrade" => &["websocket", "h2c"],
        "expect" => &["100-continue"],
        "x-requested-with" => &["XMLHttpRequest"],
        "content-disposition" => &["attachment", "inline", "form-data; name=\"\""],
        "access-control-request-method" => METHODS,
        _ => &[],
    }
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with('#') || line.starts_with("//")
}

fn is_request_line(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("http://")
        || line.starts_with("https://")
        || line.starts_with("{{")
        || line
            .split_once(char::is_whitespace)
            .is_some_and(|(method, target)| {
                METHODS.contains(&method) && !target.trim_start().is_empty()
            })
}

/// `before` is the text up to the position, from the last `###` line at least.
pub fn header_completion(before: &str) -> Option<HeaderCompletion> {
    let (above, line) = before.rsplit_once('\n')?;
    if is_comment(line) {
        return None;
    }
    let mut has_request = false;
    for line in above.lines() {
        if line.trim_start().starts_with("###") {
            has_request = false;
        } else if is_comment(line) {
            continue;
        } else if !has_request {
            has_request = is_request_line(line);
        } else if line.trim().is_empty() {
            // The body follows.
            return None;
        }
    }
    if !has_request {
        return None;
    }
    match line.split_once(':') {
        None => line
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
            .then_some(HeaderCompletion {
                prefix_length: line.len(),
                items: HEADERS,
                is_name: true,
            }),
        Some((name, value)) => {
            let items = header_values(name.trim());
            (!items.is_empty()).then_some(HeaderCompletion {
                prefix_length: value.trim_start().len(),
                items,
                is_name: false,
            })
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reference<'a> {
    Variable(&'a str),
    /// A path as written, relative to the request file.
    File(&'a str),
}

/// What `line` names at byte `column`, and where in the line.
pub fn reference_at(line: &str, column: usize) -> Option<(Range<usize>, Reference<'_>)> {
    let mut at = 0;
    while let Some(rest) = line.get(at..)
        && let Some(open) = rest.find("{{")
        && let Some(length) = rest.get(open..)?.find("}}")
    {
        let start = at + open;
        let end = start + length + 2;
        if let Some((range, name)) = syntax::variable_name(line.get(start..end)?)
            && (start + range.start..start + range.end).contains(&column)
        {
            return (!env::is_dynamic(name)).then_some((
                start + range.start..start + range.end,
                Reference::Variable(name),
            ));
        }
        at = end;
    }

    let trimmed = line.trim_start();
    let (marker, written) = trimmed.split_once(char::is_whitespace)?;
    let written = written.trim();
    let path = match marker {
        "<" | ">" | ">>" | ">>!" | "<>" if !written.starts_with("{%") => written,
        "import" if written.ends_with(".http") || written.ends_with(".rest") => written,
        "run" if !written.starts_with('#') => run_target(written),
        _ => return None,
    };
    if path.is_empty() || path.contains("{{") {
        return None;
    }
    let start =
        line.len() - trimmed.len() + marker.len() + trimmed.get(marker.len()..)?.find(path)?;
    let range = start..start + path.len();
    (range.start <= column && column <= range.end).then_some((range, Reference::File(path)))
}

/// The file of a `run` line without its `(@name=value, …)`.
fn run_target(written: &str) -> &str {
    let Some((target, overrides)) = written.rsplit_once("(@") else {
        return written;
    };
    let are_overrides = overrides.strip_suffix(')').is_some_and(|overrides| {
        overrides.split(',').enumerate().all(|(index, part)| {
            let part = part.trim();
            let part = if index == 0 {
                Some(part)
            } else {
                part.strip_prefix('@')
            };
            part.and_then(|part| part.split_once('='))
                .is_some_and(|(name, _)| !name.trim().is_empty())
        })
    });
    if are_overrides {
        target.trim_end()
    } else {
        written
    }
}

/// The names of the variables that a script sets, where they are written as plain strings.
pub fn script_variables(source: &str) -> impl Iterator<Item = &str> {
    ["request.variables.set(", "client.global.set("]
        .into_iter()
        .flat_map(move |call| source.split(call).skip(1))
        .filter_map(|rest| {
            let rest = rest.trim_start();
            let quote = rest
                .chars()
                .next()
                .filter(|quote| matches!(quote, '"' | '\'' | '`'))?;
            let (name, _) = rest.get(1..)?.split_once(quote)?;
            (!name.contains(['\\', '\n', '$'])).then_some(name)
        })
}

/// The `@name = value` lines that define `name`: the row and the columns of the name.
pub fn file_variable_definitions(text: &str, name: &str) -> Vec<(u32, Range<u32>)> {
    text.lines()
        .enumerate()
        .filter_map(|(row, line)| {
            let trimmed = line.trim_start();
            let (found, _) = trimmed.strip_prefix('@')?.split_once('=')?;
            if found.trim() != name {
                return None;
            }
            let start = (line.len() - trimmed.len() + 1) as u32;
            Some((row as u32, start..start + name.len() as u32))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variables_of_a_script() {
        let source = "request.variables.set('sig', x);\nclient.global.set( \"token\", 1);\nclient.global.set(name, 1);\nclient.global.set(`a${b}`, 1);\nclient.global.set('open";
        assert_eq!(
            script_variables(source).collect::<Vec<_>>(),
            ["sig", "token"]
        );
    }

    fn complete(before: &str) -> Option<(usize, bool)> {
        header_completion(before).map(|found| (found.prefix_length, found.is_name))
    }

    #[test]
    fn headers_are_completed_below_a_request_line() {
        for (before, expected) in [
            ("POST http://localhost:8080/users\nCon", Some((3, true))),
            (
                "### Create\n# @name create\nPOST {{host}}/users\nAccept: */*\n",
                Some((0, true)),
            ),
            ("http://localhost/a\nX-Re", Some((4, true))),
            ("POST http://x/a\nContent-Type: app", Some((3, false))),
            ("GET http://x/a\nAuthorization:", Some((0, false))),
            ("GET http://x/a\nX-Unknown: a", None),
            ("POS", None),
            (
                "POST http://x/a\nContent-Type: application/json\n\n{\"a",
                None,
            ),
            ("POST http://x/a\n# Acc", None),
            ("@host = http://x\nAcc", None),
            ("POST http://x/a\n\n###\nAcc", None),
        ] {
            assert_eq!(complete(before), expected, "{before}");
        }
    }

    #[test]
    fn references_of_a_line() {
        let line = "GET https://{{ host }}/{{$uuid}}/{{id}}";
        assert_eq!(
            reference_at(line, 16),
            Some((15..19, Reference::Variable("host")))
        );
        assert_eq!(reference_at(line, 5), None);
        assert_eq!(reference_at(line, 27), None, "a dynamic variable");
        assert_eq!(
            reference_at(line, 36),
            Some((35..37, Reference::Variable("id")))
        );
        for (line, path) in [
            ("< ./body.json", Some("./body.json")),
            ("  > handler.js", Some("handler.js")),
            ("<> 2026-11-10.json", Some("2026-11-10.json")),
            ("import ./auth.http", Some("./auth.http")),
            ("import { sign } from \"sign\"", None),
            ("run ./my auth.http (@a=1, @b=2)", Some("./my auth.http")),
            ("run ./a (@b", Some("./a (@b")),
            ("run #login", None),
            ("> {% client.log(1) %}", None),
            ("< ./{{name}}.json", None),
            ("X: < a", None),
        ] {
            let column = path.map_or(line.len() - 1, |path| line.find(path).unwrap() + 1);
            let found = reference_at(line, column).map(|(range, _)| &line[range]);
            assert_eq!(found, path, "{line}");
        }
    }

    #[test]
    fn definitions_in_the_file() {
        let text = "@host = a\n@hosts = b\n  @host=c\nGET {{host}}";
        assert_eq!(
            file_variable_definitions(text, "host"),
            [(0, 1..5), (2, 3..7)]
        );
    }
}
