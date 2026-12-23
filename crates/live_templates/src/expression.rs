use std::sync::LazyLock;

use chrono::{DateTime, Datelike as _, FixedOffset, Local, Timelike as _};
use collections::HashMap;
use regex::Regex;

/// The functions of variable expressions that depend on where the template is expanded. Called only
/// when a template uses them, so they may do work such as reading the clipboard.
pub trait TemplateFunctions {
    /// `None` when the function is unknown or has no value here. A variable whose value is empty
    /// still counts as defined.
    fn call(&self, function: &str) -> Option<String>;
}

/// Functions a [`TemplateFunctions`] implementation is expected to know.
const EDITOR_FUNCTIONS: &[&str] = &[
    "className",
    "methodName",
    "functionName",
    "fileName",
    "fileNameWithoutExtension",
    "filePath",
    "user",
    "clipboard",
    "suggestVariableName",
    "expressionText",
    "commentStart",
    "commentEnd",
    "lineCommentStart",
];

const COMPLETING_FUNCTIONS: &[&str] = &["complete", "completeSmart", "dbObjectName", "dbColumns"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Expression {
    Literal(String),
    Variable(String),
    Call {
        function: String,
        arguments: Vec<Expression>,
    },
}

impl Expression {
    pub(crate) fn parse(source: &str) -> Option<Self> {
        let (expression, rest) = Self::parse_prefix(source)?;
        rest.trim_start().is_empty().then_some(expression)
    }

    fn parse_prefix(source: &str) -> Option<(Self, &str)> {
        let source = source.trim_start();
        let first = source.chars().next()?;
        if matches!(first, '"' | '\'') {
            let mut literal = String::new();
            let mut characters = source[1..].char_indices();
            while let Some((index, character)) = characters.next() {
                if character == first {
                    return Some((Self::Literal(literal), &source[index + 2..]));
                }
                if character == '\\' {
                    literal.push(characters.next()?.1);
                } else {
                    literal.push(character);
                }
            }
            return None;
        }

        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        let name_length = source
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .unwrap_or(source.len());
        let (name, rest) = source.split_at(name_length);
        let Some(mut rest) = rest.trim_start().strip_prefix('(') else {
            return Some((Self::Variable(name.to_string()), rest));
        };

        let mut arguments = Vec::new();
        if let Some(rest) = rest.trim_start().strip_prefix(')') {
            return Some((
                Self::Call {
                    function: name.to_string(),
                    arguments,
                },
                rest,
            ));
        }
        loop {
            let (argument, after_argument) = Self::parse_prefix(rest)?;
            arguments.push(argument);
            let after_argument = after_argument.trim_start();
            if let Some(after_comma) = after_argument.strip_prefix(',') {
                rest = after_comma;
            } else {
                let rest = after_argument.strip_prefix(')')?;
                return Some((
                    Self::Call {
                        function: name.to_string(),
                        arguments,
                    },
                    rest,
                ));
            }
        }
    }

    /// `None` when the expression has no value, which is different from an empty one.
    pub(crate) fn evaluate(
        &self,
        functions: &dyn TemplateFunctions,
        values: &HashMap<String, String>,
    ) -> Option<String> {
        match self {
            Self::Literal(literal) => Some(literal.clone()),
            Self::Variable(name) => values.get(name).cloned(),
            Self::Call {
                function,
                arguments,
            } => {
                if EDITOR_FUNCTIONS.contains(&function.as_str()) {
                    return functions.call(function);
                }
                let arguments = arguments
                    .iter()
                    .map(|argument| argument.evaluate(functions, values))
                    .collect::<Vec<_>>();
                if !arguments.is_empty() && arguments.iter().all(Option::is_none) {
                    return None;
                }
                let arguments = arguments
                    .iter()
                    .map(|argument| argument.as_deref().unwrap_or_default())
                    .collect::<Vec<_>>();
                call_pure_function(function, &arguments)
            }
        }
    }

    /// The values offered for a variable whose expression is `enum(…)`.
    pub(crate) fn choices(
        &self,
        functions: &dyn TemplateFunctions,
        values: &HashMap<String, String>,
    ) -> Option<Vec<String>> {
        match self {
            Self::Call {
                function,
                arguments,
            } if function == "enum" => Some(
                arguments
                    .iter()
                    .map(|argument| argument.evaluate(functions, values).unwrap_or_default())
                    .collect(),
            ),
            _ => None,
        }
    }

    pub(crate) fn asks_for_completion(&self) -> bool {
        let mut functions = Vec::new();
        self.collect_functions(&mut functions);
        functions
            .iter()
            .any(|function| COMPLETING_FUNCTIONS.contains(&function.as_str()))
    }

    fn collect_functions(&self, functions: &mut Vec<String>) {
        if let Self::Call {
            function,
            arguments,
        } = self
        {
            if !functions.contains(function) {
                functions.push(function.clone());
            }
            for argument in arguments {
                argument.collect_functions(functions);
            }
        }
    }
}

/// Names of the functions an expression calls.
pub fn called_functions(source: &str) -> Vec<String> {
    let mut functions = Vec::new();
    if let Some(expression) = Expression::parse(source) {
        expression.collect_functions(&mut functions);
    }
    functions
}

/// Functions in an expression that never have a value. An expression that does not parse is
/// returned as it is.
pub fn unsupported_functions(source: &str) -> Vec<String> {
    if source.trim().is_empty() {
        return Vec::new();
    }
    if Expression::parse(source).is_none() {
        return vec![source.to_string()];
    }
    let mut functions = called_functions(source);
    functions.retain(|function| {
        !EDITOR_FUNCTIONS.contains(&function.as_str()) && !is_pure_function(function)
    });
    functions
}

fn is_pure_function(function: &str) -> bool {
    matches!(
        function,
        "capitalize"
            | "decapitalize"
            | "camelCase"
            | "pascalCase"
            | "componentName"
            | "snakeCase"
            | "lowercaseAndDash"
            | "kebabCase"
            | "capitalizeAndUnderscore"
            | "upperCase"
            | "lowerCase"
            | "concat"
            | "substringBefore"
            | "regularExpression"
            | "underscoresToCamelCase"
            | "spaceSeparated"
            | "spacesToUnderscores"
            | "underscoresToSpaces"
            | "firstWord"
            | "escapeString"
            | "date"
            | "time"
            | "enum"
            | "complete"
            | "completeSmart"
            | "dbObjectName"
            | "dbColumns"
            | "showParameterInfo"
    )
}

pub(crate) fn call_pure_function(function: &str, arguments: &[&str]) -> Option<String> {
    let text = arguments.first().copied().unwrap_or_default();
    Some(match function {
        "capitalize" => capitalize(text),
        "decapitalize" => decapitalize(text),
        "camelCase" => camel_case(text),
        "pascalCase" => capitalize(&camel_case(text)),
        "componentName" => component_name(text),
        "snakeCase" => join_lowercase_words(text, "_"),
        "lowercaseAndDash" | "kebabCase" => join_lowercase_words(text, "-"),
        "capitalizeAndUnderscore" => join_lowercase_words(text, "_").to_uppercase(),
        "upperCase" => text.to_uppercase(),
        "lowerCase" => text.to_lowercase(),
        "concat" => arguments.concat(),
        "substringBefore" => {
            let delimiter = arguments.get(1).copied().unwrap_or_default();
            match text.split_once(delimiter) {
                Some((before, _)) if !delimiter.is_empty() => before.to_string(),
                _ => text.to_string(),
            }
        }
        "regularExpression" => {
            let [text, pattern, replacement] = arguments else {
                return None;
            };
            replace_all(text, pattern, replacement)?
        }
        "underscoresToCamelCase" => underscores_to_camel_case(text),
        "spaceSeparated" => words(text).join(" "),
        "spacesToUnderscores" => text.replace(' ', "_"),
        "underscoresToSpaces" => text.replace('_', " "),
        "firstWord" => text.split(' ').next().unwrap_or_default().to_string(),
        "escapeString" => escape_string(text),
        "date" => format_date(&Local::now().fixed_offset(), non_empty(text, "yyyy-MM-dd")),
        "time" => format_date(&Local::now().fixed_offset(), non_empty(text, "HH:mm")),
        "enum" => text.to_string(),
        _ => return None,
    })
}

fn non_empty<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}

