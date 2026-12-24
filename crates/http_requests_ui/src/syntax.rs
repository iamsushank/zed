//! Tokens of request files, for highlighting. Follows how `http_requests::parse` reads a file.

use http_requests::parse::METHODS;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Token {
    Separator,
    Comment,
    /// `# @name`, the version of a request line, references to files and the ends of scripts.
    Meta,
    /// `@name` of a file variable.
    VariableDefinition,
    Variable,
    Keyword,
    Url,
    HeaderName,
    Property,
    String,
    Number,
    Boolean,
    Punctuation,
}

impl Token {
    pub const ALL: [Token; 13] = [
        Token::Separator,
        Token::Comment,
        Token::Meta,
        Token::VariableDefinition,
        Token::Variable,
        Token::Keyword,
        Token::Url,
        Token::HeaderName,
        Token::Property,
        Token::String,
        Token::Number,
        Token::Boolean,
        Token::Punctuation,
    ];

    /// The name of its style in a theme.
    pub fn theme_name(self) -> &'static str {
        match self {
            Token::Separator => "title",
            Token::Comment => "comment",
            Token::Meta => "preproc",
            Token::VariableDefinition => "variable",
            Token::Variable => "variable.special",
            Token::Keyword => "keyword",
            Token::Url => "link_uri",
            Token::HeaderName | Token::Property => "property",
            Token::String => "string",
            Token::Number => "number",
            Token::Boolean => "boolean",
            Token::Punctuation => "punctuation",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Preamble,
    Headers,
    Body,
}

struct Lexer {
    phase: Phase,
    in_script: bool,
    /// The target so far ends in `?` or `&`: an indented line continues it.
    is_url_open: bool,
    /// Whether the body is JSON, once that is known.
    is_json: Option<bool>,
    tokens: Vec<(Range<usize>, Token)>,
}

/// The tokens of `text`, in order and without overlaps.
pub fn tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let mut lexer = Lexer {
        phase: Phase::Preamble,
        in_script: false,
        is_url_open: false,
        is_json: None,
        tokens: Vec::new(),
    };
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let mark = if offset == 0 && content.starts_with('\u{feff}') {
            '\u{feff}'.len_utf8()
        } else {
            0
        };
        lexer.line(content.get(mark..).unwrap_or_default(), offset + mark);
        offset += line.len();
    }
    lexer.tokens
}

fn is_comment(text: &str) -> bool {
    text.starts_with('#') || text.starts_with("//")
}

fn is_token_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
}

/// The length of the method at the start of a request line.
fn method_length(text: &str) -> Option<usize> {
    let length = text.find(char::is_whitespace)?;
    let (method, rest) = text.split_at(length);
    if METHODS.contains(&method) {
        return Some(length);
    }
    let is_method = method.starts_with(|character: char| character.is_ascii_uppercase())
        && method.chars().all(|character| {
            character.is_ascii_uppercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-')
        });
    (is_method && is_target(rest.trim_start())).then_some(length)
}

/// Whether `text` starts with something only a request target looks like.
fn is_target(text: &str) -> bool {
    if text.starts_with('/') || text.starts_with("{{") {
        return true;
    }
    if let Some((scheme, _)) = text.split_once("://")
        && !scheme.is_empty()
        && scheme
            .chars()
            .all(|character| is_token_character(character) || matches!(character, '+' | '.'))
    {
        return true;
    }
    let Some((host, port)) = text.split_once(':') else {
        return false;
    };
    let digits = port.len()
        - port
            .trim_start_matches(|character: char| character.is_ascii_digit())
            .len();
    !host.is_empty()
        && host
            .chars()
            .all(|character| is_token_character(character) || character == '.')
        && digits > 0
        && port
            .get(digits..)
            .and_then(|rest| rest.chars().next())
            .is_none_or(|next| next.is_whitespace() || matches!(next, '/' | '?' | '#'))
}

impl Lexer {
    fn push(&mut self, range: Range<usize>, token: Token) {
        if !range.is_empty() {
            self.tokens.push((range, token));
        }
    }

