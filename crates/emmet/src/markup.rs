use crate::{
    Error, Expansion, MAX_LOREM_WORDS, Output, is_word,
    markup_parser::{
        self, Budget, Node, NodeAttribute, Value, ValueToken, ValueType, deepest, is_field,
    },
    parse_integer,
    snippets::{LATIN, MARKUP_SNIPPETS, RUSSIAN, SPANISH, Vocabulary},
};
use std::{collections::HashMap, sync::LazyLock};

const INLINE_ELEMENTS: &[&str] = &[
    "a", "abbr", "acronym", "applet", "b", "basefont", "bdo", "big", "br", "button", "cite",
    "code", "del", "dfn", "em", "font", "i", "iframe", "img", "input", "ins", "kbd", "label",
    "map", "object", "q", "s", "samp", "select", "small", "span", "strike", "strong", "sub", "sup",
    "textarea", "tt", "u", "var",
];

const BOOLEAN_ATTRIBUTES: &[&str] = &[
    "contenteditable",
    "seamless",
    "async",
    "autofocus",
    "autoplay",
    "checked",
    "controls",
    "defer",
    "disabled",
    "formnovalidate",
    "hidden",
    "ismap",
    "loop",
    "multiple",
    "muted",
    "novalidate",
    "readonly",
    "required",
    "reversed",
    "selected",
    "typemustmatch",
];

/// Names that cannot follow `styles.` in JSX.
const RESERVED_WORDS: &[&str] = &[
    "for",
    "while",
    "of",
    "async",
    "await",
    "const",
    "let",
    "var",
    "continue",
    "break",
    "debugger",
    "do",
    "export",
    "import",
    "in",
    "instanceof",
    "new",
    "return",
    "switch",
    "this",
    "throw",
    "try",
    "catch",
    "typeof",
    "void",
    "with",
    "yield",
];

/// This many adjacent inline elements are put on separate lines.
const INLINE_BREAK: usize = 3;

static SNIPPETS: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    MARKUP_SNIPPETS
        .iter()
        .flat_map(|(names, abbreviation)| names.split('|').map(move |name| (name, *abbreviation)))
        .collect()
});

pub(crate) fn expand(
    abbreviation: &str,
    is_jsx: bool,
    random: &mut dyn FnMut() -> f64,
) -> Result<Expansion, Error> {
    format(&resolve(abbreviation, is_jsx, random)?, is_jsx, false)
}

fn resolve(
    abbreviation: &str,
    is_jsx: bool,
    random: &mut dyn FnMut() -> f64,
) -> Result<Vec<Node>, Error> {
    let mut budget = Budget::new();
    let mut nodes = markup_parser::parse(abbreviation, is_jsx, &mut budget)?;
    resolve_snippets(&mut nodes, &mut Vec::new(), &mut budget)?;
    let mut transformer = Transformer {
        ancestors: Vec::new(),
        budget: &mut budget,
        random,
    };
    for node in &mut nodes {
        transformer.transform(node)?;
    }
    Ok(nodes)
}

/// The element that `abbreviation` stands for, as valid HTML whatever its attribute values contain.
pub(crate) fn expand_element(abbreviation: &str) -> Result<Expansion, Error> {
    format(&resolve(abbreviation, false, &mut || 0.0)?, false, true)
}

fn format(nodes: &[Node], is_jsx: bool, escapes_quotes: bool) -> Result<Expansion, Error> {
    let mut formatter = Formatter {
        output: Output::default(),
        next_field: 1,
        is_jsx,
        escapes_quotes,
    };
    for index in 0..nodes.len() {
        formatter.element(index, nodes, None)?;
    }
    Ok(formatter.output.expansion)
}