fn capitalize(text: &str) -> String {
    let mut characters = text.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default()
}

fn decapitalize(text: &str) -> String {
    let mut characters = text.chars();
    characters
        .next()
        .map(|first| first.to_lowercase().chain(characters).collect())
        .unwrap_or_default()
}

/// Splits at characters other than letters and digits, before an upper-case letter that follows a
/// lower-case one, and before the last letter of an upper-case run (`HTTPResponse`).
pub(crate) fn words(text: &str) -> Vec<String> {
    let characters = text.chars().collect::<Vec<_>>();
    let mut words = vec![String::new()];
    for (index, &character) in characters.iter().enumerate() {
        if !character.is_alphanumeric() {
            words.push(String::new());
            continue;
        }
        let previous = index
            .checked_sub(1)
            .and_then(|previous| characters.get(previous));
        let starts_word = character.is_uppercase()
            && previous.is_some_and(|previous| {
                previous.is_lowercase()
                    || previous.is_numeric()
                    || (previous.is_uppercase()
                        && characters
                            .get(index + 1)
                            .is_some_and(|next| next.is_lowercase()))
            });
        if starts_word {
            words.push(String::new());
        }
        if let Some(word) = words.last_mut() {
            word.push(character);
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn camel_case(text: &str) -> String {
    words(text)
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let word = word.to_lowercase();
            if index == 0 { word } else { capitalize(&word) }
        })
        .collect()
}

fn join_lowercase_words(text: &str, separator: &str) -> String {
    words(text)
        .iter()
        .map(|word| word.to_lowercase())
        .collect::<Vec<_>>()
        .join(separator)
}

/// A component or class name from a file name. Kept when it is one already (`APIClient`).
fn component_name(text: &str) -> String {
    let is_name = text.starts_with(|character: char| character.is_ascii_uppercase())
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric());
    let name = if is_name {
        text.to_string()
    } else {
        capitalize(&camel_case(text))
    };
    if name.starts_with(|character: char| character.is_ascii_digit()) {
        format!("Component{name}")
    } else {
        name
    }
}

