//! Splitting SQL scripts into statements (`;`-terminated), aware of string
//! literals, quoted identifiers, comments and PostgreSQL dollar quoting.
//! MySQL strings take backslash escapes (no `NO_BACKSLASH_ESCAPES`) and double
//! quotes (no `ANSI_QUOTES`), its defaults; [`crate::lexer`] reads them alike.
//! Routine and trigger bodies and the mysql client's `DELIMITER` end statements
//! where each dialect's own client ends them. Offsets are bytes.

use crate::DbDriver;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlStatement {
    /// Byte offsets of the statement text (whitespace trimmed, `;` excluded).
    pub from: usize,
    pub to: usize,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Code,
    Single,
    Double,
    Backtick,
    Bracket,
    LineComment,
    BlockComment,
}

/// The routine or trigger body a statement holds: what ends the statement, as its `;` may not.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    None,
    /// BEGIN … END blocks (and the CASE … END inside them) outside parentheses: psql's rule for
    /// PostgreSQL routines, also read in MySQL routines.
    Blocks,
    /// A SQLite trigger, which only `;` END `;` ends (sqlite3_complete).
    Trigger,
}

// Starts just after the opening `/*`.
fn after_nested_block_comment(mut text: &str) -> &str {
    let mut depth = 1usize;
    while let Some(at) = text.find(['/', '*']) {
        text = &text[at..];
        if let Some(rest) = text.strip_prefix("/*") {
            text = rest;
            depth += 1;
        } else if let Some(rest) = text.strip_prefix("*/") {
            text = rest;
            depth -= 1;
            if depth == 0 {
                return text;
            }
        } else {
            text = &text[1..];
        }
    }
    ""
}

/// Every statement of `text` that contains more than whitespace and comments.
pub fn split(text: &str, driver: DbDriver) -> Vec<SqlStatement> {
    split_with(text, driver, ";".into()).0
}

/// [`split`] with the mysql client's `delimiter` in effect at the start; also returns the one in
/// effect at the end.
fn split_with(text: &str, driver: DbDriver, mut delimiter: String) -> (Vec<SqlStatement>, String) {
    let mysql = driver == DbDriver::Mysql;
    let postgres = driver == DbDriver::Postgres;
    let sqlite = driver == DbDriver::Sqlite;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let byte_at = |i: usize| chars.get(i).map_or(text.len(), |c| c.0);

    let mut out = Vec::new();
    let mut state = State::Code;
    let mut start = 0usize;
    // Whether the current segment has anything but whitespace / comments.
    let mut has_code = false;
    let mut i = 0usize;
    // Block depth of a routine body (BEGIN / CASE open, END closes).
    let mut depth = 0usize;
    // The open string is PostgreSQL's `E'…'`.
    let mut escape_string = false;
    let mut body = Body::None;
    // Block keywords inside parentheses (a parameter named `begin`) count for nothing.
    let mut parens = 0usize;
    // The previous `;` of a SQLite trigger.
    let mut last_semi: Option<usize> = None;
    // The next statement starts at `$at`, with nothing open.
    macro_rules! next_statement {
        ($at:expr) => {{
            start = $at;
            has_code = false;
            (depth, body, parens, last_semi) = (0, Body::None, 0, None);
        }};
    }
    let push = |out: &mut Vec<SqlStatement>, s: usize, e: usize, has_code: bool| {
        if !has_code {
            return;
        }
        let seg = &text[byte_at(s)..byte_at(e)];
        let lead = seg.len() - seg.trim_start().len();
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            return;
        }
        let from = byte_at(s) + lead;
        out.push(SqlStatement {
            from,
            to: from + trimmed.len(),
            text: trimmed.to_owned(),
        });
    };
    while i < chars.len() {
        let c = chars[i].1;
        let next = chars.get(i + 1).map(|c| c.1);
        // The mysql client reads this line itself instead of sending it.
        if mysql
            && !has_code
            && matches!(c, 'D' | 'd')
            && state == State::Code
            && starts_line(&chars, i)
        {
            if let Some((set, end)) = delimiter_line(&chars, i) {
                delimiter = set;
                next_statement!(end);
                i = end;
                continue;
            }
        }
        if state == State::Code
            && delimiter != ";"
            && text[byte_at(i)..].starts_with(delimiter.as_str())
        {
            push(&mut out, start, i, has_code);
            i += delimiter.chars().count();
            next_statement!(i);
            continue;
        }
        match state {
            State::Code => match c {
                _ if !has_code && c.is_alphabetic() => {
                    body = body_of(&chars, i, driver);
                    has_code = true;
                    // Re-read this character as code.
                    continue;
                }
                ';' => {
                    let ends = delimiter == ";"
                        && depth == 0
                        && match body {
                            Body::None | Body::Blocks => true,
                            Body::Trigger => {
                                last_semi.is_some_and(|semi| only_end(&chars, semi + 1, i))
                            }
                        };
                    if ends {
                        push(&mut out, start, i, has_code);
                        next_statement!(i + 1);
                    } else {
                        has_code = true;
                        last_semi = Some(i);
                    }
                }
                _ if body == Body::Blocks
                    && parens == 0
                    && ["BEGIN", "CASE", "END"]
                        .iter()
                        .any(|w| keyword_at(&chars, i, w)) =>
                {
                    i = block_keyword(&chars, i, driver, &mut depth);
                    has_code = true;
                }
                // Words are read whole: the `E` of `E'…'` starts one, and a `$` inside one quotes nothing.
                _ if postgres && (c.is_alphabetic() || c == '_') => {
                    has_code = true;
                    if matches!(c, 'E' | 'e') && next == Some('\'') {
                        (state, escape_string) = (State::Single, true);
                        i += 1;
                    } else {
                        while chars
                            .get(i + 1)
                            .is_some_and(|&(_, c)| c.is_alphanumeric() || matches!(c, '_' | '$'))
                        {
                            i += 1;
                        }
                    }
                }
                '\'' => {
                    state = State::Single;
                    has_code = true;
                }
                '"' => {
                    state = State::Double;
                    has_code = true;
                }
                '`' if mysql || sqlite => {
                    state = State::Backtick;
                    has_code = true;
                }
                '[' if sqlite => {
                    state = State::Bracket;
                    has_code = true;
                }
                '/' if next == Some('*') => {
                    if postgres {
                        let rest = after_nested_block_comment(&text[byte_at(i + 2)..]);
                        let end = text.len() - rest.len();
                        i = chars.partition_point(|&(offset, _)| offset < end);
                        continue;
                    }
                    // MySQL runs the code of `/*! … */` and MariaDB that of `/*M! … */`: mysqldump's
                    // SETs and triggers are statements made of them alone.
                    let after = |n: usize| chars.get(i + n).map(|&(_, c)| c);
                    if mysql
                        && (after(2) == Some('!')
                            || (after(2) == Some('M') && after(3) == Some('!')))
                    {
                        has_code = true;
                    }
                    state = State::BlockComment;
                    i += 1;
                }
                // MySQL reads `5--1` as a subtraction.
                '-' if next == Some('-')
                    && (!mysql || mysql_dash_comment(chars.get(i + 2).map(|c| c.1))) =>
                {
                    state = State::LineComment;
                    i += 1;
                }
                '#' if mysql => state = State::LineComment,
                '$' if postgres => {
                    // `$tag$ … $tag$` (tag may be empty); `$1` parameters are not quotes.
                    let rest = &text[byte_at(i)..];
                    let tag_len = rest[1..].find('$').filter(|&n| {
                        rest[1..1 + n]
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '_')
                            && !rest[1..1 + n].starts_with(|c: char| c.is_ascii_digit())
                    });
                    has_code = true;
                    if let Some(n) = tag_len {
                        let tag = &rest[..n + 2];
                        let body_start = byte_at(i) + tag.len();
                        let close = text[body_start..]
                            .find(tag)
                            .map_or(text.len(), |p| body_start + p + tag.len());
                        // Jump to the char at byte `close`.
                        while i < chars.len() && chars[i].0 < close {
                            i += 1;
                        }
                        continue;
                    }
                }
                '(' => {
                    parens += 1;
                    has_code = true;
                }
                ')' => {
                    parens = parens.saturating_sub(1);
                    has_code = true;
                }
                c if !c.is_whitespace() => has_code = true,
                _ => {}
            },
            State::Single => {
                if (mysql || escape_string) && c == '\\' {
                    i += 1;
                } else if c == '\'' {
                    if next == Some('\'') {
                        i += 1;
                    } else {
                        (state, escape_string) = (State::Code, false);
                    }
                }
            }
            State::Double => {
                if mysql && c == '\\' {
                    i += 1;
                } else if c == '"' {
                    if next == Some('"') {
                        i += 1;
                    } else {
                        state = State::Code;
                    }
                }
            }
            State::Backtick => {
                if c == '`' {
                    state = State::Code;
                }
            }
            State::Bracket => {
                if c == ']' {
                    state = State::Code;
                }
            }
            State::LineComment => {
                // PostgreSQL ends a `--` comment at `\r` as well as `\n` (`scan.l`:
                // `non_newline [^\n\r]`); MySQL and SQLite read a bare `\r` as comment text.
                if c == '\n' || (postgres && c == '\r') {
                    state = State::Code;
                }
            }
            State::BlockComment => {
                if c == '*' && next == Some('/') {
                    state = State::Code;
                    i += 1;
                }
            }
        }
        i += 1;
    }
    push(&mut out, start, chars.len(), has_code);
    (out, delimiter)
}