/// Replaces elements named like a snippet with the elements the snippet stands for. `active`
/// holds the snippets being resolved, which stops the likes of `img` = `img[src alt]/`.
fn resolve_snippets(
    nodes: &mut Vec<Node>,
    active: &mut Vec<&'static str>,
    budget: &mut Budget,
) -> Result<(), Error> {
    let mut result = Vec::with_capacity(nodes.len());
    for mut node in std::mem::take(nodes) {
        let snippet = SNIPPETS
            .get(node.name.as_str())
            .copied()
            .filter(|snippet| !active.contains(snippet));
        let Some(snippet) = snippet else {
            resolve_snippets(&mut node.children, active, budget)?;
            result.push(node);
            continue;
        };

        let mut replacement = markup_parser::parse(snippet, false, budget)?;
        active.push(snippet);
        resolve_snippets(&mut replacement, active, budget)?;
        active.pop();
        resolve_snippets(&mut node.children, active, budget)?;

        for top in &mut replacement {
            if let Some(attributes) = &node.attributes {
                for attribute in attributes {
                    budget.text(attribute.name.len() + value_length(&attribute.value))?;
                }
                top.attributes
                    .get_or_insert_default()
                    .extend(attributes.iter().cloned());
            }
            top.self_closing |= node.self_closing;
            if node.value.is_some() {
                budget.text(value_length(&node.value))?;
                top.value = node.value.clone();
            }
            top.repetition = node.repetition.or(top.repetition);
        }
        if let Some(last) = replacement.last_mut() {
            deepest(last).children.append(&mut node.children);
        }
        result.append(&mut replacement);
    }
    *nodes = result;
    Ok(())
}

fn value_length(value: &Option<Value>) -> usize {
    value.iter().flatten().map(token_length).sum()
}

fn token_length(token: &ValueToken) -> usize {
    match token {
        ValueToken::Text(text) => text.len(),
        ValueToken::Field { name, .. } => name.len(),
    }
}

struct Ancestor {
    name: String,
    repetition: Option<u64>,
}

/// Fills in what the abbreviation leaves out.
struct Transformer<'a> {
    ancestors: Vec<Ancestor>,
    budget: &'a mut Budget,
    random: &'a mut dyn FnMut() -> f64,
}

