//! Emmet abbreviations (`ul>li.item*3`, `m10`) expanded without a Node process.
//!
//! The extraction, markup and stylesheet engines are a port of the `emmet` package and its
//! `@emmetio` parsers, used under the MIT licence in `LICENSE-EMMET`. Context detection and the
//! functions that update a tag are ported from OpenIDEA (Apache-2.0).
//!
//! Everything here is safe to call on untrusted text. Work, output and nesting of an expansion
//! are bounded by the `MAX_*` constants, and exceeding one is reported as [`Error::TooLarge`].
//! The functions that read a whole document take time proportional to its length.

mod extract;
mod markup;
mod markup_parser;
mod snippets;
mod stylesheet;
mod tags;
#[cfg(test)]
mod tests;

use std::{fmt, ops::Range};

pub use extract::{ExtractedAbbreviation, extract};
pub use tags::{
    Attribute, EmmetLanguage, TagRange, TextEdit, enclosing_tag, parse_attributes, syntax_at,
    update_tag_edits,
};

/// The longest abbreviation that is extracted or expanded, in bytes.
pub const MAX_ABBREVIATION_LENGTH: usize = 4096;
/// The deepest nesting of elements, groups or function arguments in an abbreviation.
pub const MAX_NESTING: usize = 100;
/// The most elements, groups, attributes and value tokens visited while repeating an abbreviation.
pub const MAX_STEPS: usize = 100_000;
/// The most repetitions of one element or group.
pub const MAX_REPEAT: u64 = 10_000;
/// The most text produced by an expansion, in bytes.
pub const MAX_OUTPUT_LENGTH: usize = 1024 * 1024;
/// The most words in one `lorem` paragraph.
pub const MAX_LOREM_WORDS: u64 = 10_000;
/// The highest tab stop number an abbreviation may name.
pub const MAX_FIELD_INDEX: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Syntax {
    Html,
    Jsx,
    Css,
    Scss,
    Less,
    Sass,
}

impl Syntax {
    pub fn is_stylesheet(self) -> bool {
        match self {
            Syntax::Html | Syntax::Jsx => false,
            Syntax::Css | Syntax::Scss | Syntax::Less | Syntax::Sass => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The text is not an abbreviation.
    Invalid,
    /// Expanding would exceed one of the `MAX_*` limits.
    TooLarge,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Error::Invalid => "invalid Emmet abbreviation",
            Error::TooLarge => "Emmet abbreviation expands to too much text",
        })
    }
}

impl std::error::Error for Error {}

/// A tab stop. Fields with the same index are edited together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// 0 is where the caret ends up; other indices are visited in ascending order.
    pub index: usize,
    /// The placeholder in [`Expansion::text`], empty when there is none.
    pub range: Range<usize>,
}

/// Expanded text with its tab stops kept apart, so that nothing in the text can be mistaken for
/// snippet syntax. Lines are separated by `\n` and indented by one `\t` per level.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Expansion {
    pub text: String,
    /// In the order of their position; fields never overlap.
    pub fields: Vec<Field>,
}

impl Expansion {
    /// The expansion in the syntax read by `Snippet::parse` of the `snippet` crate. That parser
    /// returns exactly `text` for it, with a tab stop for each field.
    pub fn to_snippet(&self) -> String {
        let mut snippet = String::with_capacity(self.text.len() + self.fields.len() * 4);
        let mut offset = 0;
        for field in &self.fields {
            escape_snippet(self.slice(offset..field.range.start), false, &mut snippet);
            snippet.push_str("${");
            snippet.push_str(&field.index.to_string());
            if !field.range.is_empty() {
                snippet.push(':');
                escape_snippet(self.slice(field.range.clone()), true, &mut snippet);
            }
            snippet.push('}');
            offset = field.range.end;
        }
        escape_snippet(self.slice(offset..self.text.len()), false, &mut snippet);
        snippet
    }

    fn text_without_placeholders(&self) -> String {
        let mut text = String::with_capacity(self.text.len());
        let mut offset = 0;
        for field in &self.fields {
            text.push_str(self.slice(offset..field.range.start));
            offset = field.range.end;
        }
        text.push_str(self.slice(offset..self.text.len()));
        text
    }

    fn slice(&self, range: Range<usize>) -> &str {
        self.text.get(range).unwrap_or_default()
    }
}

fn escape_snippet(text: &str, in_placeholder: bool, snippet: &mut String) {
    for character in text.chars() {
        if matches!(character, '$' | '\\') || (in_placeholder && character == '}') {
            snippet.push('\\');
        }
        snippet.push(character);
    }
}

/// Expands `abbreviation`.
///
/// `random` supplies numbers in `0.0..1.0` and is only called for `lorem` text.
pub fn expand(
    abbreviation: &str,
    syntax: Syntax,
    random: &mut dyn FnMut() -> f64,
) -> Result<Expansion, Error> {
    if abbreviation.len() > MAX_ABBREVIATION_LENGTH {
        return Err(Error::TooLarge);
    }
    match syntax {
        Syntax::Html => markup::expand(abbreviation, false, random),
        Syntax::Jsx => markup::expand(abbreviation, true, random),
        Syntax::Css | Syntax::Scss | Syntax::Less => stylesheet::expand(abbreviation, ";"),
        Syntax::Sass => stylesheet::expand(abbreviation, ""),
    }
}

/// An abbreviation found in a line, and what it expands to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineExpansion {
    /// The bytes of the line to replace.
    pub range: Range<usize>,
    pub expansion: Expansion,
}