/// MySQL starts a `--` line comment only when the character after it is an ASCII space or an
/// ASCII control character: the server checks the next byte with `my_isspace`/`my_iscntrl`.
/// A Unicode space (U+00A0, U+2000…, U+3000…) is an identifier character to the server, so it
/// must not start a comment here either. Both [`split`] and [`mysql_guard`] use this rule.
fn mysql_dash_comment(next: Option<char>) -> bool {
    next.is_none_or(|c| c == ' ' || c.is_ascii_control())
}

/// Whether `/*!` or `/*M!`, whose contents a MySQL/MariaDB server runs as SQL, starts at `i`.
fn executable_comment_start(chars: &[char], i: usize) -> bool {
    chars.get(i) == Some(&'/')
        && chars.get(i + 1) == Some(&'*')
        && (chars.get(i + 2) == Some(&'!')
            || (matches!(chars.get(i + 2), Some('M' | 'm')) && chars.get(i + 3) == Some(&'!')))
}

/// Refuses what a MySQL/MariaDB server runs but [`split`] reads as a comment or a literal:
/// executable comments (`/*! … */`, `/*M! … */`), whose contents the server tokenizes as SQL,
/// and `INTO OUTFILE` / `INTO DUMPFILE`, which write a file on the server. The client cannot
/// switch the server's multi-statement handling off, so a statement handed to a MySQL/MariaDB
/// read-only session must pass this first (with the default quote modes, see
/// `mysql_quote_mode_unsupported` in `conn`).
///
/// Executable comments are refused wherever they appear outside a string or a quoted identifier,
/// even inside a genuine comment: the conservative refusal cannot be bypassed if the comment
/// rules of this guard and the server ever diverge.
pub fn mysql_guard(sql: &str) -> Result<()> {
    let chars: Vec<char> = sql.chars().collect();
    let mut state = State::Code;
    // The last word outside quotes and comments, so `INTO /* … */ OUTFILE` is one clause.
    let mut last = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if !matches!(state, State::Single | State::Double | State::Backtick)
            && executable_comment_start(&chars, i)
        {
            return Err(Error::invalid(
                "MySQL executable comments (/*! … */ and /*M! … */) are not allowed here: \
                 the server runs their contents as SQL",
            ));
        }
        match state {
            State::Code => match c {
                '\'' => state = State::Single,
                '"' => state = State::Double,
                '`' => state = State::Backtick,
                '#' => state = State::LineComment,
                '-' if next == Some('-') && mysql_dash_comment(chars.get(i + 2).copied()) => {
                    state = State::LineComment;
                    i += 1;
                }
                '/' if next == Some('*') => {
                    state = State::BlockComment;
                    i += 1;
                }
                c if c.is_alphanumeric() || c == '_' || c == '$' => {
                    let start = i;
                    while chars
                        .get(i)
                        .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
                    {
                        i += 1;
                    }
                    let word: String = chars[start..i]
                        .iter()
                        .collect::<String>()
                        .to_ascii_uppercase();
                    if matches!(word.as_str(), "OUTFILE" | "DUMPFILE") && last == "INTO" {
                        return Err(Error::invalid(
                            "MySQL INTO OUTFILE / INTO DUMPFILE is not allowed here: it writes a file on the server",
                        ));
                    }
                    last = word;
                    continue;
                }
                c if c.is_whitespace() => {}
                _ => last.clear(),
            },
            State::Single => {
                if c == '\\' {
                    i += 1;
                } else if c == '\'' {
                    if next == Some('\'') {
                        i += 1;
                    } else {
                        state = State::Code;
                    }
                }
            }
            State::Double => {
                if c == '\\' {
                    i += 1;
                } else if c == '"' {
                    if next == Some('"') {
                        i += 1;
                    } else {
                        state = State::Code;
                    }
                }
            }
            State::Backtick => {
                if c == '`' {
                    if next == Some('`') {
                        i += 1;
                    } else {
                        state = State::Code;
                    }
                }
            }
            State::LineComment => {
                if c == '\n' {
                    state = State::Code;
                }
            }
            State::BlockComment => {
                if c == '*' && next == Some('/') {
                    state = State::Code;
                    i += 1;
                }
            }
            // MySQL quotes identifiers only with backticks.
            State::Bracket => state = State::Code,
        }
        i += 1;
    }
    Ok(())
}

