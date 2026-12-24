//! Indents JSON, XML and HTML without changing values.

use crate::syntax::json_string_length;
use http_requests::parse;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Json,
    Xml,
    Html,
    Text,
}

impl BodyKind {
    /// The name of the language that highlights it.
    pub fn language(self) -> Option<&'static str> {
        match self {
            BodyKind::Json => Some("JSON"),
            BodyKind::Xml => Some("XML"),
            BodyKind::Html => Some("HTML"),
            BodyKind::Text => None,
        }
    }
}

fn starts_with_ignoring_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

pub fn kind_of_content_type(content_type: &str) -> Option<BodyKind> {
    let content_type = content_type.to_ascii_lowercase();
    [
        ("json", BodyKind::Json),
        ("html", BodyKind::Html),
        ("xml", BodyKind::Xml),
    ]
    .into_iter()
    .find(|(name, _)| content_type.contains(name))
    .map(|(_, kind)| kind)
}

pub fn body_kind(content_type: Option<&str>, body: &str) -> BodyKind {
    if let Some(kind) = content_type.and_then(kind_of_content_type) {
        return kind;
    }
    let start = body.trim_start();
    if start.starts_with(['{', '[']) {
        return match serde_json::from_str::<serde::de::IgnoredAny>(body) {
            Ok(_) => BodyKind::Json,
            Err(_) => BodyKind::Text,
        };
    }
    if starts_with_ignoring_case(start, "<!doctype html")
        || starts_with_ignoring_case(start, "<html>")
        || starts_with_ignoring_case(start, "<html ")
    {
        return BodyKind::Html;
    }
    let is_element = start
        .strip_prefix('<')
        .filter(|rest| rest.starts_with(|character: char| character.is_ascii_alphabetic()))
        .and_then(|rest| {
            rest.trim_start_matches(|character: char| {
                character.is_alphanumeric() || matches!(character, '_' | ':' | '.' | '-')
            })
            .chars()
            .next()
        })
        .is_some_and(|next| next.is_whitespace() || matches!(next, '>' | '/'));
    if start.starts_with("<?xml") || is_element {
        return BodyKind::Xml;
    }
    BodyKind::Text
}

/// `body` indented, or as it is when it is not valid.
pub fn pretty_body(kind: BodyKind, body: &str) -> String {
    match kind {
        BodyKind::Json => format_json(body, "  ").unwrap_or_else(|| body.to_owned()),
        BodyKind::Xml => format_markup(body, false),
        BodyKind::Html => format_markup(body, true),
        BodyKind::Text => body.to_owned(),
    }
}

/// Deeper levels are not indented further: a server could ask for any amount of indentation.
const MAX_INDENT: usize = 50;

/// How long indented text may get. Beyond it the text is left as it is.
fn max_formatted_length(text: &str) -> usize {
    text.len().saturating_mul(8).saturating_add(16 << 20)
}