impl Transformer<'_> {
    fn transform(&mut self, node: &mut Node) -> Result<(), Error> {
        if node.name.is_empty() && node.attributes.is_some() {
            node.name = self.implicit_name().to_string();
        }
        merge_attributes(node);
        self.lorem(node)?;
        if node.name == "label" {
            link_label(node);
        }
        self.ancestors.push(Ancestor {
            name: node.name.clone(),
            repetition: node.repetition,
        });
        for child in &mut node.children {
            self.transform(child)?;
        }
        self.ancestors.pop();
        Ok(())
    }

    fn implicit_name(&self) -> &'static str {
        let parent = self
            .ancestors
            .last()
            .map(|parent| parent.name.to_lowercase())
            .unwrap_or_default();
        match parent.as_str() {
            "p" => "span",
            "ul" | "ol" => "li",
            "table" | "tbody" | "thead" | "tfoot" => "tr",
            "tr" => "td",
            "colgroup" => "col",
            "select" | "optgroup" => "option",
            "audio" | "video" => "source",
            "object" => "param",
            "map" => "area",
            name if is_inline_name(name) => "span",
            _ => "div",
        }
    }

    fn lorem(&mut self, node: &mut Node) -> Result<(), Error> {
        let Some((vocabulary, minimum, maximum)) = parse_lorem(&node.name)? else {
            return Ok(());
        };
        let word_count = self.random_index(minimum, maximum);
        let repetition = node.repetition.or_else(|| {
            self.ancestors
                .iter()
                .rev()
                .find_map(|ancestor| ancestor.repetition)
        });
        let text = self.paragraph(vocabulary, word_count, repetition.unwrap_or(0) == 0);
        self.budget.text(text.len())?;
        node.attributes = None;
        node.value = Some(vec![ValueToken::Text(text)]);
        node.name = if node.repetition.is_some() && !self.ancestors.is_empty() {
            self.implicit_name().to_string()
        } else {
            String::new()
        };
        Ok(())
    }

    /// A number from `start` up to but not including `end`, or `start` when they are equal.
    fn random_index(&mut self, start: usize, end: usize) -> usize {
        let range = end.saturating_sub(start);
        let offset = ((self.random)() * range as f64) as usize;
        start + offset.min(range.saturating_sub(1))
    }

    fn paragraph(
        &mut self,
        vocabulary: &Vocabulary,
        word_count: usize,
        starts_with_common: bool,
    ) -> String {
        let mut sentences = Vec::new();
        let mut total = 0;
        if starts_with_common {
            let words = vocabulary
                .common
                .iter()
                .take(word_count)
                .copied()
                .collect::<Vec<_>>();
            total += words.len();
            let mut sentence = self.sentence(&words);
            sentence.push('.');
            sentences.push(sentence);
        }
        while total < word_count {
            let count = self.random_index(2, 30).min(word_count - total);
            let words = self.sample(vocabulary.words, count);
            total += words.len();
            let mut sentence = self.sentence(&words);
            const ENDINGS: &[char] = &['?', '!', '.', '.'];
            let ending = self.random_index(0, ENDINGS.len());
            sentence.push(ENDINGS.get(ending).copied().unwrap_or('.'));
            sentences.push(sentence);
        }
        sentences.join(" ")
    }

    fn sample(&mut self, words: &[&'static str], count: usize) -> Vec<&'static str> {
        const MAX_ATTEMPTS: usize = 1000;
        let mut result = Vec::with_capacity(count);
        while result.len() < count {
            let word = (0..MAX_ATTEMPTS)
                .find_map(|_| {
                    let index = self.random_index(0, words.len());
                    words.get(index).filter(|word| !result.contains(*word))
                })
                // A source that keeps repeating itself must not hang the caller.
                .or_else(|| words.iter().find(|word| !result.contains(*word)));
            match word {
                Some(word) => result.push(*word),
                None => break,
            }
        }
        result
    }

    /// The words with commas and a capital letter, without the final punctuation.
    fn sentence(&mut self, words: &[&str]) -> String {
        let count = words.len();
        let mut has_comma = vec![false; count];
        if count >= 2 {
            let commas = match count {
                4..=6 => self.random_index(0, 1),
                7..=12 => self.random_index(0, 2),
                _ => self.random_index(1, 4),
            };
            for _ in 0..commas {
                let position = self.random_index(0, count - 2);
                if let Some(has_comma) = has_comma.get_mut(position) {
                    *has_comma = true;
                }
            }
        }
        let mut sentence = String::new();
        for (index, (word, has_comma)) in words.iter().zip(has_comma).enumerate() {
            if index == 0 {
                let mut characters = word.chars();
                if let Some(first) = characters.next() {
                    sentence.extend(first.to_uppercase());
                }
                sentence.push_str(characters.as_str());
            } else {
                sentence.push(' ');
                sentence.push_str(word);
            }
            if has_comma {
                sentence.push(',');
            }
        }
        sentence
    }
}

/// Reads `lorem`, `lorem10`, `lorem5-10` or `loremru`: the words to use and how many of them.
fn parse_lorem(name: &str) -> Result<Option<(&'static Vocabulary, usize, usize)>, Error> {
    let Some((prefix, rest)) = name.split_at_checked(5) else {
        return Ok(None);
    };
    if !prefix.eq_ignore_ascii_case("lorem") {
        return Ok(None);
    }
    let digits = rest.trim_start_matches(|character: char| character.is_ascii_alphabetic());
    let language = &rest[..rest.len() - digits.len()];
    let (minimum, maximum) = match digits.split_once('-') {
        Some((minimum, maximum)) => (minimum, Some(maximum)),
        None => (digits, None),
    };
    let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !is_number(minimum) || !maximum.is_none_or(is_number) {
        return Ok(None);
    }
    let minimum = if minimum.is_empty() {
        30
    } else {
        parse_integer(minimum)?.max(1)
    };
    let maximum = match maximum {
        Some(maximum) if !maximum.is_empty() => parse_integer(maximum)?.max(minimum),
        _ => minimum,
    };
    if maximum > MAX_LOREM_WORDS {
        return Err(Error::TooLarge);
    }
    let vocabulary = match language {
        "ru" => &RUSSIAN,
        "sp" => &SPANISH,
        _ => &LATIN,
    };
    Ok(Some((vocabulary, minimum as usize, maximum as usize)))
}

/// Joins attributes that are given more than once: classes add up, others replace each other.
fn merge_attributes(node: &mut Node) {
    let Some(attributes) = node.attributes.take() else {
        return;
    };
    let mut result: Vec<NodeAttribute> = Vec::with_capacity(attributes.len());
    let mut positions = HashMap::new();
    for attribute in attributes {
        if attribute.name.is_empty() {
            result.push(attribute);
            continue;
        }
        let previous = positions
            .get(&attribute.name)
            .and_then(|position: &usize| result.get_mut(*position));
        let Some(previous) = previous else {
            positions.insert(attribute.name.clone(), result.len());
            result.push(attribute);
            continue;
        };
        if attribute.name == "class" {
            match (&mut previous.value, attribute.value) {
                (Some(previous), Some(value)) => {
                    if !previous.is_empty() {
                        append_token(previous, ValueToken::Text(" ".to_string()));
                    }
                    for token in value {
                        append_token(previous, token);
                    }
                }
                (previous @ None, value) => *previous = value,
                (Some(_), None) => {}
            }
        } else {
            previous.value = attribute.value;
            previous.implied |= attribute.implied;
            previous.boolean |= attribute.boolean;
            if previous.value_type != ValueType::Expression {
                previous.value_type = attribute.value_type;
            }
        }
    }
    node.attributes = Some(result);
}

fn append_token(value: &mut Value, token: ValueToken) {
    if let (Some(ValueToken::Text(last)), ValueToken::Text(text)) = (value.last_mut(), &token) {
        last.push_str(text);
    } else {
        value.push(token);
    }
}

/// A label around its input needs neither `for` nor `id`.
fn link_label(label: &mut Node) {
    let Some(input) = find_input(&mut label.children) else {
        return;
    };
    remove_empty_attribute(input, "id");
    remove_empty_attribute(label, "for");
}

fn find_input(nodes: &mut [Node]) -> Option<&mut Node> {
    for node in nodes {
        if node.name == "input" || node.name == "textarea" {
            return Some(node);
        }
        if let Some(input) = find_input(&mut node.children) {
            return Some(input);
        }
    }
    None
}

fn remove_empty_attribute(node: &mut Node, name: &str) {
    if let Some(attributes) = &mut node.attributes {
        attributes.retain(|attribute| {
            let is_empty = match attribute.value.as_deref() {
                None => true,
                Some([ValueToken::Field { name, .. }]) => name.is_empty(),
                Some(_) => false,
            };
            attribute.name != name || !is_empty
        });
    }
}

fn is_inline_name(name: &str) -> bool {
    INLINE_ELEMENTS
        .iter()
        .any(|element| element.eq_ignore_ascii_case(name))
}

fn is_inline(node: &Node) -> bool {
    if node.name.is_empty() {
        node.value.is_some() && node.attributes.is_none()
    } else {
        is_inline_name(&node.name)
    }
}

/// Text without an element around it.
fn is_text(node: &Node) -> bool {
    node.name.is_empty() && node.attributes.is_none()
}

fn has_newline(token: &ValueToken) -> bool {
    matches!(token, ValueToken::Text(text) if text.contains(['\r', '\n']))
}

struct Formatter {
    output: Output,
    next_field: usize,
    is_jsx: bool,
    /// Whether double quotes in values are written as `&quot;`. The original leaves them, which
    /// ends the attribute early.
    escapes_quotes: bool,
}

impl Formatter {
    fn element(
        &mut self,
        index: usize,
        siblings: &[Node],
        parent: Option<&Node>,
    ) -> Result<(), Error> {
        let Some(node) = siblings.get(index) else {
            return Ok(());
        };
        let starts_line = starts_line(index, siblings, parent)?;
        let is_indented = parent.is_some_and(|parent| !is_text(parent) && parent.name != "html");
        self.output.level += usize::from(is_indented);
        if starts_line {
            self.output.push_newline(self.output.level)?;
        }

        if node.name.is_empty() {
            if !self.value_around_children(node)?
                && let Some(value) = &node.value
            {
                self.value(value)?;
                self.children(node)?;
            }
        } else {
            self.output.push_lines("<")?;
            self.output.push_lines(&node.name)?;
            for attribute in node.attributes.iter().flatten() {
                self.attribute(attribute)?;
            }
            if node.self_closing && node.children.is_empty() && node.value.is_none() {
                self.output.push(if self.is_jsx { " />" } else { ">" })?;
            } else {
                self.output.push(">")?;
                if !self.value_around_children(node)? {
                    self.content(node)?;
                }
                self.output.push("</")?;
                self.output.push_lines(&node.name)?;
                self.output.push(">")?;
            }
        }

        if starts_line
            && index + 1 == siblings.len()
            && let Some(parent) = parent
        {
            let level = self.output.level;
            self.output.push_newline(if is_text(parent) {
                level
            } else {
                level.saturating_sub(1)
            })?;
        }
        self.output.level -= usize::from(is_indented);
        Ok(())
    }

    fn children(&mut self, node: &Node) -> Result<(), Error> {
        for index in 0..node.children.len() {
            self.element(index, &node.children, Some(node))?;
        }
        Ok(())
    }

    fn content(&mut self, node: &Node) -> Result<(), Error> {
        if let Some(value) = &node.value {
            let is_block = value.iter().any(has_newline) || starts_with_block_tag(value);
            self.block(is_block, |this| this.value(value))?;
        }
        self.children(node)?;
        if node.value.is_none() && node.children.is_empty() {
            self.block(node.name == "body", |this| this.caret())?;
        }
        Ok(())
    }

    /// Writes content on indented lines of its own if `is_block`.
    fn block(
        &mut self,
        is_block: bool,
        write: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !is_block {
            return write(self);
        }
        self.output.level += 1;
        self.output.push_newline(self.output.level)?;
        write(self)?;
        self.output.level -= 1;
        self.output.push_newline(self.output.level)
    }

    /// Writes the children in place of the first tab stop of the text, if there are both.
    fn value_around_children(&mut self, node: &Node) -> Result<bool, Error> {
        let Some(value) = node.value.as_ref().filter(|_| !node.children.is_empty()) else {
            return Ok(false);
        };
        let Some(position) = value.iter().position(is_field) else {
            return Ok(false);
        };
        let (before, after) = value.split_at(position);
        let mut after = after.get(1..).unwrap_or_default();
        self.value(before)?;
        let line = self.output.line;
        self.children(node)?;
        if self.output.line != line
            && let Some((ValueToken::Text(text), rest)) = after.split_first()
        {
            self.output.push_lines(
                text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}'),
            )?;
            after = rest;
        }
        self.value(after)?;
        Ok(true)
    }

    fn attribute(&mut self, attribute: &NodeAttribute) -> Result<(), Error> {
        let is_omitted = attribute.implied
            && attribute.value_type == ValueType::Raw
            && attribute.value.as_ref().is_none_or(Vec::is_empty);
        if is_omitted || attribute.name.is_empty() {
            return Ok(());
        }

        let is_styles = self.is_jsx && attribute.multiple && attribute.name == "class";
        let name = match attribute.name.as_str() {
            "class" if is_styles => "styleName",
            "class" if self.is_jsx => "className",
            "for" if self.is_jsx => "htmlFor",
            name => name,
        };
        let (open, close) = if attribute.value_type == ValueType::Expression
            || (self.is_jsx && attribute.multiple)
        {
            ("{", "}")
        } else {
            ("\"", "\"")
        };
        self.output.push(" ")?;
        self.output.push_lines(name)?;
        self.output.push("=")?;
        self.output.push(open)?;
        match attribute.value.as_deref() {
            Some([ValueToken::Text(text)]) if is_styles => {
                if is_property_name(text) {
                    self.output.push("styles.")?;
                    self.output.push(text)?;
                } else {
                    self.output.push("styles['")?;
                    self.output.push_lines(text)?;
                    self.output.push("']")?;
                }
            }
            Some(value) => self.value(value)?,
            None if attribute.boolean
                || BOOLEAN_ATTRIBUTES.contains(&attribute.name.to_lowercase().as_str()) =>
            {
                self.output.push_lines(name)?
            }
            None => self.caret()?,
        }
        self.output.push(close)
    }

    fn caret(&mut self) -> Result<(), Error> {
        self.output.push_field(self.next_field, "")?;
        self.next_field += 1;
        Ok(())
    }

    /// Writes text and tab stops, numbered after those of earlier elements.
    fn value(&mut self, value: &[ValueToken]) -> Result<(), Error> {
        let mut next_field = self.next_field;
        for token in value {
            match token {
                ValueToken::Text(text) if self.escapes_quotes => {
                    self.output.push_lines(&text.replace('"', "&quot;"))?
                }
                ValueToken::Text(text) => self.output.push_lines(text)?,
                ValueToken::Field { index, name } => {
                    let index = self.next_field + index;
                    self.output.push_field(index, name)?;
                    next_field = next_field.max(index + 1);
                }
            }
        }
        self.next_field = next_field;
        Ok(())
    }
}