/// The first `n` words from `i`, upper-cased, as long as only whitespace separates them.
fn leading_words(chars: &[(usize, char)], mut i: usize, n: usize) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    while words.len() < n {
        let word: String = chars[i.min(chars.len())..]
            .iter()
            .map(|&(_, c)| c)
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
            .collect();
        if word.is_empty() {
            break;
        }
        i = skip_ws(chars, i + word.chars().count());
        words.push(word.to_ascii_uppercase());
    }
    words
}

/// The body a statement starting at `i` may hold, by the rule of the dialect's own client.
fn body_of(chars: &[(usize, char)], i: usize, driver: DbDriver) -> Body {
    let words = leading_words(chars, i, 4);
    let w = |n: usize| words.get(n).map_or("", String::as_str);
    match driver {
        // sqlite3: CREATE [TEMP | TEMPORARY] TRIGGER.
        DbDriver::Sqlite => {
            let n = if matches!(w(1), "TEMP" | "TEMPORARY") {
                2
            } else {
                1
            };
            if w(0) == "CREATE" && w(n) == "TRIGGER" {
                Body::Trigger
            } else {
                Body::None
            }
        }
        // psql: CREATE [OR REPLACE] {FUNCTION | PROCEDURE}.
        DbDriver::Postgres => {
            let n = if (w(1), w(2)) == ("OR", "REPLACE") {
                3
            } else {
                1
            };
            if w(0) == "CREATE" && matches!(w(n), "FUNCTION" | "PROCEDURE") {
                Body::Blocks
            } else {
                Body::None
            }
        }
        DbDriver::Mysql if mysql_routine(chars, i) => Body::Blocks,
        _ => Body::None,
    }
}

/// Whether a MySQL statement at `i` creates a stored program:
/// `CREATE [OR REPLACE] [DEFINER = user] [AGGREGATE] {PROCEDURE | FUNCTION | TRIGGER | EVENT}`.
fn mysql_routine(chars: &[(usize, char)], mut i: usize) -> bool {
    let word = |i: &mut usize| {
        let word = leading_words(chars, *i, 1).pop().unwrap_or_default();
        *i = skip_ws(chars, *i + word.chars().count());
        word
    };
    if word(&mut i) != "CREATE" {
        return false;
    }
    let mut next = word(&mut i);
    if next == "OR" && word(&mut i) == "REPLACE" {
        next = word(&mut i);
    }
    if next == "DEFINER" {
        // `= 'name'@'host'`, `name@host`, `CURRENT_USER()`…: up to a blank outside quotes.
        if chars.get(i).is_some_and(|&(_, c)| c == '=') {
            i = skip_ws(chars, i + 1);
        }
        while let Some(&(_, c)) = chars.get(i)
            && !c.is_whitespace()
        {
            i += 1;
            if matches!(c, '\'' | '"' | '`') {
                i = chars[i..]
                    .iter()
                    .position(|&(_, q)| q == c)
                    .map_or(chars.len(), |n| i + n + 1);
            }
        }
        i = skip_ws(chars, i);
        next = word(&mut i);
    }
    if next == "AGGREGATE" {
        next = word(&mut i);
    }
    matches!(
        next.as_str(),
        "PROCEDURE" | "FUNCTION" | "TRIGGER" | "EVENT"
    )
}

/// [`word_at`] for a keyword, which a MySQL `@variable` or a qualified `t.end` is not.
fn keyword_at(chars: &[(usize, char)], i: usize, word: &str) -> bool {
    word_at(chars, i, word) && chars[..i].last().is_none_or(|&(_, c)| c != '@' && c != '.')
}