    fn line(&mut self, line: &str, start: usize) {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let all = start + indent..start + line.len();
        if trimmed.starts_with("###") {
            self.push(all, Token::Separator);
            self.phase = Phase::Preamble;
            self.in_script = false;
            self.is_url_open = false;
            self.is_json = None;
            return;
        }
        if self.in_script {
            self.in_script = !line.contains("%}");
            let token = if self.in_script {
                Token::Comment
            } else {
                Token::Meta
            };
            self.push(all, token);
            return;
        }
        if trimmed.is_empty() {
            if self.phase == Phase::Headers {
                self.phase = Phase::Body;
            }
            return;
        }
        let script = trimmed
            .strip_prefix(['<', '>'])
            .filter(|rest| rest.starts_with([' ', '\t']))
            .and_then(|rest| rest.trim_start().strip_prefix("{%"));
        if let Some(script) = script {
            self.in_script = !script.contains("%}");
            self.is_url_open = false;
            self.push(all, Token::Meta);
            return;
        }
        match self.phase {
            Phase::Preamble => self.preamble_line(trimmed, start + indent),
            Phase::Headers => self.header_line(line, start),
            Phase::Body => self.body_line(trimmed, start + indent),
        }
    }

    fn preamble_line(&mut self, line: &str, start: usize) {
        if is_comment(line) {
            let text = line
                .trim_start_matches('#')
                .trim_start_matches('/')
                .trim_start();
            let name = text
                .strip_prefix("@name")
                .filter(|rest| !rest.starts_with(is_token_character));
            match name {
                Some(rest) => {
                    let split = start + line.len() - rest.len();
                    self.push(start..split, Token::Meta);
                    self.text_with_variables(rest, split, Token::String);
                }
                None => self.push(start..start + line.len(), Token::Comment),
            }
        } else if let Some(rest) = line.strip_prefix('@') {
            let name = rest
                .find(|character: char| character == '=' || character.is_whitespace())
                .unwrap_or(rest.len());
            let value =
                rest.get(name..)
                    .unwrap_or_default()
                    .trim_start_matches(|character: char| {
                        character == '=' || character.is_whitespace()
                    });
            self.push(start..start + 1 + name, Token::VariableDefinition);
            self.text_with_variables(value, start + line.len() - value.len(), Token::String);
        } else if let Some(length) = ["import", "run"].into_iter().find_map(|keyword| {
            line.strip_prefix(keyword)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
                .then_some(keyword.len())
        }) {
            self.push(start..start + length, Token::Keyword);
            self.text_with_variables(
                line.get(length..).unwrap_or_default(),
                start + length,
                Token::Url,
            );
        } else if let Some(length) = method_length(line) {
            self.push(start..start + length, Token::Keyword);
            self.target(line.get(length..).unwrap_or_default(), start + length);
        } else if ["http://", "https://", "/", "{{"]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            self.target(line, start);
        }
    }

    /// The target of a request, or a line that continues it.
    fn target(&mut self, text: &str, start: usize) {
        self.phase = Phase::Headers;
        let end = text.trim_end().len();
        let text = text.get(..end).unwrap_or(text);
        let version = text.rfind(char::is_whitespace).filter(|&at| {
            text.get(at..)
                .is_some_and(|last| last.trim_start().starts_with("HTTP/"))
        });
        let target = version.and_then(|at| text.get(..at)).unwrap_or(text);
        self.text_with_variables(target, start, Token::Url);
        if let Some(at) = version {
            self.push(start + at + 1..start + end, Token::Meta);
        }
        self.is_url_open = version.is_none() && target.ends_with(['?', '&']);
    }

    fn header_line(&mut self, line: &str, start: usize) {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if indent > 0 && (self.is_url_open || trimmed.starts_with(['?', '&', '/'])) {
            self.target(trimmed, start + indent);
            return;
        }
        self.is_url_open = false;
        if is_comment(trimmed) {
            self.push(start + indent..start + line.len(), Token::Comment);
            return;
        }
        let Some((name, value)) = line
            .split_once(':')
            .filter(|(name, _)| !name.is_empty() && !name.contains(char::is_whitespace))
        else {
            return;
        };
        if name.eq_ignore_ascii_case("content-type") {
            let essence = value.split(';').next().unwrap_or_default().trim();
            let essence = essence.to_ascii_lowercase();
            self.is_json = Some(essence.ends_with("/json") || essence.ends_with("+json"));
        }
        let colon = start + name.len();
        self.push(start..colon, Token::HeaderName);
        self.push(colon..colon + 1, Token::Punctuation);
        self.text_with_variables(value, colon + 1, Token::String);
    }

    fn body_line(&mut self, line: &str, start: usize) {
        let is_reference = ["<> ", ">> ", ">>! ", "> ", "< "]
            .iter()
            .any(|marker| line.starts_with(marker));
        if is_reference {
            self.push(start..start + line.len(), Token::Meta);
            return;
        }
        let is_json = *self
            .is_json
            .get_or_insert_with(|| line.starts_with(['{', '[', '"']) && !line.starts_with("{{"));
        if is_json {
            self.json(line, start);
        } else {
            self.variables(line, start, None);
        }
    }

    fn text_with_variables(&mut self, text: &str, start: usize, token: Token) {
        self.variables(text, start, Some(token));
    }

    /// Splits `text` at its `{{variables}}`; what is between them is `token`.
    fn variables(&mut self, text: &str, start: usize, token: Option<Token>) {
        let mut at = 0;
        while let Some(rest) = text.get(at..) {
            let variable = rest
                .find("{{")
                .and_then(|open| Some((open, open + rest.get(open..)?.find("}}")? + 2)));
            let end = variable.map_or(rest.len(), |(open, _)| open);
            let plain = rest.get(..end).unwrap_or_default();
            if let Some(token) = token {
                let blank = plain.len() - plain.trim_start().len();
                self.push(start + at + blank..start + at + end, token);
            }
            let Some((open, close)) = variable else {
                return;
            };
            self.push(start + at + open..start + at + close, Token::Variable);
            at += close;
        }
    }

    fn json(&mut self, line: &str, start: usize) {
        let mut at = 0;
        while let Some(rest) = line.get(at..)
            && let Some(first) = rest.chars().next()
        {
            let length = if rest.starts_with("{{")
                && let Some(end) = rest.find("}}")
            {
                self.push(start + at..start + at + end + 2, Token::Variable);
                end + 2
            } else if first == '"' {
                let length = json_string_length(rest);
                let after = rest.get(length..).unwrap_or_default().trim_start();
                let token = if after.starts_with(':') {
                    Token::Property
                } else {
                    Token::String
                };
                self.text_with_variables(rest.get(..length).unwrap_or(rest), start + at, token);
                length
            } else if matches!(first, '{' | '}' | '[' | ']' | ',' | ':') {
                self.push(start + at..start + at + 1, Token::Punctuation);
                1
            } else if first.is_ascii_alphanumeric() || first == '-' {
                let length = rest
                    .find(|character: char| {
                        !character.is_ascii_alphanumeric() && !matches!(character, '.' | '+' | '-')
                    })
                    .unwrap_or(rest.len());
                let word = rest.get(..length).unwrap_or(rest);
                if matches!(word, "true" | "false" | "null") {
                    self.push(start + at..start + at + length, Token::Boolean);
                } else if first == '-' || first.is_ascii_digit() {
                    self.push(start + at..start + at + length, Token::Number);
                }
                length
            } else {
                first.len_utf8()
            };
            at += length;
        }
    }
}