fn starts_line(index: usize, siblings: &[Node], parent: Option<&Node>) -> Result<bool, Error> {
    let Some(node) = siblings.get(index) else {
        return Ok(false);
    };
    if index == 0 && parent.is_none() {
        return Ok(false);
    }
    if parent.is_some_and(is_text) && siblings.len() == 1 {
        return Ok(false);
    }
    let previous = index.checked_sub(1).and_then(|index| siblings.get(index));
    if is_text(node) {
        if previous.is_some_and(is_text) || siblings.get(index + 1).is_some_and(is_text) {
            return Ok(true);
        }
        let value = node.value.as_ref().ok_or(Error::Invalid)?;
        if value.iter().any(has_newline)
            || (value.iter().any(is_field) && !node.children.is_empty())
        {
            return Ok(true);
        }
    }
    if !is_inline(node) {
        return Ok(true);
    }
    match previous {
        Some(previous) => {
            if !is_inline(previous) {
                return Ok(true);
            }
        }
        None => {
            if !siblings.iter().all(is_inline) {
                return Ok(true);
            }
        }
    }
    let (before, after) = siblings.split_at(index);
    let adjacent = before
        .iter()
        .rev()
        .take(INLINE_BREAK)
        .take_while(|node| is_inline(node))
        .count()
        + after
            .iter()
            .take(INLINE_BREAK)
            .take_while(|node| is_inline(node))
            .count();
    if adjacent >= INLINE_BREAK {
        return Ok(true);
    }
    for index in 0..node.children.len() {
        // The original also passes on the parent of `node` here, not `node` itself.
        if starts_line(index, &node.children, parent)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn starts_with_block_tag(value: &[ValueToken]) -> bool {
    let Some(ValueToken::Text(text)) = value.first() else {
        return false;
    };
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let end = rest
        .find(|character: char| !is_word(character) && !matches!(character, '-' | ':'))
        .unwrap_or(rest.len());
    let (name, rest) = rest.split_at(end);
    !name.is_empty()
        && rest.starts_with(|character: char| character == '>' || character.is_whitespace())
        && !is_inline_name(name)
}

fn is_property_name(text: &str) -> bool {
    !RESERVED_WORDS.contains(&text)
        && text.starts_with(|character: char| {
            matches!(character, '_' | '$') || character.is_ascii_alphabetic()
        })
        && text
            .chars()
            .all(|character| character == '$' || is_word(character))
}