/// Counts the BEGIN, CASE or END at `i` into the block `depth` of a body. Returns the index of
/// its last character, or of the word after END that belongs to it.
fn block_keyword(chars: &[(usize, char)], i: usize, driver: DbDriver, depth: &mut usize) -> usize {
    if word_at(chars, i, "BEGIN") {
        *depth += 1;
        return i + 4;
    }
    if word_at(chars, i, "CASE") {
        // Its END closes it, not the block; outside a block it holds no `;` (psql).
        if *depth > 0 {
            *depth += 1;
        }
        return i + 3;
    }
    // MySQL's END IF / LOOP / REPEAT / WHILE close statements that opened no block; END CASE
    // closes what it names.
    let (closing, neutral): (&[&str], &[&str]) = match driver {
        DbDriver::Mysql => (&["CASE"], &["IF", "LOOP", "REPEAT", "WHILE"]),
        _ => (&[], &[]),
    };
    let after = skip_ws(chars, i + 3);
    let named = closing
        .iter()
        .chain(neutral)
        .find(|w| word_at(chars, after, w));
    if named.is_none_or(|w| !neutral.contains(w)) {
        *depth = depth.saturating_sub(1);
    }
    named.map_or(i + 2, |w| after + w.len() - 1)
}

/// The mysql client's `DELIMITER x` at `i`: the new delimiter and the end of its line, which the
/// command takes whole. An argument the client refuses (none, a backslash) leaves it SQL.
fn delimiter_line(chars: &[(usize, char)], i: usize) -> Option<(String, usize)> {
    if !word_at(chars, i, "DELIMITER") {
        return None;
    }
    let end = chars[i..]
        .iter()
        .position(|&(_, c)| c == '\n')
        .map_or(chars.len(), |n| i + n);
    let line: String = chars[i + "DELIMITER".len()..end]
        .iter()
        .map(|&(_, c)| c)
        .collect();
    let argument = line
        .strip_prefix([' ', '\t'])?
        .trim_start_matches([' ', '\t']);
    let delimiter = match argument.chars().next()? {
        quote @ ('\'' | '"' | '`') => argument[1..].split(quote).next().unwrap_or_default(),
        _ => argument.split([' ', '\t', '\r']).next().unwrap_or_default(),
    };
    (!delimiter.is_empty() && !delimiter.contains('\\')).then(|| (delimiter.to_owned(), end))
}

/// Whether only END, blanks and comments lie in `from..to`: the `;` END `;` ending a SQLite trigger.
fn only_end(chars: &[(usize, char)], from: usize, to: usize) -> bool {
    let at = past_blanks(chars, from, to);
    word_at(chars, at, "END") && past_blanks(chars, at + 3, to) == to
}

/// The first index of `i..to` that is neither whitespace nor in a comment.
fn past_blanks(chars: &[(usize, char)], mut i: usize, to: usize) -> usize {
    let starts = |i: usize, s: &str| chars[i..to].iter().map(|&(_, c)| c).take(2).eq(s.chars());
    while i < to {
        if chars[i].1.is_whitespace() {
            i += 1;
        } else if starts(i, "--") {
            i = chars[i..to]
                .iter()
                .position(|&(_, c)| c == '\n')
                .map_or(to, |n| i + n);
        } else if starts(i, "/*") {
            i = (i + 2..to.saturating_sub(1))
                .find(|&j| chars[j].1 == '*' && chars[j + 1].1 == '/')
                .map_or(to, |j| j + 2);
        } else {
            break;
        }
    }
    i
}

/// Whether the characters at `i` are the keyword `word` (identifier bounds respected).
fn word_at(chars: &[(usize, char)], i: usize, word: &str) -> bool {
    let (before, after) = (
        chars[..i].last().map(|&(_, c)| c),
        chars.get(i).map(|&(_, c)| c),
    );
    before.is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '$')
        && after.is_some_and(|c| c.is_ascii_alphabetic())
        && chars[i..]
            .iter()
            .take(word.len())
            .map(|&(_, c)| c.to_ascii_uppercase())
            .eq(word.chars())
        && chars
            .get(i + word.len())
            .is_none_or(|&(_, c)| !c.is_alphanumeric() && c != '_' && c != '$')
}

/// Whether only whitespace precedes `i` since the start of its line.
fn starts_line(chars: &[(usize, char)], i: usize) -> bool {
    chars[..i]
        .iter()
        .rev()
        .take_while(|&&(_, c)| c != '\n')
        .all(|&(_, c)| c.is_whitespace())
}

/// The index of the first non-whitespace character at or after `i`.
fn skip_ws(chars: &[(usize, char)], i: usize) -> usize {
    chars[i..]
        .iter()
        .position(|&(_, c)| !c.is_whitespace())
        .map_or(chars.len(), |n| i + n)
}

/// The statement to run for a caret at `offset`: the one containing
/// it, else the nearest one before it (caret after `;` or on a blank line
/// below), else the next one.
pub fn statement_at(text: &str, offset: usize, driver: DbDriver) -> Option<SqlStatement> {
    let all = split(text, driver);
    if let Some(s) = all.iter().find(|s| s.from <= offset && offset <= s.to) {
        return Some(s.clone());
    }
    // Between statements: the previous one when only whitespace / `;` separates it from the caret.
    let prev = all.iter().rev().find(|s| s.to <= offset);
    let next = all.iter().find(|s| s.from > offset);
    match (prev, next) {
        (Some(p), Some(n)) => {
            let gap = text_slice(text, p.to, offset);
            let blank_lines = gap.matches('\n').count();
            if blank_lines <= 1 {
                Some(p.clone())
            } else {
                Some(n.clone())
            }
        }
        (Some(p), None) => Some(p.clone()),
        (None, n) => n.cloned(),
    }
}

