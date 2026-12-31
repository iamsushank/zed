use anyhow::{Result, bail};

use crate::parse_word_list;

/// The text of a dictionary file with `word` added at its end, or `None` when it lists the
/// word already. `hunspell`: the file has an `.aff` beside it, so its first line counts the
/// words and is kept current.
pub fn text_with_word(text: &str, hunspell: bool, word: &str) -> Result<Option<String>> {
    let word = word.trim();
    if word.starts_with('#')
        || word.contains('/')
        || word.chars().any(|c| c.is_whitespace() || c.is_control())
        || !word.chars().any(char::is_alphabetic)
    {
        bail!("'{word}' is not a word a dictionary can list");
    }
    let already_listed = if hunspell {
        text.lines().any(|line| line.trim() == word)
    } else {
        parse_word_list(text).contains(&word.to_lowercase())
    };
    if already_listed {
        return Ok(None);
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut new_text = text.to_string();
    if hunspell {
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        let start = text.len() - body.len()
            + body
                .split_inclusive('\n')
                .take_while(|line| line.trim_start().starts_with('#'))
                .map(str::len)
                .sum::<usize>();
        let header = text[start..].lines().next().unwrap_or_default();
        if let Some(count) = header
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|count| count.checked_add(1))
        {
            new_text.replace_range(start..start + header.len(), &count.to_string());
        } else if text.is_empty() {
            new_text.push_str("1\n");
        }
    }
    if !new_text.is_empty() && !new_text.ends_with('\n') {
        new_text.push_str(newline);
    }
    new_text.push_str(word);
    new_text.push_str(newline);
    Ok(Some(new_text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_words_to_a_word_list() {
        let added = |text: &str, word: &str| text_with_word(text, false, word).unwrap();
        assert_eq!(added("", "Pyorm").as_deref(), Some("Pyorm\n"));
        assert_eq!(
            added("Pyorm\nmesage", "wrng").as_deref(),
            Some("Pyorm\nmesage\nwrng\n")
        );
        assert_eq!(added("Pyorm\nmesage\n", "MESAGE"), None);
        for not_a_word in ["two words", "123", "a/b", "#note"] {
            assert!(text_with_word("", false, not_a_word).is_err());
        }
    }

    #[test]
    fn a_hunspell_dictionary_keeps_its_word_count_line() {
        assert_eq!(
            text_with_word("\u{feff}# Test\r\n2\r\npyorm\r\nmesage", true, "kurz")
                .unwrap()
                .as_deref(),
            Some("\u{feff}# Test\r\n3\r\npyorm\r\nmesage\r\nkurz\r\n")
        );
        assert_eq!(
            text_with_word("3\npyorm\nmesage\nkurz\n", false, "wrng")
                .unwrap()
                .as_deref(),
            Some("3\npyorm\nmesage\nkurz\nwrng\n")
        );
    }
}
