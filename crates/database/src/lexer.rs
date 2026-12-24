//! Splits one SQL statement into tokens, reading literals and comments as [`crate::split`] does.

use crate::DbDriver;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Word,
    String,
    /// A quoted identifier.
    Quoted,
    Number,
    Parameter,
    Punctuation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: TokenKind,
    pub from: usize,
    pub to: usize,
    pub text: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comment<'a> {
    pub from: usize,
    pub to: usize,
    pub text: &'a str,
    /// Typing at its end continues it.
    pub is_open: bool,
}

#[derive(Debug, Default)]
pub struct Lexed<'a> {
    pub tokens: Vec<Token<'a>>,
    pub comments: Vec<Comment<'a>>,
}

impl Token<'_> {
    pub fn is_word(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }

    pub fn is_any_word(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is_word(word))
    }

    pub fn is_name(&self) -> bool {
        matches!(self.kind, TokenKind::Word | TokenKind::Quoted)
    }

    /// Whether a quoted token has its closing quote.
    pub fn is_closed(&self) -> bool {
        if !matches!(self.kind, TokenKind::String | TokenKind::Quoted) {
            return true;
        }
        if self.text.starts_with('$') {
            let tag = dollar_tag(self.text).unwrap_or("$");
            return self.text.len() >= tag.len() * 2 && self.text.ends_with(tag);
        }
        let quoted = self
            .text
            .strip_prefix(['E', 'e'])
            .filter(|rest| rest.starts_with('\''))
            .unwrap_or(self.text);
        let Some(open) = quoted.chars().next() else {
            return true;
        };
        let close = if open == '[' { ']' } else { open };
        let escapes = quoted.len() != self.text.len();
        quoted_end(
            quoted,
            0,
            close,
            escapes || self.kind == TokenKind::String && self.text.starts_with('"'),
        )
        .is_some_and(|end| end == quoted.len())
            || self.kind == TokenKind::String
                && !escapes
                && quoted_end(quoted, 0, close, true) == Some(quoted.len())
    }

    /// The identifier this token names: without its quotes, doubled quotes read as one.
    pub fn name(&self) -> String {
        if self.kind != TokenKind::Quoted {
            return self.text.to_owned();
        }
        let close = match self.text.chars().next() {
            Some('[') => ']',
            Some(open) => open,
            None => return String::new(),
        };
        let body = self.text.get(1..).unwrap_or_default();
        let body = body.strip_suffix(close).unwrap_or(body);
        body.replace(&format!("{close}{close}"), &close.to_string())
    }
}

fn is_word_start(character: char) -> bool {
    character.is_alphabetic() || character == '_'
}

fn is_word_part(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$' | '#')
}

fn dollar_tag(text: &str) -> Option<&str> {
    let end = text.strip_prefix('$')?.find('$')? + 1;
    let name = text.get(1..end)?;
    let is_tag = name
        .chars()
        .all(|character| character.is_alphanumeric() || character == '_')
        && !name.starts_with(|character: char| character.is_ascii_digit());
    is_tag.then(|| text.get(..=end)).flatten()
}

/// The index just past the quoted text that opens at `from`, or `None` when it is not closed.
fn quoted_end(text: &str, from: usize, close: char, backslash_escapes: bool) -> Option<usize> {
    let mut characters = text.get(from..)?.char_indices().skip(1).peekable();
    while let Some((at, character)) = characters.next() {
        if character == '\\' && backslash_escapes {
            characters.next();
        } else if character == close {
            if characters.peek().is_some_and(|&(_, next)| next == close) && close != ']' {
                characters.next();
            } else {
                return Some(from + at + close.len_utf8());
            }
        }
    }
    None
}

fn word_end(text: &str, from: usize, is_part: impl Fn(char) -> bool) -> usize {
    text.get(from..)
        .and_then(|rest| rest.find(|character| !is_part(character)))
        .map_or(text.len(), |length| from + length)
}