fn underscores_to_camel_case(text: &str) -> String {
    static STARTS_WITH_WORD: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{Nd}]").ok());
    text.split('_')
        .enumerate()
        .map(|(index, part)| {
            if index == 0 {
                part.to_lowercase()
            } else if STARTS_WITH_WORD
                .as_ref()
                .is_some_and(|regex| regex.is_match(part))
            {
                capitalize(&part.to_lowercase())
            } else {
                String::new()
            }
        })
        .collect()
}

/// Java's `String.replaceAll`: in the replacement `$n` and `${name}` insert groups and `\` quotes
/// the next character. `None` for an invalid pattern or replacement.
fn replace_all(text: &str, pattern: &str, replacement: &str) -> Option<String> {
    let regex = Regex::new(pattern).ok()?;
    let mut result = String::new();
    let mut copied_until = 0;
    for captures in regex.captures_iter(text) {
        let whole = captures.get(0)?;
        result.push_str(text.get(copied_until..whole.start())?);
        copied_until = whole.end();

        let mut characters = replacement.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '\\' => result.push(characters.next()?),
                '$' if characters.next_if_eq(&'{').is_some() => {
                    let mut name = String::new();
                    loop {
                        match characters.next()? {
                            '}' => break,
                            character => name.push(character),
                        }
                    }
                    if !regex.capture_names().flatten().any(|group| group == name) {
                        return None;
                    }
                    if let Some(group) = captures.name(&name) {
                        result.push_str(group.as_str());
                    }
                }
                '$' => {
                    let mut group = characters.next()?.to_digit(10)? as usize;
                    if group >= captures.len() {
                        return None;
                    }
                    // Java takes further digits only while they still name an existing group.
                    while let Some(digit) = characters
                        .peek()
                        .and_then(|character| character.to_digit(10))
                    {
                        let longer = group * 10 + digit as usize;
                        if longer >= captures.len() {
                            break;
                        }
                        group = longer;
                        characters.next();
                    }
                    if let Some(group) = captures.get(group) {
                        result.push_str(group.as_str());
                    }
                }
                character => result.push(character),
            }
        }
    }
    result.push_str(text.get(copied_until..)?);
    Some(result)
}