/// `text` as indented JSON, or `None` when it is not one JSON value. Numbers and `{{variables}}`
/// stay as written.
pub fn format_json(text: &str, indent: &str) -> Option<String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Expected {
        Value,
        /// The first item of a container, or its end.
        ItemOrEnd,
        Key,
        Colon,
        CommaOrEnd,
        End,
    }

    let mut output = String::with_capacity(text.len() + text.len() / 4);
    let max_length = max_formatted_length(text);
    let mut closers: Vec<char> = Vec::new();
    let mut expected = Expected::Value;
    let mut at = 0;
    let new_line = |output: &mut String, depth: usize| {
        output.push('\n');
        for _ in 0..depth.min(MAX_INDENT) {
            output.push_str(indent);
        }
    };
    while let Some(rest) = text.get(at..)
        && let Some(first) = rest.chars().next()
    {
        if output.len() > max_length {
            return None;
        }
        if first.is_whitespace() {
            at += first.len_utf8();
            continue;
        }
        let in_object = closers.last() == Some(&'}');
        let is_variable = rest.starts_with("{{");
        if matches!(first, '{' | '[') && !is_variable {
            match expected {
                Expected::Value => {}
                Expected::ItemOrEnd if !in_object => new_line(&mut output, closers.len()),
                _ => return None,
            }
            output.push(first);
            closers.push(if first == '{' { '}' } else { ']' });
            expected = Expected::ItemOrEnd;
            at += 1;
            continue;
        }
        match first {
            '}' | ']' => {
                if closers.pop() != Some(first) {
                    return None;
                }
                match expected {
                    Expected::ItemOrEnd => {}
                    Expected::CommaOrEnd => new_line(&mut output, closers.len()),
                    _ => return None,
                }
                output.push(first);
                expected = if closers.is_empty() {
                    Expected::End
                } else {
                    Expected::CommaOrEnd
                };
                at += 1;
            }
            ',' if expected == Expected::CommaOrEnd => {
                output.push(',');
                new_line(&mut output, closers.len());
                expected = if in_object {
                    Expected::Key
                } else {
                    Expected::Value
                };
                at += 1;
            }
            ':' if expected == Expected::Colon => {
                output.push_str(": ");
                expected = Expected::Value;
                at += 1;
            }
            _ => {
                let length = json_value_length(rest)?;
                expected = match expected {
                    Expected::ItemOrEnd => {
                        new_line(&mut output, closers.len());
                        if in_object {
                            Expected::Colon
                        } else {
                            Expected::CommaOrEnd
                        }
                    }
                    Expected::Key => Expected::Colon,
                    Expected::Value if closers.is_empty() => Expected::End,
                    Expected::Value => Expected::CommaOrEnd,
                    _ => return None,
                };
                output.push_str(rest.get(..length)?);
                at += length;
            }
        }
    }
    (expected == Expected::End).then_some(output)
}

/// The length of a string, number, literal or `{{variable}}` with the text attached to it.
fn json_value_length(text: &str) -> Option<usize> {
    if text.starts_with('"') {
        let length = json_string_length(text);
        let is_closed = length > 1 && text.get(..length)?.ends_with('"');
        // `"\"` ends with an escaped quote.
        return (is_closed && json_string_length(&format!("{}x", text.get(..length)?)) == length)
            .then_some(length);
    }
    let start = if text.starts_with("{{") {
        text.find("}}")? + 2
    } else {
        0
    };
    let rest = text.get(start..)?;
    let length = rest
        .find(|character: char| {
            character.is_whitespace()
                || matches!(character, '{' | '}' | '[' | ']' | ':' | ',' | '"')
        })
        .unwrap_or(rest.len());
    let word = rest.get(..length)?;
    let is_number = word
        .strip_prefix('-')
        .unwrap_or(word)
        .starts_with(|character: char| character.is_ascii_digit());
    (start > 0 || is_number || matches!(word, "true" | "false" | "null")).then_some(start + length)
}

const VOID_ELEMENTS: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const VERBATIM_ELEMENTS: [&str; 4] = ["script", "style", "pre", "textarea"];

fn element_name(tag: &str) -> Option<String> {
    let rest = tag.strip_prefix('<')?.trim_start();
    let length = rest
        .find(|character: char| {
            !character.is_alphanumeric() && !matches!(character, '_' | ':' | '.' | '-')
        })
        .unwrap_or(rest.len());
    rest.get(..length)
        .filter(|name| !name.is_empty())
        .map(str::to_ascii_lowercase)
}

/// The length of the tag `text` starts with. A quoted value may hold `>`; when a quote is not
/// closed, the first `>` ends the tag.
fn tag_length(text: &str) -> Option<usize> {
    let mut quote = None;
    for (at, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), _) if open == byte => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => return Some(at + 1),
            (None, _) => {}
        }
    }
    text.find('>').map(|at| at + 1)
}