/// The length of the string `text` starts with, quotes included, or all of it when it is not closed.
pub fn json_string_length(text: &str) -> usize {
    let mut is_escaped = false;
    for (at, character) in text.char_indices().skip(1) {
        match character {
            _ if is_escaped => is_escaped = false,
            '\\' => is_escaped = true,
            '"' => return at + 1,
            _ => {}
        }
    }
    text.len()
}

/// The name between the braces of a `{{variable}}`, with its place in `text`.
pub fn variable_name(text: &str) -> Option<(Range<usize>, &str)> {
    let inner = text.strip_prefix("{{")?.strip_suffix("}}")?;
    let name = inner.trim();
    let start = 2 + inner.len() - inner.trim_start().len();
    (!name.is_empty()).then_some((start..start + name.len(), name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(Token, &str)> {
        let tokens = tokens(text);
        for pair in tokens.windows(2) {
            assert!(pair[0].0.end <= pair[1].0.start, "{pair:?} in {text:?}");
        }
        tokens
            .into_iter()
            .map(|(range, token)| (token, &text[range]))
            .collect()
    }

    #[test]
    fn methods_targets_and_json_bodies_are_highlighted() {
        for (method, url) in [
            ("GRPC", "localhost:9003/example.Greeter/SayHello"),
            ("WEBSOCKET", "ws://localhost:8080/events"),
            ("PROPFIND", "https://example.test/collection"),
            ("M-SEARCH", "http://example.test/devices"),
        ] {
            let text = format!(
                "### Request with body\n{method} {url}\nContent-Type: application/json\n\n{{\"name\": \"World\", \"count\": 12, \"enabled\": true}}\n"
            );
            let found = found(&text);
            for expected in [
                (Token::Keyword, method),
                (Token::Url, url),
                (Token::HeaderName, "Content-Type"),
                (Token::Property, "\"name\""),
                (Token::String, "\"World\""),
                (Token::Number, "12"),
                (Token::Boolean, "true"),
            ] {
                assert!(found.contains(&expected), "{expected:?} in {found:?}");
            }
        }
    }

    #[test]
    fn a_target_without_a_method_is_recognized() {
        for url in [
            "https://example.test/items",
            "/items",
            "{{endpoint}}",
            "{{host}}/items",
        ] {
            let text = format!("{url}\n\n{{\"count\": 12, \"enabled\": false}}\n");
            let found = found(&text);
            let expected = if url.starts_with("{{") {
                Token::Variable
            } else {
                Token::Url
            };
            assert_eq!(found[0].0, expected);
            assert!(found.contains(&(Token::Property, "\"count\"")));
            assert!(found.contains(&(Token::Number, "12")));
        }
    }

    #[test]
    fn a_separator_starts_over() {
        let found = found(
            "@host = localhost\n### RPC\nGRPC {{host}}:9003/example.Greeter/SayHello\n\n{\"count\": 1}\n### HTTP\nPOST https://example.test/messages\n\n{\"count\": 2}",
        );
        let of = |wanted| {
            found
                .iter()
                .filter(|(token, _)| *token == wanted)
                .map(|(_, text)| *text)
                .collect::<Vec<_>>()
        };
        assert_eq!(of(Token::Keyword), ["GRPC", "POST"]);
        assert_eq!(of(Token::Number), ["1", "2"]);
        assert_eq!(of(Token::VariableDefinition), ["@host"]);
        assert_eq!(of(Token::Variable), ["{{host}}"]);
    }

    #[test]
    fn other_preamble_lines_are_not_requests() {
        for preamble in ["TODO something", "HOST: x", "WORD", "TODO", "TODO "] {
            let text = format!("{preamble}\nPOST https://example.test/items HTTP/1.1\nAccept: a\n");
            assert_eq!(
                found(&text),
                [
                    (Token::Keyword, "POST"),
                    (Token::Url, "https://example.test/items"),
                    (Token::Meta, "HTTP/1.1"),
                    (Token::HeaderName, "Accept"),
                    (Token::Punctuation, ":"),
                    (Token::String, "a"),
                ],
                "{preamble}"
            );
        }
    }

    #[test]
    fn scripts_and_continued_targets() {
        let text = "< {%\nconst a = {{b}};\n%}\n# @name login\nGET https://x.test/?\n    a={{b}}&\n    c=d\nX: y\n\n> {%\n# not a separator\n%}\n< ./body.json";
        assert_eq!(
            found(text),
            [
                (Token::Meta, "< {%"),
                (Token::Comment, "const a = {{b}};"),
                (Token::Meta, "%}"),
                (Token::Meta, "# @name"),
                (Token::String, "login"),
                (Token::Keyword, "GET"),
                (Token::Url, "https://x.test/?"),
                (Token::Url, "a="),
                (Token::Variable, "{{b}}"),
                (Token::Url, "&"),
                (Token::Url, "c=d"),
                (Token::HeaderName, "X"),
                (Token::Punctuation, ":"),
                (Token::String, "y"),
                (Token::Meta, "> {%"),
                (Token::Comment, "# not a separator"),
                (Token::Meta, "%}"),
                (Token::Meta, "< ./body.json"),
            ]
        );
    }

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        text: String,
        #[serde(default)]
        lines: Vec<usize>,
        #[serde(default)]
        runs: Vec<usize>,
        error: Option<String>,
    }

    /// The highlighting and the parser must agree on what is a request.
    #[test]
    fn request_lines_are_those_of_the_parser() {
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../http_requests/tests/fixtures/splitting.json"
        ))
        .unwrap();
        for case in cases {
            let tokens = tokens(&case.text);
            if case.error.is_some() {
                continue;
            }
            let requests: Vec<usize> = tokens
                .iter()
                .filter(|(range, token)| {
                    *token == Token::Keyword && METHODS.contains(&&case.text[range.clone()])
                })
                .map(|(range, _)| case.text[..range.start].matches('\n').count())
                .collect();
            let expected: Vec<usize> = case
                .lines
                .iter()
                .copied()
                .filter(|line| !case.runs.contains(line))
                .collect();
            assert_eq!(requests, expected, "{}", case.name);
        }
    }

    #[test]
    fn names_of_variables() {
        assert_eq!(variable_name("{{ host }}"), Some((3..7, "host")));
        assert_eq!(variable_name("{{}}"), None);
    }
}