/// Expands the abbreviation ending at byte `column` of `line`, or returns `None` when there is
/// none, when it is only a number or part of a closing tag, or when it cannot be expanded.
pub fn expand_at(
    line: &str,
    column: usize,
    syntax: Syntax,
    random: &mut dyn FnMut() -> f64,
) -> Option<LineExpansion> {
    let found = extract(line, column, syntax, true)?;
    let abbreviation = found.abbreviation;
    if abbreviation.trim().is_empty()
        || abbreviation.starts_with(|character: char| character.is_ascii_digit())
        || abbreviation.starts_with('/')
    {
        return None;
    }
    let expansion = expand(abbreviation, syntax, random).ok()?;
    if expansion.text.is_empty() && expansion.fields.is_empty() {
        return None;
    }
    if syntax.is_stylesheet() && !expansion.text.contains([':', ';']) {
        return None;
    }
    Some(LineExpansion {
        range: found.range,
        expansion,
    })
}

/// Expanded text under construction.
#[derive(Default)]
struct Output {
    expansion: Expansion,
    level: usize,
    line: usize,
}

impl Output {
    fn push(&mut self, text: &str) -> Result<(), Error> {
        if self.expansion.text.len() + text.len() > MAX_OUTPUT_LENGTH {
            return Err(Error::TooLarge);
        }
        self.expansion.text.push_str(text);
        Ok(())
    }

    /// Pushes text whose line breaks continue at the current indentation.
    fn push_lines(&mut self, text: &str) -> Result<(), Error> {
        let mut rest = text;
        while let Some(position) = rest.find(['\r', '\n']) {
            let (line, tail) = rest.split_at(position);
            self.push(line)?;
            self.push_newline(self.level)?;
            rest = tail
                .strip_prefix("\r\n")
                .or_else(|| tail.strip_prefix(['\r', '\n']))
                .unwrap_or_default();
        }
        self.push(rest)
    }

    fn push_newline(&mut self, level: usize) -> Result<(), Error> {
        self.push("\n")?;
        self.line += 1;
        for _ in 0..level {
            self.push("\t")?;
        }
        Ok(())
    }

    fn push_field(&mut self, index: usize, placeholder: &str) -> Result<(), Error> {
        let start = self.expansion.text.len();
        self.push(placeholder)?;
        self.expansion.fields.push(Field {
            index,
            range: start..self.expansion.text.len(),
        });
        Ok(())
    }
}

/// Reads an abbreviation one character at a time.
struct Scanner {
    characters: Vec<char>,
    position: usize,
}

impl Scanner {
    fn new(text: &str) -> Self {
        Self {
            characters: text.chars().collect(),
            position: 0,
        }
    }

    fn is_at_end(&self) -> bool {
        self.position >= self.characters.len()
    }

    fn peek(&self) -> Option<char> {
        self.characters.get(self.position).copied()
    }

    fn next(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.position += 1;
        Some(character)
    }

    fn eat(&mut self, expected: char) -> bool {
        self.eat_if(|character| character == expected)
    }

    fn eat_if(&mut self, test: impl Fn(char) -> bool) -> bool {
        let matches = self.peek().is_some_and(test);
        if matches {
            self.position += 1;
        }
        matches
    }

    fn eat_while(&mut self, test: impl Fn(char) -> bool) -> bool {
        let start = self.position;
        while self.eat_if(&test) {}
        self.position != start
    }

    fn text(&self, range: Range<usize>) -> String {
        self.characters
            .get(range)
            .map(|characters| characters.iter().collect())
            .unwrap_or_default()
    }

    /// Consumes `${1}`, `${1:placeholder}` or `${variable}`; leaves the position alone when there
    /// is no `${`.
    fn eat_field(&mut self) -> Result<Option<(Option<usize>, String)>, Error> {
        let start = self.position;
        if !(self.eat('$') && self.eat('{')) {
            self.position = start;
            return Ok(None);
        }
        let mut index = None;
        let mut name = String::new();
        let index_start = self.position;
        if self.eat_while(|character| character.is_ascii_digit()) {
            let number = parse_integer(&self.text(index_start..self.position))?;
            if number > MAX_FIELD_INDEX {
                return Err(Error::TooLarge);
            }
            index = Some(number as usize);
            if self.eat(':') {
                name = self.eat_placeholder()?;
            }
        } else if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            name = self.eat_placeholder()?;
        }
        if self.eat('}') {
            Ok(Some((index, name)))
        } else {
            Err(Error::Invalid)
        }
    }

    fn eat_placeholder(&mut self) -> Result<String, Error> {
        let start = self.position;
        let mut depth = 0;
        while let Some(character) = self.peek() {
            match character {
                '{' => depth += 1,
                '}' if depth == 0 => break,
                '}' => depth -= 1,
                _ => {}
            }
            self.position += 1;
        }
        if depth > 0 {
            return Err(Error::Invalid);
        }
        Ok(self.text(start..self.position))
    }
}

fn parse_integer(digits: &str) -> Result<u64, Error> {
    // Numbers up to here can be added and multiplied with repeat counts without overflow.
    const MAX_INTEGER: u64 = 1 << 53;
    match digits.parse::<u64>() {
        Ok(number) if number <= MAX_INTEGER => Ok(number),
        _ => Err(Error::TooLarge),
    }
}

fn is_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\u{a0}' | '\n' | '\r')
}

fn is_word(character: char) -> bool {
    character == '_' || character.is_ascii_alphanumeric()
}