pub fn lex(text: &str, driver: DbDriver) -> Lexed<'_> {
    let mysql = driver == DbDriver::Mysql;
    let postgres = driver == DbDriver::Postgres;
    let sqlite = driver == DbDriver::Sqlite;
    let mut lexed = Lexed::default();
    let mut at = 0;
    while let Some(rest) = text.get(at..)
        && let Some(character) = rest.chars().next()
    {
        let mut following = rest.chars().skip(1);
        let next = following.next();
        let after_next = following.next();
        if character.is_whitespace() {
            at += character.len_utf8();
            continue;
        }
        let starts_dash_comment = character == '-'
            && next == Some('-')
            && (!mysql
                || after_next
                    .is_none_or(|character| character == ' ' || character.is_ascii_control()));
        if starts_dash_comment || (character == '#' && mysql) {
            let is_end = |character| character == '\n' || (postgres && character == '\r');
            let to = rest.find(is_end).map_or(text.len(), |length| at + length);
            lexed.comments.push(Comment {
                from: at,
                to,
                text: &text[at..to],
                is_open: true,
            });
            at = to;
            continue;
        }
        if rest.starts_with("/*") {
            let end = if postgres {
                nested_comment_end(rest)
            } else {
                rest.get(2..)
                    .and_then(|body| body.find("*/"))
                    .map(|length| length + 4)
            };
            let to = end.map_or(text.len(), |length| at + length);
            lexed.comments.push(Comment {
                from: at,
                to,
                text: &text[at..to],
                is_open: end.is_none(),
            });
            at = to;
            continue;
        }
        let end_or_rest = |end: Option<usize>| end.unwrap_or(text.len());
        let (kind, to) = match character {
            'E' | 'e' if postgres && next == Some('\'') => (
                TokenKind::String,
                end_or_rest(quoted_end(text, at + 1, '\'', true)),
            ),
            '\'' => (
                TokenKind::String,
                end_or_rest(quoted_end(text, at, '\'', mysql)),
            ),
            '"' if mysql => (
                TokenKind::String,
                end_or_rest(quoted_end(text, at, '"', true)),
            ),
            '"' => (
                TokenKind::Quoted,
                end_or_rest(quoted_end(text, at, '"', false)),
            ),
            '`' if mysql || sqlite => (
                TokenKind::Quoted,
                end_or_rest(quoted_end(text, at, '`', false)),
            ),
            // An unclosed bracket (a name being typed) must not swallow the rest of the text.
            '[' if sqlite && rest.contains(']') => (
                TokenKind::Quoted,
                end_or_rest(quoted_end(text, at, ']', false)),
            ),
            '$' if postgres => match dollar_tag(rest) {
                Some(tag) => {
                    let body = at + tag.len();
                    let close = text.get(body..).and_then(|body| body.find(tag));
                    (
                        TokenKind::String,
                        close.map_or(text.len(), |length| body + length + tag.len()),
                    )
                }
                None => (
                    TokenKind::Parameter,
                    word_end(text, at + 1, |character| character.is_ascii_digit()),
                ),
            },
            character
                if character.is_ascii_digit()
                    || (character == '.' && next.is_some_and(|next| next.is_ascii_digit())) =>
            {
                (
                    TokenKind::Number,
                    word_end(text, at + 1, |character| {
                        character.is_ascii_alphanumeric() || matches!(character, '.' | '_')
                    }),
                )
            }
            character if is_word_start(character) => (
                TokenKind::Word,
                word_end(text, at + character.len_utf8(), is_word_part),
            ),
            '?' | ':' | '@'
                if next.is_some_and(is_word_start)
                    && !(character == ':' && text[..at].ends_with(':')) =>
            {
                (TokenKind::Parameter, word_end(text, at + 1, is_word_part))
            }
            _ => {
                let is_pair = ["<=", ">=", "<>", "!=", "||", "::", "->"]
                    .iter()
                    .any(|pair| rest.starts_with(pair));
                let length = if is_pair { 2 } else { character.len_utf8() };
                (TokenKind::Punctuation, at + length)
            }
        };
        lexed.tokens.push(Token {
            kind,
            from: at,
            to,
            text: &text[at..to],
        });
        at = to;
    }
    lexed
}

fn nested_comment_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = 0;
    while let Some(found) = text.get(at..)?.find(['/', '*']) {
        at += found;
        let rest = text.get(at..)?;
        if rest.starts_with("/*") {
            depth += 1;
            at += 2;
        } else if rest.starts_with("*/") {
            depth = depth.checked_sub(1)?;
            at += 2;
            if depth == 0 {
                return Some(at);
            }
        } else {
            at += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str, driver: DbDriver) -> Vec<&str> {
        lex(text, driver)
            .tokens
            .into_iter()
            .map(|token| token.text)
            .collect()
    }

    #[test]
    fn reads_literals_and_comments_of_each_dialect() {
        assert_eq!(
            texts(
                r"SELECT E'it\'s', $$a;b$$, $1 /* a /* b */ c */ -- end",
                DbDriver::Postgres
            ),
            ["SELECT", r"E'it\'s'", ",", "$$a;b$$", ",", "$1"]
        );
        assert_eq!(
            texts("SELECT 5--1 # x", DbDriver::Mysql),
            ["SELECT", "5", "-", "-", "1"]
        );
        assert_eq!(
            texts(r#"a = "x\"y""#, DbDriver::Mysql),
            ["a", "=", r#""x\"y""#]
        );
        assert_eq!(
            texts("[a b].`c``d` <= :id", DbDriver::Sqlite),
            ["[a b]", ".", "`c``d`", "<=", ":id"]
        );
        assert_eq!(
            texts("größe::text", DbDriver::Postgres),
            ["größe", "::", "text"]
        );
    }

    #[test]
    fn names_and_open_quotes() {
        let lexed = lex("\"a\"\"b\" 'open", DbDriver::Postgres);
        assert_eq!(lexed.tokens[0].name(), "a\"b");
        assert!(lexed.tokens[0].is_closed());
        assert!(!lexed.tokens[1].is_closed());
        for (text, driver) in [
            ("''''", DbDriver::Sqlite),
            (r"'a\''", DbDriver::Mysql),
            ("$x$ $ $x$", DbDriver::Postgres),
        ] {
            assert!(lex(text, driver).tokens[0].is_closed(), "{text}");
        }
        assert!(!lex("'''", DbDriver::Sqlite).tokens[0].is_closed());
    }
}