/// The text as the body of a Java string literal.
fn escape_string(text: &str) -> String {
    static NOT_PRINTABLE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"^[\p{C}\p{Zl}\p{Zp}\x{FE00}-\x{FE0F}\x{10000}-\x{10FFFF}]$").ok()
    });
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        let short_escape = match character {
            '\u{8}' => Some('b'),
            '\t' => Some('t'),
            '\n' => Some('n'),
            '\u{c}' => Some('f'),
            '\r' => Some('r'),
            '\\' | '"' => Some(character),
            _ => None,
        };
        if let Some(short_escape) = short_escape {
            escaped.push('\\');
            escaped.push(short_escape);
        } else if NOT_PRINTABLE
            .as_ref()
            .is_some_and(|regex| regex.is_match(character.encode_utf8(&mut [0; 4])))
        {
            for unit in character.encode_utf16(&mut [0; 2]) {
                escaped.push_str(&format!("\\u{unit:04X}"));
            }
        } else {
            escaped.push(character);
        }
    }
    escaped
}

/// Java's `SimpleDateFormat` patterns: a run of one letter is one field, its length the minimum
/// number of digits (or, for `M` and `E`, short or long text), `'…'` is literal text and `''` a
/// quote. Letters without a field here stay as written.
fn format_date(date: &DateTime<FixedOffset>, pattern: &str) -> String {
    let mut formatted = String::new();
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\'' {
            if characters.next_if_eq(&'\'').is_some() {
                formatted.push('\'');
                continue;
            }
            while let Some(quoted) = characters.next() {
                if quoted == '\'' && characters.next_if_eq(&'\'').is_none() {
                    break;
                }
                formatted.push(quoted);
            }
        } else if character.is_ascii_alphabetic() {
            let mut length = 1;
            while characters.next_if_eq(&character).is_some() {
                length += 1;
            }
            formatted.push_str(
                &format_date_field(date, character, length)
                    .unwrap_or_else(|| character.to_string().repeat(length)),
            );
        } else {
            formatted.push(character);
        }
    }
    formatted
}