/// Statements overlapping the range `from..to` (a selection): the
/// selected text itself, split.
pub fn statements_in(text: &str, from: usize, to: usize, driver: DbDriver) -> Vec<SqlStatement> {
    let selected = text_slice(text, from, to);
    // A DELIMITER above the selection still holds in it.
    let delimiter = if driver == DbDriver::Mysql {
        split_with(text_slice(text, 0, from), driver, ";".into()).1
    } else {
        ";".into()
    };
    split_with(selected, driver, delimiter)
        .0
        .into_iter()
        .map(|s| SqlStatement {
            from: s.from + from,
            to: s.to + from,
            ..s
        })
        .collect()
}

fn text_slice(text: &str, from: usize, to: usize) -> &str {
    text.get(from..to).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_executable_comments_are_refused_outside_literals() {
        for sql in [
            "SELECT 1 /*!50000 , 2 */",
            "/*! START TRANSACTION READ WRITE; DELETE FROM t; */ SELECT 1",
            "SELECT 1 /*M!100000 , 2 */",
            "select 1 /*m! , 2 */",
            // Also inside a genuine comment: the conservative refusal cannot be bypassed by a
            // future difference between the guard's comment rules and the server's.
            "SELECT 1 -- /*! hidden in a comment */",
            "SELECT 1 # /*! hidden in a comment */",
            "SELECT 1 /* /*! inside a block comment */",
        ] {
            let error = mysql_guard(sql).unwrap_err();
            assert!(
                error.message.contains("executable comments"),
                "{sql}: {}",
                error.message
            );
        }
        // The same text inside a literal or a quoted identifier is data, not code.
        for sql in [
            "SELECT '/*! DELETE FROM t */'",
            "SELECT \"/*M! x */\", `/*! y */` FROM t",
            "SELECT 'it''s /*! fine */'",
            "SELECT 'a\\' /*! still text */'",
        ] {
            mysql_guard(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message));
        }
    }

    #[test]
    fn mysql_dash_comment_uses_mysqls_ascii_rule_like_the_splitter() {
        // U+00A0 (NO-BREAK SPACE) and other Unicode spaces do not start a `--` comment on the
        // server: `--` is two minus signs and the executable comment that follows is code.
        for sql in [
            "SELECT 1 --\u{00a0}/*! x */",
            "SELECT 1 --\u{00a0}/*! FROM (SELECT 1 AS \u{00a0}) d; START TRANSACTION READ WRITE; DELETE FROM users; */",
            "SELECT 1 --\u{00a0}/*! FROM (SELECT 1 AS \u{00a0}) d INTO OUTFILE '/tmp/x' */",
            "SELECT 1 --\u{2003}/*M! DELETE FROM users */",
        ] {
            let error = mysql_guard(sql).unwrap_err();
            assert!(
                error.message.contains("executable comments"),
                "{sql}: {}",
                error.message
            );
        }
        // An ASCII space, tab or control character after `--` is a comment, as before.
        for sql in [
            "SELECT 1 -- ordinary comment\n+ 1",
            "SELECT 1 --\tcomment\n+ 1",
            "SELECT 1 --\n+ 1",
        ] {
            mysql_guard(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message));
        }
        // `split` applies the same rule: the text after `--` is code (and the `;` there splits),
        // so the guard is the layer that refuses the executable comment.
        assert_eq!(
            texts("SELECT 5 --\u{00a0} 1; SELECT 2", DbDriver::Mysql),
            vec!["SELECT 5 --\u{00a0} 1", "SELECT 2"]
        );
        assert_eq!(
            texts("SELECT 5 -- 1; SELECT 2", DbDriver::Mysql),
            vec!["SELECT 5 -- 1; SELECT 2"]
        );
    }

    #[test]
    fn mysql_into_outfile_is_refused_outside_literals_and_comments() {
        for sql in [
            "SELECT * FROM t INTO OUTFILE '/tmp/x'",
            "SELECT * FROM t INTO DUMPFILE '/tmp/x'",
            "SELECT * FROM t INTO/**/OUTFILE '/tmp/x'",
            "SELECT * FROM t INTO /* c */\n OUTFILE '/tmp/x'",
            "select * from t into outfile '/tmp/x'",
        ] {
            let error = mysql_guard(sql).unwrap_err();
            assert!(
                error.message.contains("INTO OUTFILE"),
                "{sql}: {}",
                error.message
            );
        }
        for sql in [
            "SELECT 'INTO OUTFILE /tmp/x'",
            "SELECT 1 AS outfile, 2 AS dumpfile FROM t",
            "SELECT 1 /* INTO OUTFILE '/tmp/x' */",
            "SELECT 1 -- INTO OUTFILE '/tmp/x'",
            "SELECT @outfile FROM t",
        ] {
            mysql_guard(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message));
        }
    }

    fn texts(sql: &str, d: DbDriver) -> Vec<String> {
        split(sql, d).into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn splits_on_semicolons_outside_literals_and_comments() {
        let sql =
            "select 'a;b' as x; -- c;d\nselect \"x;y\" from t /* ; */;\n\n-- only a comment;\n";
        assert_eq!(
            texts(sql, DbDriver::Sqlite),
            vec!["select 'a;b' as x", "-- c;d\nselect \"x;y\" from t /* ; */"]
        );
    }

    #[test]
    fn mysql_backticks_hashes_and_backslashes() {
        let sql = "select `a;b`, 'it\\'s;' from t # x;y\n; select 2";
        assert_eq!(
            texts(sql, DbDriver::Mysql),
            vec!["select `a;b`, 'it\\'s;' from t # x;y", "select 2"]
        );
    }

    #[test]
    fn postgres_dollar_quotes() {
        let sql = "create function f() returns int as $$ select 1; $$ language sql; select $1::int; do $x$ begin; end $x$";
        assert_eq!(
            texts(sql, DbDriver::Postgres),
            vec![
                "create function f() returns int as $$ select 1; $$ language sql",
                "select $1::int",
                "do $x$ begin; end $x$"
            ]
        );
    }

    #[test]
    fn postgres_nests_block_comments() {
        let sql = "/* outer /* inner */ ; DELETE FROM b; */ SELECT 1";
        let driver = DbDriver::Postgres;
        assert_eq!(
            texts(&format!("{sql}; SELECT 2"), driver),
            vec![sql, "SELECT 2"]
        );
        assert_eq!(
            statement_at(sql, 25, driver).map(|s| s.text).as_deref(),
            Some(sql)
        );
        assert_eq!(
            texts("/* open /* ; */ ; DELETE FROM b", driver),
            Vec::<String>::new()
        );
        for driver in [DbDriver::Mysql, DbDriver::Sqlite] {
            assert_eq!(
                texts("/* a /* b */ SELECT 1; SELECT 2", driver),
                vec!["/* a /* b */ SELECT 1", "SELECT 2"]
            );
        }
    }

    #[test]
    fn postgres_escape_strings_and_dollars_in_names() {
        for sql in [
            r"SELECT E'it\'s; DELETE FROM b; --'",
            r"SELECT e'a\\', E'it''s; \';'",
        ] {
            assert_eq!(
                texts(&format!("{sql}; SELECT 2"), DbDriver::Postgres),
                vec![sql, "SELECT 2"]
            );
            assert_eq!(
                statement_at(sql, 22, DbDriver::Postgres)
                    .map(|s| s.text)
                    .as_deref(),
                Some(sql)
            );
        }
        // A backslash is plain in other strings, also after a word that ends in `e`.
        for sql in [
            r"SELECT 'a\'",
            r"SELECT date'\'",
            r"SELECT U&'\'",
            r#"SELECT "a\""#,
        ] {
            assert_eq!(
                texts(&format!("{sql}; SELECT 2"), DbDriver::Postgres),
                vec![sql, "SELECT 2"]
            );
        }
        // A `$` inside a name opens no dollar quote.
        assert_eq!(
            texts("SELECT a$b$ FROM t; SELECT b$b$ FROM t", DbDriver::Postgres),
            vec!["SELECT a$b$ FROM t", "SELECT b$b$ FROM t"]
        );
    }

    #[test]
    fn postgres_line_comments_end_at_a_carriage_return_like_the_server() {
        // `scan.l` reads `\r` as a newline, so the `;` after it ends the statement; MySQL and
        // SQLite keep a bare `\r` inside the comment.
        let sql = "SELECT 1 --\r; SELECT 2";
        assert_eq!(
            texts(sql, DbDriver::Postgres),
            vec!["SELECT 1 --", "SELECT 2"]
        );
        assert_eq!(texts(sql, DbDriver::Mysql), vec![sql]);
        assert_eq!(texts(sql, DbDriver::Sqlite), vec![sql]);
        assert_eq!(
            texts("SELECT 1 --\r\n; SELECT 2", DbDriver::Postgres),
            vec!["SELECT 1 --", "SELECT 2"]
        );
    }

    #[test]
    fn mysql_double_quoted_strings_and_dashes() {
        let sql = r#"SELECT "say \"hi; DELETE FROM b; \"", 'a''b;', "c"";", `d``;`"#;
        assert_eq!(
            texts(&format!("{sql}; SELECT 2"), DbDriver::Mysql),
            vec![sql, "SELECT 2"]
        );
        assert_eq!(
            statement_at(sql, 24, DbDriver::Mysql)
                .map(|s| s.text)
                .as_deref(),
            Some(sql)
        );
        // `--` starts a comment only before whitespace, a control character or the end.
        assert_eq!(
            texts("SELECT 5--1; SELECT 2", DbDriver::Mysql),
            vec!["SELECT 5--1", "SELECT 2"]
        );
        for comment in ["-- a;", "--\ta;", "--"] {
            assert_eq!(
                texts(
                    &format!("SELECT 5 {comment}\n+ 1; SELECT 2"),
                    DbDriver::Mysql
                )
                .len(),
                2
            );
            assert_eq!(
                texts(&format!("SELECT 1; {comment}"), DbDriver::Mysql),
                vec!["SELECT 1"]
            );
        }
        for driver in [DbDriver::Postgres, DbDriver::Sqlite] {
            assert_eq!(
                texts("SELECT 5--1; SELECT 2", driver),
                vec!["SELECT 5--1; SELECT 2"]
            );
        }
    }

    #[test]
    fn bracketed_and_backtick_names() {
        for (sql, driver) in [
            ("SELECT * FROM `a;b`, `c``;'d`", DbDriver::Sqlite),
            ("SELECT * FROM [c;d], [it's]", DbDriver::Sqlite),
            ("SELECT * FROM [e[;]", DbDriver::Sqlite),
        ] {
            assert_eq!(
                texts(&format!("{sql}; SELECT 2"), driver),
                vec![sql, "SELECT 2"]
            );
            assert_eq!(
                statement_at(sql, 16, driver).map(|s| s.text).as_deref(),
                Some(sql)
            );
        }
        // Array subscripts and literals elsewhere.
        assert_eq!(
            texts("SELECT a[1; SELECT 2", DbDriver::Postgres),
            vec!["SELECT a[1", "SELECT 2"]
        );
    }

    #[test]
    fn a_selection_keeps_literals_whole() {
        let sql = "SELECT 0; SELECT E'\\';'; SELECT 2";
        let s = statements_in(sql, 10, sql.len(), DbDriver::Postgres);
        assert_eq!(
            s.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            vec!["SELECT E'\\';'", "SELECT 2"]
        );
    }

    #[test]
    fn offsets_are_bytes() {
        let sql = "select '😀';\nselect 2;";
        let s = split(sql, DbDriver::Sqlite);
        assert_eq!((s[0].from, s[0].to), (0, 13));
        assert_eq!((s[1].from, s[1].to), (15, 23));
    }

    #[test]
    fn statement_at_caret() {
        let sql = "select 1;\nselect 2;\n\n\nselect 3";
        let at = |o| statement_at(sql, o, DbDriver::Sqlite).map(|s| s.text);
        assert_eq!(at(0).as_deref(), Some("select 1"));
        assert_eq!(at(9).as_deref(), Some("select 1"), "right after ;");
        assert_eq!(at(12).as_deref(), Some("select 2"));
        assert_eq!(at(20).as_deref(), Some("select 2"), "end of line after ;");
        assert_eq!(
            at(21).as_deref(),
            Some("select 3"),
            "after blank lines, the next one"
        );
        assert_eq!(at(30).as_deref(), Some("select 3"));
        assert_eq!(statement_at("  ", 1, DbDriver::Sqlite), None);
    }

    #[test]
    fn selection() {
        let sql = "x; select 1; select 2; y";
        let s = statements_in(sql, 3, 21, DbDriver::Sqlite);
        assert_eq!(
            s.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            vec!["select 1", "select 2"]
        );
        assert_eq!((s[1].from, s[1].to), (13, 21));
    }

    #[test]
    fn sqlite_triggers_end_at_end_semicolon_like_sqlite3() {
        let trigger = "CREATE TRIGGER a_ins AFTER INSERT ON a BEGIN\n  INSERT INTO log VALUES ('inserted ' || NEW.id);\n  \
                       UPDATE a SET n = n + 1 WHERE id = NEW.id;\nEND";
        assert_eq!(
            texts(
                &format!("CREATE TABLE log (msg TEXT);\n{trigger};\nINSERT INTO a VALUES (1, 0);"),
                DbDriver::Sqlite
            ),
            vec![
                "CREATE TABLE log (msg TEXT)",
                trigger,
                "INSERT INTO a VALUES (1, 0)"
            ]
        );
        // Only `;` END `;` ends one, whatever CASE … END and comments it holds.
        let temp = "create temp trigger t after insert on a begin\n  select case when new.id > 0 then 1 end;\n  \
                    select 2; -- ; END ;\n  /* END; */ select 3;\nend\n";
        assert_eq!(
            texts(&format!("{temp};select 4"), DbDriver::Sqlite),
            vec![temp.trim_end(), "select 4"]
        );
        // Execute with the caret in the body runs the whole trigger.
        let console = "CREATE TRIGGER users_gone AFTER DELETE ON users BEGIN\n  INSERT INTO audit VALUES ('gone');\n  \
                       DELETE FROM sessions WHERE expires < datetime('now');\nEND;";
        let caret = console.find("FROM sessions").unwrap();
        let whole = console.trim_end_matches(';');
        assert_eq!(
            statement_at(console, caret, DbDriver::Sqlite)
                .map(|s| s.text)
                .as_deref(),
            Some(whole)
        );
        // A transaction's BEGIN … END is no body.
        assert_eq!(
            texts("BEGIN; DELETE FROM a; END;", DbDriver::Sqlite),
            vec!["BEGIN", "DELETE FROM a", "END"]
        );
    }

    #[test]
    fn postgres_begin_atomic_bodies_like_psql() {
        let procedure = "CREATE PROCEDURE insert_data(a integer, b integer)\nLANGUAGE SQL\nBEGIN ATOMIC\n  \
                         INSERT INTO tbl VALUES (a);\n  INSERT INTO tbl VALUES (b);\nEND";
        let function = "create or replace function classify(x integer) returns text language sql\nbegin atomic\n  \
                        select case when x > 0 then 'pos' else 'neg' end;\nend";
        assert_eq!(
            texts(
                &format!(
                    "CREATE TABLE tbl (n integer);\n{procedure};\n{function};\nCALL insert_data(1, 2);"
                ),
                DbDriver::Postgres
            ),
            vec![
                "CREATE TABLE tbl (n integer)",
                procedure,
                function,
                "CALL insert_data(1, 2)"
            ]
        );
        // Words in parentheses count for nothing, and other statements have no body.
        let named = "CREATE FUNCTION f(begin int) RETURNS int LANGUAGE sql RETURN 1";
        assert_eq!(
            texts(&format!("{named}; SELECT 2"), DbDriver::Postgres),
            vec![named, "SELECT 2"]
        );
        assert_eq!(
            texts(
                "BEGIN; CALL insert_data(1, 2); END; SELECT case when true then 1 end",
                DbDriver::Postgres
            ),
            vec![
                "BEGIN",
                "CALL insert_data(1, 2)",
                "END",
                "SELECT case when true then 1 end"
            ]
        );
    }

    #[test]
    fn mysql_delimiter_lines_set_the_terminator_like_the_mysql_client() {
        let procedure = "CREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND";
        assert_eq!(
            texts(
                &format!("DELIMITER //\n{procedure} //\nDELIMITER ;\nCALL p();"),
                DbDriver::Mysql
            ),
            vec![procedure, "CALL p()"]
        );
        // mysqldump's `;;`, a quoted delimiter, a lower-case command and what follows the argument.
        for (command, delimiter) in [
            ("DELIMITER ;;", ";;"),
            ("delimiter '$$'", "$$"),
            ("  DELIMITER $$ -- the rest is ignored", "$$"),
        ] {
            assert_eq!(
                texts(
                    &format!("{command}\n{procedure}{delimiter}\nSELECT 3{delimiter}"),
                    DbDriver::Mysql
                ),
                vec![procedure, "SELECT 3"],
                "{command}"
            );
        }
        // Only at the start of a statement; an empty or backslashed argument is no command.
        for sql in [
            "SELECT 1\nDELIMITER //\n",
            "DELIMITER\n",
            "DELIMITER \\\\\n",
        ] {
            assert_eq!(
                texts(&format!("{sql}SELECT 2"), DbDriver::Mysql),
                vec![format!("{sql}SELECT 2")]
            );
        }
        // A selection between the DELIMITER lines runs with the delimiter set above it.
        let script = format!("DELIMITER //\n{procedure} //\nSELECT 3 //\nDELIMITER ;");
        let from = script.find("CREATE").unwrap();
        let to = script.find("\nDELIMITER ;").unwrap();
        let selected: Vec<_> = statements_in(&script, from, to, DbDriver::Mysql)
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert_eq!(selected, vec![procedure, "SELECT 3"]);
    }

    #[test]
    fn mysql_routine_bodies_keep_their_statements() {
        let trigger = "CREATE TRIGGER t_bi BEFORE INSERT ON t FOR EACH ROW BEGIN\n  SET NEW.a = 1;\n  SET NEW.b = 2;\nEND";
        let procedure = "CREATE DEFINER=`root`@`%` PROCEDURE p(IN n INT)\nBEGIN\n  DECLARE i INT DEFAULT 0;\n  \
                         lbl: LOOP\n    SET i = i + 1;\n    IF i >= n THEN LEAVE lbl; END IF;\n  END LOOP lbl;\n  \
                         CASE WHEN i > 1 THEN SELECT 'many'; ELSE SELECT 'one'; END CASE;\n  \
                         SELECT CASE WHEN i = 3 THEN 'three' END AS c;\nEND";
        let event = "CREATE EVENT e ON SCHEDULE EVERY 1 HOUR ENDS NOW() + INTERVAL 1 DAY DO BEGIN DELETE FROM t; END";
        let function = "CREATE DEFINER = CURRENT_USER() FUNCTION f() RETURNS INT DETERMINISTIC BEGIN\n  \
                        SET @begin = 1;\n  RETURN (SELECT t.end FROM t LIMIT 1);\nEND";
        assert_eq!(
            texts(
                &format!(
                    "{trigger};\n{procedure};\n{event};\n{function};\nINSERT INTO t (id) VALUES (1);"
                ),
                DbDriver::Mysql
            ),
            vec![
                trigger,
                procedure,
                event,
                function,
                "INSERT INTO t (id) VALUES (1)"
            ]
        );
        // Outside a routine BEGIN starts a transaction.
        assert_eq!(
            texts("BEGIN; DELETE FROM t; COMMIT", DbDriver::Mysql),
            vec!["BEGIN", "DELETE FROM t", "COMMIT"]
        );
    }

    #[test]
    fn mysql_executable_comments_are_statements() {
        // Lines of a mysqldump 8.4 dump: its SETs and triggers are code the server runs.
        let trigger = "/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`localhost`*/ /*!50003 TRIGGER `orders_ai` AFTER INSERT \
                       ON `orders` FOR EACH ROW BEGIN\n  UPDATE customers SET orders_count = orders_count + 1 WHERE id = \
                       NEW.customer_id;\nEND */";
        let procedure = "CREATE DEFINER=`root`@`localhost` PROCEDURE `add_order`(IN p_id INT)\nBEGIN\n  \
                         INSERT INTO orders (id) VALUES (p_id);\nEND";
        let dump = format!(
            "/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;\n\
             INSERT INTO `orders` VALUES (10,1,'first; with a semicolon');\n\
             /*!50003 SET character_set_client  = latin1 */ ;\nDELIMITER ;;\n{trigger};;\nDELIMITER ;\n\
             /*!50003 DROP PROCEDURE IF EXISTS `add_order` */;\nDELIMITER ;;\n{procedure} ;;\nDELIMITER ;\n\
             /*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;\n/*M!100100 SET @x = 1 */;\n\
             /* a note */;\n-- Dump completed\n"
        );
        assert_eq!(
            texts(&dump, DbDriver::Mysql),
            vec![
                "/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */",
                "INSERT INTO `orders` VALUES (10,1,'first; with a semicolon')",
                "/*!50003 SET character_set_client  = latin1 */",
                trigger,
                "/*!50003 DROP PROCEDURE IF EXISTS `add_order` */",
                procedure,
                "/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */",
                "/*M!100100 SET @x = 1 */",
            ]
        );
        // The `;` inside one stays in it, also without DELIMITER.
        let inline =
            "/*!50003 TRIGGER t BEFORE INSERT ON a FOR EACH ROW BEGIN SET NEW.n = 1; END */";
        assert_eq!(
            texts(&format!("{inline};\nSELECT 2"), DbDriver::Mysql),
            vec![inline, "SELECT 2"]
        );
        // Elsewhere they are comments.
        for driver in [DbDriver::Postgres, DbDriver::Sqlite] {
            assert_eq!(
                texts("/*!40101 SET NAMES utf8 */;\nSELECT 2", driver),
                vec!["SELECT 2"]
            );
        }
    }

    #[test]
    fn client_commands_and_bodies_of_other_dialects_are_sql() {
        for driver in [DbDriver::Postgres, DbDriver::Sqlite] {
            assert_eq!(
                texts("SELECT 1\nGO\nSELECT 2", driver),
                vec!["SELECT 1\nGO\nSELECT 2"]
            );
            assert_eq!(
                texts("DELIMITER //\nSELECT 1 //", driver),
                vec!["DELIMITER //\nSELECT 1 //"]
            );
            assert_eq!(
                texts("CREATE PROCEDURE p AS SELECT 1; SELECT 2", driver).len(),
                2
            );
        }
    }
}
