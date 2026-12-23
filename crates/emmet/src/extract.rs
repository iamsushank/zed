use crate::{MAX_ABBREVIATION_LENGTH, Syntax};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedAbbreviation<'a> {
    /// May be empty, when only operators were found.
    pub abbreviation: &'a str,
    /// The bytes of the line that hold the abbreviation.
    pub range: Range<usize>,
}

/// Finds the abbreviation ending at byte `column` of `line`.
///
/// With `look_ahead`, a quote and closing brackets right after `column`, which an editor may have
/// inserted while the abbreviation was typed, count as part of it. A `column` past the end or
/// inside a character is moved back to the nearest valid one. Abbreviations longer than
/// [`MAX_ABBREVIATION_LENGTH`] are not found.
pub fn extract(
    line: &str,
    column: usize,
    syntax: Syntax,
    look_ahead: bool,
) -> Option<ExtractedAbbreviation<'_>> {
    let is_markup = !syntax.is_stylesheet();
    let bytes = line.as_bytes();
    let mut end = line.floor_char_boundary(column);
    if look_ahead {
        if bytes.get(end).copied().is_some_and(is_quote) {
            end += 1;
        }
        while bytes
            .get(end)
            .is_some_and(|byte| is_close_bracket(*byte, is_markup))
        {
            end += 1;
        }
    }

    // All significant characters are ASCII, so bytes of other characters never match one.
    let mut scanner = BackwardScanner {
        bytes,
        start: end.saturating_sub(MAX_ABBREVIATION_LENGTH),
        position: end,
    };
    let mut stack = Vec::new();
    while let Some(byte) = scanner.peek() {
        if stack.contains(&b'}') {
            if byte == b'}' {
                stack.push(byte);
                scanner.position -= 1;
                continue;
            }
            if byte != b'{' {
                scanner.position -= 1;
                continue;
            }
        }
        if is_close_bracket(byte, is_markup) {
            stack.push(byte);
        } else if is_open_bracket(byte, is_markup) {
            if stack.pop() != closing_bracket(byte) {
                break;
            }
        } else if stack.contains(&b']') || stack.contains(&b'}') {
            scanner.position -= 1;
            continue;
        } else if scanner.is_after_tag() || !is_abbreviation(byte) {
            break;
        }
        scanner.position -= 1;
    }

    let reached_limit = scanner.position == scanner.start && scanner.start > 0;
    if !stack.is_empty() || scanner.position == end || reached_limit {
        return None;
    }
    let abbreviation = line
        .get(scanner.position..end)?
        .trim_start_matches(['*', '+', '>', '^']);
    Some(ExtractedAbbreviation {
        abbreviation,
        range: end - abbreviation.len()..end,
    })
}

struct BackwardScanner<'a> {
    bytes: &'a [u8],
    start: usize,
    position: usize,
}

impl BackwardScanner<'_> {
    fn peek(&self) -> Option<u8> {
        if self.position <= self.start {
            return None;
        }
        self.bytes.get(self.position - 1).copied()
    }

    fn eat(&mut self, expected: u8) -> bool {
        self.eat_if(|byte| byte == expected)
    }

    fn eat_if(&mut self, test: impl Fn(u8) -> bool) -> bool {
        let matches = self.peek().is_some_and(test);
        if matches {
            self.position -= 1;
        }
        matches
    }

    fn eat_while(&mut self, test: impl Fn(u8) -> bool) -> bool {
        let start = self.position;
        while self.eat_if(&test) {}
        self.position < start
    }

    fn eat_identifier(&mut self) -> bool {
        self.eat_while(|byte| matches!(byte, b':' | b'-') || byte.is_ascii_alphanumeric())
    }

    /// Whether the text before the position ends with an HTML tag. Does not move.
    fn is_after_tag(&mut self) -> bool {
        let start = self.position;
        let result = self.eat_tag();
        self.position = start;
        result
    }

    fn eat_tag(&mut self) -> bool {
        if !self.eat(b'>') {
            return false;
        }
        self.eat(b'/');
        while self.peek().is_some() {
            self.eat_while(is_blank);
            if self.eat_identifier() {
                if self.eat(b'/') {
                    return self.eat(b'<');
                } else if self.eat(b'<') {
                    return true;
                } else if self.eat_if(is_blank) {
                    continue;
                } else if self.eat(b'=') {
                    if self.eat_identifier() {
                        continue;
                    }
                    return false;
                }
                return self.eat_unquoted_attribute();
            }
            if !self.eat_quoted_attribute() && !self.eat_unquoted_attribute() {
                return false;
            }
        }
        false
    }

    fn eat_quoted_attribute(&mut self) -> bool {
        let start = self.position;
        if self.eat_quoted() && self.eat(b'=') && self.eat_identifier() {
            return true;
        }
        self.position = start;
        false
    }

    fn eat_quoted(&mut self) -> bool {
        let Some(quote) = self.peek().filter(|byte| is_quote(*byte)) else {
            return false;
        };
        self.position -= 1;
        while let Some(byte) = self.peek() {
            self.position -= 1;
            if byte == quote && self.peek() != Some(b'\\') {
                return true;
            }
        }
        false
    }

    fn eat_unquoted_attribute(&mut self) -> bool {
        let start = self.position;
        let mut stack = Vec::new();
        while let Some(byte) = self.peek() {
            if is_close_bracket(byte, true) {
                stack.push(byte);
            } else if is_open_bracket(byte, true) {
                if stack.pop() != closing_bracket(byte) {
                    break;
                }
            } else if byte == b'=' || is_blank(byte) || is_quote(byte) {
                break;
            }
            self.position -= 1;
        }
        if start != self.position && self.eat(b'=') && self.eat_identifier() {
            return true;
        }
        self.position = start;
        false
    }
}

fn is_quote(byte: u8) -> bool {
    matches!(byte, b'\'' | b'"')
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn is_abbreviation(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"#.*:$-_!@%^+>/".contains(&byte)
}

fn is_open_bracket(byte: u8, is_markup: bool) -> bool {
    byte == b'(' || (is_markup && matches!(byte, b'[' | b'{'))
}

fn is_close_bracket(byte: u8, is_markup: bool) -> bool {
    byte == b')' || (is_markup && matches!(byte, b']' | b'}'))
}

fn closing_bracket(open: u8) -> Option<u8> {
    match open {
        b'(' => Some(b')'),
        b'[' => Some(b']'),
        b'{' => Some(b'}'),
        _ => None,
    }
}