fn format_date_field(date: &DateTime<FixedOffset>, letter: char, length: usize) -> Option<String> {
    let (is_afternoon, hour12) = date.hour12();
    let number = match letter {
        'y' if length == 2 => date.year().rem_euclid(100).unsigned_abs(),
        'y' => date.year().unsigned_abs(),
        'M' | 'L' if length == 3 => return Some(date.format("%b").to_string()),
        'M' | 'L' if length > 3 => return Some(date.format("%B").to_string()),
        'M' | 'L' => date.month(),
        'd' => date.day(),
        'D' => date.ordinal(),
        'E' if length > 3 => return Some(date.format("%A").to_string()),
        'E' => return Some(date.format("%a").to_string()),
        'u' => date.weekday().number_from_monday(),
        'G' => return Some(if date.year() > 0 { "AD" } else { "BC" }.to_string()),
        'a' => return Some(if is_afternoon { "PM" } else { "AM" }.to_string()),
        'H' => date.hour(),
        'k' if date.hour() == 0 => 24,
        'k' => date.hour(),
        'K' => date.hour() % 12,
        'h' => hour12,
        'm' => date.minute(),
        's' => date.second(),
        'S' => date.timestamp_subsec_millis(),
        'Z' | 'X' => {
            let minutes = date.offset().local_minus_utc() / 60;
            if letter == 'X' && minutes == 0 {
                return Some("Z".to_string());
            }
            let sign = if minutes < 0 { '-' } else { '+' };
            let (hours, minutes) = (minutes.abs() / 60, minutes.abs() % 60);
            return Some(match (letter, length) {
                ('X', 1) => format!("{sign}{hours:02}"),
                ('X', 3..) => format!("{sign}{hours:02}:{minutes:02}"),
                _ => format!("{sign}{hours:02}{minutes:02}"),
            });
        }
        _ => return None,
    };
    Some(format!("{number:0length$}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    struct ClassName;

    impl TemplateFunctions for ClassName {
        fn call(&self, function: &str) -> Option<String> {
            (function == "className").then(|| "UserService".to_string())
        }
    }

    fn evaluate(source: &str, values: &[(&str, &str)]) -> String {
        let values = values
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Expression::parse(source)
            .and_then(|expression| expression.evaluate(&ClassName, &values))
            .unwrap_or_default()
    }

    #[test]
    fn test_calls_literals_and_references() {
        assert_eq!(evaluate("className()", &[]), "UserService");
        assert_eq!(evaluate(r#"capitalize("abc")"#, &[]), "Abc");
        assert_eq!(evaluate("snakeCase( className( ) )", &[]), "user_service");
        assert_eq!(
            evaluate("camelCase(NAME)", &[("NAME", "foo-bar")]),
            "fooBar"
        );
        assert_eq!(evaluate(r#"concat("é\"", 'b')"#, &[]), "é\"b");
        assert_eq!(evaluate(r#"substringBefore("a.b.c", ".")"#, &[]), "a");
        assert_eq!(evaluate("unknownFunction()", &[]), "");
        assert_eq!(evaluate("broken(", &[]), "");
        assert_eq!(evaluate(r#""unclosed"#, &[]), "");
        assert_eq!(evaluate(r#""a" b"#, &[]), "");
    }

    #[test]
    fn test_unsupported_functions() {
        let none = Vec::<String>::new();
        assert_eq!(
            unsupported_functions("capitalize(fileNameWithoutExtension())"),
            none
        );
        assert_eq!(unsupported_functions(""), none);
        assert_eq!(
            unsupported_functions(r#"groovyScript("return 1")"#),
            ["groovyScript"]
        );
        assert_eq!(unsupported_functions("broken("), ["broken("]);
    }

    #[test]
    fn test_regular_expression() {
        let replace = |text: &str, pattern: &str, replacement: &str| {
            evaluate(
                "regularExpression(V, P, R)",
                &[("V", text), ("P", pattern), ("R", replacement)],
            )
        };
        assert_eq!(replace("UserServiceTest", "Test$", ""), "UserService");
        assert_eq!(replace("a.b.c", r"\.", "/"), "a/b/c");
        assert_eq!(
            replace("john.smith", r"(\w+)\.(\w+)", "$2, $1"),
            "smith, john"
        );
        assert_eq!(
            replace(
                "2026-12-18",
                r"(?<y>\d+)-(?<m>\d+)-(?<d>\d+)",
                "${d}.${m}.${y}"
            ),
            "18.12.2026"
        );
        assert_eq!(replace("cost", "cost", r"\$5"), "$5");
        assert_eq!(replace("ab", "(a)", "$12"), "a2b");
        assert_eq!(replace("ab", "(x)?b", "[$1]"), "a[]");
        assert_eq!(replace("Foo foo", "(?i)foo", "x"), "x x");
        assert_eq!(replace("a\nb", "(?s)a.b", "x"), "x");

        for (pattern, replacement) in [
            ("(", "x"),
            ("(b)", "$2"),
            ("b", "$x"),
            ("b", "${name}"),
            ("b", r"x\"),
        ] {
            assert_eq!(
                replace("abc", pattern, replacement),
                "",
                "{pattern} {replacement}"
            );
        }
        assert_eq!(evaluate(r#"regularExpression("abc", "b")"#, &[]), "");
    }

    #[test]
    fn test_word_functions() {
        for (function, text, expected) in [
            ("underscoresToCamelCase", "foo_bar", "fooBar"),
            ("underscoresToCamelCase", "FOO_BAR_BAZ", "fooBarBaz"),
            ("underscoresToCamelCase", "_foo__bar_", "FooBar"),
            ("underscoresToCamelCase", "foo_-bar", "foo"),
            ("underscoresToCamelCase", "foo_²bar", "foo"),
            ("underscoresToCamelCase", "plain", "plain"),
            ("spaceSeparated", "fooBar", "foo Bar"),
            ("spaceSeparated", "user_name-field", "user name field"),
            ("spaceSeparated", "caféLatte", "café Latte"),
            ("spaceSeparated", "имяПользователя", "имя Пользователя"),
            ("spaceSeparated", "parseHTTPResponse", "parse HTTP Response"),
            ("spacesToUnderscores", "foo bar  baz", "foo_bar__baz"),
            ("underscoresToSpaces", "foo_bar__baz", "foo bar  baz"),
            ("firstWord", "hello big world", "hello"),
            ("firstWord", " leading", ""),
            ("componentName", "APIClient", "APIClient"),
            ("componentName", "user_card", "UserCard"),
            ("componentName", "404", "Component404"),
            ("componentName", "2fa-form", "Component2faForm"),
            ("componentName", "", ""),
            ("capitalizeAndUnderscore", "myWidget.hpp", "MY_WIDGET_HPP"),
            ("kebabCase", "MyWidget", "my-widget"),
        ] {
            assert_eq!(
                evaluate(&format!("{function}(V)"), &[("V", text)]),
                expected,
                "{function} {text}"
            );
        }
    }

    #[test]
    fn test_escape_string() {
        assert_eq!(escape_string("say \"hi\"\\n"), r#"say \"hi\"\\n"#);
        assert_eq!(escape_string("a\tb\nc\rd\u{8}e\u{c}f"), r"a\tb\nc\rd\be\ff");
        assert_eq!(
            escape_string("\u{1}\u{200b}\u{2028}"),
            r"\u0001\u200B\u2028"
        );
        assert_eq!(escape_string("😀"), r"\uD83D\uDE00");
        assert_eq!(escape_string("café ünï 文字"), "café ünï 文字");
    }

    #[test]
    fn test_format_date() {
        let at = |offset_minutes: i32, day: u32, hour: u32, minute: u32, second: u32| {
            FixedOffset::east_opt(offset_minutes * 60)
                .unwrap()
                .with_ymd_and_hms(2026, 1, day, hour, minute, second)
                .unwrap()
        };
        let morning = at(330, 5, 9, 7, 3) + chrono::Duration::milliseconds(42);
        let afternoon = at(-480, 4, 21, 5, 9);
        let midnight = at(0, 5, 0, 30, 0);
        for (date, pattern, expected) in [
            (
                morning,
                "yyyy-MM-dd HH:mm:ss.SSS",
                "2026-01-05 09:07:03.042",
            ),
            (morning, "dd.MM.yy", "05.01.26"),
            (morning, "h:mm a", "9:07 AM"),
            (afternoon, "hh:mm:ss a", "09:05:09 PM"),
            (midnight, "h:m a, k:mm, K:mm", "12:30 AM, 24:30, 0:30"),
            (morning, "H:m:s.S", "9:7:3.42"),
            (
                morning,
                "E EEEE u, MMM MMMM M, y yyyyy",
                "Mon Monday 1, Jan January 1, 2026 02026",
            ),
            (afternoon, "EEE u", "Sun 7"),
            (morning, "G D DDD LLL", "AD 5 005 Jan"),
            (morning, "h 'o''clock' a", "9 o'clock AM"),
            (morning, "HH''mm", "09'07"),
            (morning, "'yyyy' yyyy", "yyyy 2026"),
            (morning, "dd 'of MMMM", "05 of MMMM"),
            (morning, "w W F Y z", "w W F Y z"),
            (morning, "Z X XX XXX", "+0530 +05 +0530 +05:30"),
            (afternoon, "yyyy-MM-dd'T'HH:mmZ", "2026-01-04T21:05-0800"),
            (afternoon, "XXX", "-08:00"),
            (midnight, "Z XXX", "+0000 Z"),
        ] {
            assert_eq!(format_date(&date, pattern), expected, "{pattern}");
        }
    }
}