fn find_ignoring_case(text: &str, needle: &str) -> Option<usize> {
    text.as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn markup_tokens(text: &str, is_html: bool) -> Vec<&str> {
    // Looking for an end that does not come again, once for each start, would take quadratic time.
    let last_end = |end: &str| text.rfind(end);
    let last_tag_end = last_end(">");
    let sections =
        [("<!--", "-->"), ("<![CDATA[", "]]>")].map(|(open, close)| (open, close, last_end(close)));
    let mut tokens = Vec::new();
    let mut at = 0;
    while let Some(rest) = text.get(at..)
        && !rest.is_empty()
    {
        let section_end = sections
            .iter()
            .find(|(open, _, last)| rest.starts_with(open) && *last >= Some(at))
            .and_then(|(_, close, _)| Some(rest.find(close)? + close.len()));
        let length = if let Some(end) = section_end {
            end
        } else if last_tag_end < Some(at) {
            rest.len()
        } else if rest.starts_with('<') {
            let tag = tag_length(rest).unwrap_or(rest.len());
            let tag_text = rest.get(..tag).unwrap_or(rest);
            let verbatim = is_html
                .then(|| element_name(tag_text))
                .flatten()
                .filter(|name| {
                    VERBATIM_ELEMENTS.contains(&name.as_str()) && !tag_text.ends_with("/>")
                });
            match verbatim {
                Some(name) => {
                    let content = rest.get(tag..).unwrap_or_default();
                    find_ignoring_case(content, &format!("</{name}"))
                        .and_then(|close| Some(tag + close + content.get(close..)?.find('>')? + 1))
                        .unwrap_or(rest.len())
                }
                None => tag,
            }
        } else {
            rest.find('<').unwrap_or(rest.len())
        };
        tokens.push(rest.get(..length).unwrap_or(rest));
        at += length;
    }
    tokens
}

fn is_tag(token: &str) -> bool {
    token.strip_prefix('<').is_some_and(|rest| {
        rest.starts_with(|character: char| {
            character.is_alphanumeric() || matches!(character, '!' | '?' | '/' | '_')
        })
    })
}

/// Whether the tag has the attribute `xml:space="preserve"`, not only a value that mentions it.
fn preserves_space(tag: &str) -> bool {
    if !tag.contains("xml:space") {
        return false;
    }
    let mut rest = tag;
    while let Some(equals) = rest.find('=') {
        let (name, value) = rest.split_at(equals);
        let name = name.trim_end();
        let value = value.get(1..).unwrap_or_default().trim_start();
        let Some(quote) = value
            .chars()
            .next()
            .filter(|quote| matches!(quote, '"' | '\''))
        else {
            rest = value;
            continue;
        };
        let value = value.get(1..).unwrap_or_default();
        let Some(end) = value.find(quote) else {
            return false;
        };
        if name
            .strip_suffix("xml:space")
            .is_some_and(|before| before.ends_with(char::is_whitespace))
        {
            return value.get(..end) == Some("preserve");
        }
        rest = value.get(end + 1..).unwrap_or_default();
    }
    false
}

/// Indents XML or HTML by the nesting of its tags. An element with only text stays on one line;
/// comments, `xml:space="preserve"` and what HTML shows as written are kept.
pub fn format_markup(text: &str, is_html: bool) -> String {
    let tokens = markup_tokens(text, is_html);
    if tokens.is_empty() {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    let max_length = max_formatted_length(text);
    let mut is_too_long = false;
    let mut line = |depth: usize, parts: &[&str]| {
        if is_too_long || output.len() > max_length {
            is_too_long = true;
            return;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        for _ in 0..depth.min(MAX_INDENT) {
            output.push_str("  ");
        }
        for part in parts {
            output.push_str(part);
        }
    };
    let token_at = |at: usize| tokens.get(at).copied();
    let mut at = 0;
    while let Some(token) = token_at(at) {
        at += 1;
        if !is_tag(token) {
            let text = token.trim();
            if !text.is_empty() {
                line(depth, &[text]);
            }
            continue;
        }
        if token.starts_with("<!") || token.starts_with("<?") {
            line(depth, &[token]);
            continue;
        }
        if token.starts_with("</") {
            depth = depth.saturating_sub(1);
            line(depth, &[token]);
            continue;
        }
        let name = element_name(token).unwrap_or_default();
        let is_whole = token.ends_with("/>")
            || (is_html
                && (VOID_ELEMENTS.contains(&name.as_str())
                    || VERBATIM_ELEMENTS.contains(&name.as_str())));
        if is_whole {
            line(depth, &[token]);
            continue;
        }
        if !is_html && preserves_space(token) {
            let start = at - 1;
            let mut open = 1;
            while open > 0
                && let Some(child) = token_at(at)
            {
                at += 1;
                if child.starts_with("</") {
                    open -= 1;
                } else if is_tag(child)
                    && !child.starts_with("<!")
                    && !child.starts_with("<?")
                    && !child.ends_with("/>")
                {
                    open += 1;
                }
            }
            line(depth, tokens.get(start..at).unwrap_or_default());
            continue;
        }
        match (token_at(at), token_at(at + 1)) {
            (Some(content), Some(close)) if !is_tag(content) && close.starts_with("</") => {
                line(depth, &[token, content.trim(), close]);
                at += 2;
            }
            (Some(close), _) if close.starts_with("</") => {
                line(depth, &[token, close]);
                at += 1;
            }
            _ => {
                line(depth, &[token]);
                depth += 1;
            }
        }
    }
    if is_too_long {
        return text.to_owned();
    }
    output
}

/// The edits that indent the JSON bodies of a request file.
pub fn request_body_edits(text: &str, indent: &str) -> Vec<(Range<usize>, String)> {
    let Ok(blocks) = parse::requests(text) else {
        return Vec::new();
    };
    let mut line_ranges = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        line_ranges.push(offset..offset + line.trim_end_matches(['\n', '\r']).len());
        offset += line.len();
    }
    blocks
        .iter()
        .filter(|block| block.kind == "request")
        .filter_map(|block| {
            let lines = line_ranges.get(block.line as usize + 1..=block.end_line as usize)?;
            let range = json_body(text, lines)?;
            let body = text.get(range.clone())?;
            let formatted = format_json(body, indent)?;
            (formatted != body).then_some((range, formatted))
        })
        .collect()
}

/// The JSON body in the lines below a request line, up to a response handler or a reference.
fn json_body(text: &str, lines: &[Range<usize>]) -> Option<Range<usize>> {
    let line_text = |range: &Range<usize>| text.get(range.clone()).unwrap_or_default();
    let mut lines = lines.iter();
    let mut content_type = None;
    for line in lines.by_ref().map(line_text) {
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-type")
        {
            content_type = Some(value.to_ascii_lowercase());
        }
    }
    if content_type.is_some_and(|content_type| !content_type.contains("json")) {
        return None;
    }
    let mut body: Option<Range<usize>> = None;
    for range in lines {
        let line = line_text(range).trim_start();
        if ["> ", "< ", "<>", ">>"]
            .iter()
            .any(|marker| line.starts_with(marker))
        {
            break;
        }
        if !line.is_empty() {
            body = Some(body.map_or(range.start, |body| body.start)..range.end);
        }
    }
    body.filter(|range| line_text(range).trim_start().starts_with(['{', '[']))
}

pub fn format_size(bytes: f64) -> String {
    const KILOBYTE: f64 = 1024.;
    if bytes < KILOBYTE {
        format!("{bytes} B")
    } else if bytes < KILOBYTE * KILOBYTE {
        format!("{:.1} KB", bytes / KILOBYTE)
    } else {
        format!("{:.1} MB", bytes / KILOBYTE / KILOBYTE)
    }
}

pub fn format_duration(milliseconds: f64) -> String {
    if milliseconds < 1000. {
        format!("{milliseconds:.0} ms")
    } else {
        format!("{:.2} s", milliseconds / 1000.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_comes_from_the_content_type_or_the_content() {
        for (content_type, body, kind) in [
            (Some("application/json; charset=utf-8"), "x", BodyKind::Json),
            (Some("application/problem+json"), "x", BodyKind::Json),
            (Some("text/html"), "", BodyKind::Html),
            (Some("application/xml"), "", BodyKind::Xml),
            (None, " {\"a\":1}", BodyKind::Json),
            (None, "{not json", BodyKind::Text),
            (None, "<!DOCTYPE html><html></html>", BodyKind::Html),
            (None, "<?xml version='1.0'?><a/>", BodyKind::Xml),
            (None, "plain", BodyKind::Text),
            (None, "é", BodyKind::Text),
        ] {
            assert_eq!(body_kind(content_type, body), kind, "{body}");
        }
    }

    #[test]
    fn json_is_indented_and_values_are_kept() {
        assert_eq!(
            format_json(
                r#"{"id":12345678901234567890,"tags":["a","b"],"meta":{},"list":[],"ok":true}"#,
                "  "
            )
            .unwrap(),
            "{\n  \"id\": 12345678901234567890,\n  \"tags\": [\n    \"a\",\n    \"b\"\n  ],\n  \"meta\": {},\n  \"list\": [],\n  \"ok\": true\n}"
        );
        assert_eq!(
            format_json(
                r#"{"user":{{userId}},"name":"{{name}}", "n": {{base}}-1}"#,
                "  "
            )
            .unwrap(),
            "{\n  \"user\": {{userId}},\n  \"name\": \"{{name}}\",\n  \"n\": {{base}}-1\n}"
        );
        assert_eq!(
            format_json(r#"{"q":"a \"b\" {c}, [d]: e"}"#, "  ").unwrap(),
            "{\n  \"q\": \"a \\\"b\\\" {c}, [d]: e\"\n}"
        );
        assert_eq!(
            pretty_body(BodyKind::Json, "[1.0, -0, 1e-400, 1E5, [[]], {\"a\":{}}]"),
            "[\n  1.0,\n  -0,\n  1e-400,\n  1E5,\n  [\n    []\n  ],\n  {\n    \"a\": {}\n  }\n]"
        );
        assert_eq!(pretty_body(BodyKind::Json, "{oops"), "{oops");
    }

    #[test]
    fn text_that_is_not_one_json_value_is_left_alone() {
        for text in [
            "",
            r#"{"a":1"#,
            r#"{"a":1}}"#,
            r#"{"a" 1}"#,
            "{a:1}",
            r#"{"a":1} {"b":2}"#,
            "[1,]",
            "[,1]",
            "[1 2]",
            "{]",
            "[\"a\\\"]",
            "\"",
            "name=value",
        ] {
            assert_eq!(format_json(text, "  "), None, "{text}");
        }
        // Nesting is not limited by the stack.
        let deep = "[".repeat(100_000);
        assert_eq!(format_json(&deep, "  "), None);
        let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
        assert!(format_json(&deep, "  ").unwrap().len() < deep.len() * 102);
        // Short items, each on an indented line, make the text many times longer.
        let wide = format!("{}{}1", "[".repeat(60), "1,".repeat(1 << 20));
        assert_eq!(format_json(&wide, "  "), None);
        let wide = format!("{}{}", "<a>".repeat(60), "<b/>".repeat(1 << 20));
        assert_eq!(format_markup(&wide, false), wide);
    }

    #[test]
    fn markup_is_indented() {
        for (is_html, text, expected) in [
            (
                false,
                r#"<?xml version="1.0"?><a><b>1</b><c/><d><e>x</e></d><f></f></a>"#,
                "<?xml version=\"1.0\"?>\n<a>\n  <b>1</b>\n  <c/>\n  <d>\n    <e>x</e>\n  </d>\n  <f></f>\n</a>",
            ),
            (
                false,
                r#"<root><code xml:space="preserve">  007  </code><p xml:space = 'preserve'> one <b>  two  </b> three </p><end/></root>"#,
                "<root>\n  <code xml:space=\"preserve\">  007  </code>\n  <p xml:space = 'preserve'> one <b>  two  </b> three </p>\n  <end/>\n</root>",
            ),
            (
                false,
                r#"<p title="xml:space='preserve'"><b>text</b></p>"#,
                "<p title=\"xml:space='preserve'\">\n  <b>text</b>\n</p>",
            ),
            (
                false,
                r#"<x xml:space="preserve"><x>  </x><y/><!-- end --><![CDATA[ <b> ]]></x><z/>"#,
                "<x xml:space=\"preserve\"><x>  </x><y/><!-- end --><![CDATA[ <b> ]]></x>\n<z/>",
            ),
            (
                true,
                "<form><TEXTAREA name=\"code\">  007  \n<b>text</b>  </TEXTAREA><input></form>",
                "<form>\n  <TEXTAREA name=\"code\">  007  \n<b>text</b>  </TEXTAREA>\n  <input>\n</form>",
            ),
            (
                false,
                "<textarea>  007  </textarea>",
                "<textarea>007</textarea>",
            ),
            (
                true,
                "<html><head><meta charset=utf-8><script>if (a < b) { x(); }</script></head><body><p>Hi</p><br></body></html>",
                "<html>\n  <head>\n    <meta charset=utf-8>\n    <script>if (a < b) { x(); }</script>\n  </head>\n  <body>\n    <p>Hi</p>\n    <br>\n  </body>\n</html>",
            ),
            (
                false,
                "<rules><rule when=\"a > b\"/><rule when='c > d'>x</rule></rules>",
                "<rules>\n  <rule when=\"a > b\"/>\n  <rule when='c > d'>x</rule>\n</rules>",
            ),
            (
                false,
                "<a><b title=\"x>1</b></a>",
                "<a>\n  <b title=\"x>1</b>\n</a>",
            ),
            (
                true,
                "<body><nav>İLETİŞİM</nav><script>x()</script><pre> b </PRE><p>c</p></body>",
                "<body>\n  <nav>İLETİŞİM</nav>\n  <script>x()</script>\n  <pre> b </PRE>\n  <p>c</p>\n</body>",
            ),
        ] {
            assert_eq!(format_markup(text, is_html), expected);
        }
    }

    #[test]
    fn hostile_markup_takes_little_time_and_space() {
        let nested = "<a>".repeat(20_000);
        assert!(format_markup(&nested, false).len() < nested.len() * 40);
        format_markup(&"<a \"".repeat(50_000), false);
        format_markup(&"<a \">".repeat(50_000), true);
        format_markup(&"<".repeat(100_000), true);
        format_markup(&format!("<a>{}", "<!--".repeat(50_000)), true);
    }

    fn formatted(text: &str) -> String {
        let mut output = text.to_owned();
        for (range, replacement) in request_body_edits(text, "  ").into_iter().rev() {
            output.replace_range(range, &replacement);
        }
        output
    }

    #[test]
    fn json_bodies_of_requests_are_formatted() {
        let text = "POST https://example.com/api/users\n    ?debug=true\nContent-Type: application/json\n\n{\"name\":\"Ann\",\"id\":{{id}}}\n\n> {%\n  client.log(1);\n%}\n\n###\nGET https://example.com/api/users/1";
        assert_eq!(
            formatted(text),
            "POST https://example.com/api/users\n    ?debug=true\nContent-Type: application/json\n\n{\n  \"name\": \"Ann\",\n  \"id\": {{id}}\n}\n\n> {%\n  client.log(1);\n%}\n\n###\nGET https://example.com/api/users/1"
        );
        for text in [
            "POST https://example.com\nContent-Type: text/plain\n\n{\"a\":1}",
            "POST https://example.com\nContent-Type: application/x-www-form-urlencoded\n\na=1&b=2",
            "POST https://example.com\nContent-Type: application/json\n\n< ./body.json",
            "GET https://example.com",
        ] {
            assert_eq!(formatted(text), text);
        }
    }

    #[test]
    fn sizes_and_durations() {
        assert_eq!(format_size(512.), "512 B");
        assert_eq!(format_size(2048.), "2.0 KB");
        assert_eq!(format_size(3. * 1024. * 1024.), "3.0 MB");
        assert_eq!(format_duration(12.4), "12 ms");
        assert_eq!(format_duration(1500.), "1.50 s");
    }
}
