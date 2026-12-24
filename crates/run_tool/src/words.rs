//! Splitting a command line into words as a POSIX shell does.

/// The words of `text`, or `None` when it needs a shell: variables, patterns, pipes, several
/// commands, or an unfinished quote.
pub(crate) fn split(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match character {
            ' ' | '\t' => words.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match characters.next()? {
                        '\'' => break,
                        character => word.push(character),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match characters.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match characters.next()? {
                            escaped @ ('"' | '\\' | '$' | '`') => word.push(escaped),
                            '\n' => {}
                            other => word.extend(['\\', other]),
                        },
                        character => word.push(character),
                    }
                }
            }
            '\\' => word.get_or_insert_default().push(characters.next()?),
            '~' | '#' if word.is_none() => return None,
            '$' | '`' | '|' | '&' | ';' | '<' | '>' | '(' | ')' | '*' | '?' | '[' | '{' | '\n' => {
                return None;
            }
            character => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    Some(words)
}

/// `NAME=value` before a command.
pub(crate) fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let mut characters = name.chars();
    let first = characters.next()?;
    let valid = (first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_');
    valid.then_some((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_quotes_and_escapes() {
        assert_eq!(
            split(r#"a  'b c' "d \"e\" \n" f\ g '' h'i'"j""#).unwrap(),
            ["a", "b c", "d \"e\" \\n", "f g", "", "hij"]
        );
        assert_eq!(split("").unwrap(), Vec::<String>::new());
        assert_eq!(split("a#b c~d").unwrap(), ["a#b", "c~d"]);
    }

    #[test]
    fn refuses_what_a_shell_has_to_interpret() {
        for text in [
            "a $B", "\"$B\"", "a `b`", "a; b", "a & b", "a (b)", "*.js", "a?", "[ab]", "{a,b}",
            "~/bin/x", "'open", "\"open", "end\\", "# note",
        ] {
            assert_eq!(split(text), None, "{text}");
        }
    }

    #[test]
    fn recognises_assignments() {
        assert_eq!(assignment("A_1=b=c"), Some(("A_1", "b=c")));
        assert_eq!(assignment("--a=b"), None);
        assert_eq!(assignment("=b"), None);
        assert_eq!(assignment("1a=b"), None);
    }
}
