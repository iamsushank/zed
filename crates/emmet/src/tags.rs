use crate::{Error, Syntax, is_word, markup};
use std::{borrow::Cow, collections::HashMap, ops::Range};

/// Languages in which abbreviations are recognized from the text alone. JSX is missing because
/// telling its markup from code takes a syntax tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EmmetLanguage {
    Html,
    Vue,
    Svelte,
    Django,
    Jinja,
    /// HTML with embedded Ruby in `<% %>`.
    Erb,
    Css,
    Scss,
    Less,
    Sass,
}

/// How much text before the caret is looked at, in bytes.
const CONTEXT_LIMIT: usize = 200_000;

/// The syntax of an abbreviation at the end of `before`, the text up to the caret, or `None`
/// where abbreviations are not expected: in tags, comments, scripts, template tags, and outside
/// of the rules of a stylesheet.
pub fn syntax_at(language: EmmetLanguage, before: &str) -> Option<Syntax> {
    let start = before.ceil_char_boundary(before.len().saturating_sub(CONTEXT_LIMIT));
    let text = before.get(start..)?;
    let stylesheet = match language {
        EmmetLanguage::Css => Some(Syntax::Css),
        EmmetLanguage::Scss => Some(Syntax::Scss),
        EmmetLanguage::Less => Some(Syntax::Less),
        EmmetLanguage::Sass => Some(Syntax::Sass),
        EmmetLanguage::Html
        | EmmetLanguage::Vue
        | EmmetLanguage::Svelte
        | EmmetLanguage::Django
        | EmmetLanguage::Jinja
        | EmmetLanguage::Erb => None,
    };
    if let Some(syntax) = stylesheet {
        return is_in_rule(text).then_some(syntax);
    }

    let text = if language == EmmetLanguage::Erb {
        without_embedded_code(text)?
    } else {
        Cow::Borrowed(text)
    };
    let text = text.as_ref();
    if text.rfind("<!--") > text.rfind("-->") {
        return None;
    }
    if matches!(language, EmmetLanguage::Django | EmmetLanguage::Jinja)
        && last_pair(text, |first, second| {
            first == b'{' && matches!(second, b'%' | b'{' | b'#')
        }) > last_pair(text, |first, second| {
            matches!(first, b'%' | b'}' | b'#') && second == b'}'
        })
    {
        return None;
    }
    if open_region(text, "script").is_some() {
        return None;
    }
    if let Some(style) = open_region(text, "style") {
        let syntax = match style_language(style.attributes).as_str() {
            "scss" => Syntax::Scss,
            "less" => Syntax::Less,
            "sass" => Syntax::Sass,
            _ => Syntax::Css,
        };
        return is_in_rule(style.content).then_some(syntax);
    }
    let is_in_expression = match language {
        EmmetLanguage::Vue => text.rfind("{{") > text.rfind("}}"),
        EmmetLanguage::Svelte => is_in_braces(text),
        _ => false,
    };
    if is_in_expression || is_in_tag(text) {
        return None;
    }
    Some(Syntax::Html)
}

/// Removes the closed `<% %>` regions, whose content could be taken for tags. `None` when the text
/// ends in one that is still open.
fn without_embedded_code(text: &str) -> Option<Cow<'_, str>> {
    if !text.contains("<%") {
        return Some(Cow::Borrowed(text));
    }
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, code)) = rest.split_once("<%") {
        result.push_str(before);
        rest = code.split_once("%>")?.1;
    }
    result.push_str(rest);
    Some(Cow::Owned(result))
}

/// Whether the text ends in a tag that is not complete, possibly in a quoted value with a `>`.
fn is_in_tag(text: &str) -> bool {
    let Some(start) = text.rfind('<') else {
        return false;
    };
    let rest = &text[start + 1..];
    if rest.starts_with(|character: char| character.is_ascii_alphabetic()) {
        tag_end(rest.as_bytes()).is_err()
    } else {
        !rest.contains('>')
    }
}

/// Whether the text ends in a `{…}` of the markup, which starts after the last script or style.
fn is_in_braces(text: &str) -> bool {
    let start = last_tag(text, "</", "script").max(last_tag(text, "</", "style"));
    let markup = text.get(start.unwrap_or(0)..).unwrap_or_default();
    let mut closed = 0usize;
    for byte in markup.bytes().rev() {
        match byte {
            b'}' => closed += 1,
            b'{' if closed == 0 => return true,
            b'{' => closed -= 1,
            _ => {}
        }
    }
    false
}

/// The position of the last match of two adjacent bytes, when matches do not overlap.
fn last_pair(text: &str, test: impl Fn(u8, u8) -> bool) -> Option<usize> {
    let mut last = None;
    let mut next_start = 0;
    for (index, pair) in text.as_bytes().windows(2).enumerate() {
        if let [first, second] = pair
            && index >= next_start
            && test(*first, *second)
        {
            last = Some(index);
            next_start = index + 2;
        }
    }
    last
}

/// Whether the end of `text` is in a rule of a stylesheet and not in a comment.
fn is_in_rule(text: &str) -> bool {
    if text.rfind("/*") > text.rfind("*/") {
        return false;
    }
    let mut depth = 0usize;
    let mut rest = text;
    while let Some(position) = rest.find(['{', '}', '"', '\'']) {
        let (found, tail) = rest.split_at(position).1.split_at(1);
        rest = tail;
        match found {
            "{" => depth += 1,
            "}" => depth = depth.saturating_sub(1),
            quote => {
                if let Some(end) = tail.find([quote.chars().next().unwrap_or('"'), '\n'])
                    && tail[end..].starts_with(quote)
                {
                    rest = &tail[end + 1..];
                }
            }
        }
    }
    depth > 0
}

struct Region<'a> {
    attributes: &'a str,
    content: &'a str,
}

/// The element `name` that is still open at the end of `text`, once its start tag is complete.
fn open_region<'a>(text: &'a str, name: &str) -> Option<Region<'a>> {
    let open = last_tag(text, "<", name)?;
    if Some(open) < last_tag(text, "</", name) {
        return None;
    }
    let head = text.get(open..)?;
    let attributes_start = 1 + name.len();
    let end = attributes_start + tag_end(head.as_bytes().get(attributes_start..)?).ok()?;
    Some(Region {
        attributes: head.get(attributes_start..end)?,
        content: head.get(end + 1..)?,
    })
}

fn last_tag(text: &str, prefix: &str, name: &str) -> Option<usize> {
    text.rmatch_indices(prefix)
        .map(|(position, _)| position)
        .find(|position| is_word_at(text.as_bytes(), position + prefix.len(), name))
}

/// Whether the word `name` starts at `position`, in any case.
fn is_word_at(bytes: &[u8], position: usize, name: &str) -> bool {
    let end = position + name.len();
    bytes
        .get(position..end)
        .is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes()))
        && !bytes
            .get(end)
            .is_some_and(|byte| is_word(char::from(*byte)))
}

/// The value of `lang` in the attributes of a `<style>` tag, in lower case.
fn style_language(attributes: &str) -> String {
    for (position, _) in attributes.char_indices() {
        let is_word_start = !attributes
            .get(..position)
            .is_some_and(|before| before.ends_with(is_word));
        if !is_word_start || !is_prefix_ignoring_case(&attributes[position..], "lang") {
            continue;
        }
        let Some(value) = attributes[position + 4..].trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let value = value.strip_prefix(['"', '\'']).unwrap_or(value);
        let end = value
            .find(|character| !is_word(character))
            .unwrap_or(value.len());
        if end > 0 {
            return value[..end].to_ascii_lowercase();
        }
    }
    String::new()
}

fn is_prefix_ignoring_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// Finds the `>` that ends a tag, skipping quoted attribute values. Fails with the position at
/// which the tag turned out to be incomplete.
fn tag_end(bytes: &[u8]) -> Result<usize, usize> {
    let mut position = 0;
    while let Some(byte) = bytes.get(position) {
        match byte {
            b'>' => return Ok(position),
            b'"' | b'\'' => {
                let length = bytes
                    .get(position + 1..)
                    .and_then(|rest| rest.iter().position(|other| other == byte))
                    .ok_or(position)?;
                position += length + 2;
            }
            _ => position += 1,
        }
    }
    Err(position)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    /// `None` for an attribute without `=`.
    pub value: Option<String>,
}

/// Reads the attributes in the text between a tag's name and its end.
pub fn parse_attributes(text: &str) -> Vec<Attribute> {
    let is_name = |character: char| {
        !character.is_whitespace() && !matches!(character, '=' | '/' | '>' | '"' | '\'')
    };
    let mut attributes = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(is_name) {
        rest = &rest[start..];
        let name_end = rest
            .find(|character| !is_name(character))
            .unwrap_or(rest.len());
        let (name, after_name) = rest.split_at(name_end);
        let value = after_name
            .trim_start()
            .strip_prefix('=')
            .and_then(|value| attribute_value(value.trim_start()));
        let (value, tail) = match value {
            Some((value, tail)) => (Some(value.to_string()), tail),
            None => (None, after_name),
        };
        attributes.push(Attribute {
            name: name.to_string(),
            value,
        });
        rest = tail;
    }
    attributes
}

/// Splits `text` into the attribute value at its start and what follows it.
fn attribute_value(text: &str) -> Option<(&str, &str)> {
    for quote in ['"', '\''] {
        if let Some(value) = text.strip_prefix(quote) {
            return value.split_once(quote);
        }
    }
    let end = text
        .find(|character: char| character.is_whitespace() || matches!(character, '"' | '\'' | '>'))
        .unwrap_or(text.len());
    (end > 0).then(|| text.split_at(end))
}

/// An element in a text, in byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagRange {
    pub name: String,
    /// The start tag, from `<` to `>`.
    pub range: Range<usize>,
    pub attributes: Vec<Attribute>,
    pub self_closing: bool,
    /// The name in the matching end tag.
    pub closing_name: Option<Range<usize>>,
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const RAW_TEXT_ELEMENTS: &[&str] = &["script", "style", "textarea", "title"];

struct OpenTag {
    /// In lower case.
    name: String,
    name_range: Range<usize>,
    range: Range<usize>,
    self_closing: bool,
    closing_name: Option<Range<usize>>,
}

/// The innermost element whose start tag, content or end tag contains `position`.
pub fn enclosing_tag(text: &str, position: usize) -> Option<TagRange> {
    let mut search = TagSearch {
        position,
        stack: Vec::new(),
        open_by_name: HashMap::new(),
        best: None,
    };
    let mut tags = TagScanner::new(text);
    while let Some(tag) = tags.next_tag() {
        if tag.is_closing {
            search.close(&tag);
            continue;
        }
        let is_past = tag.range.start > position
            && search
                .stack
                .first()
                .is_none_or(|outermost| outermost.range.start > position);
        if is_past {
            break;
        }
        let name = text.get(tag.name_range.clone())?.to_ascii_lowercase();
        let end = tag.range.end;
        let is_void = tag.self_closing || VOID_ELEMENTS.contains(&name.as_str());
        let raw_text_name = RAW_TEXT_ELEMENTS
            .iter()
            .position(|raw_name| *raw_name == name);
        let open = OpenTag {
            name,
            name_range: tag.name_range,
            range: tag.range,
            self_closing: tag.self_closing,
            closing_name: None,
        };
        if is_void {
            search.finish(open, end);
            continue;
        }
        search.open(open);
        if let Some(raw_text_name) = raw_text_name {
            tags.skip_raw_text(raw_text_name);
        }
    }
    while let Some(open) = search.stack.pop() {
        search.finish(open, text.len());
    }

    let best = search.best?;
    let attributes_end = best.range.end - if best.self_closing { 2 } else { 1 };
    Some(TagRange {
        name: text.get(best.name_range.clone())?.to_string(),
        attributes: parse_attributes(text.get(best.name_range.end..attributes_end)?),
        range: best.range,
        self_closing: best.self_closing,
        closing_name: best.closing_name,
    })
}

struct TagSearch {
    position: usize,
    stack: Vec<OpenTag>,
    /// Positions in `stack`, which avoids searching it for every end tag.
    open_by_name: HashMap<String, Vec<usize>>,
    best: Option<OpenTag>,
}

impl TagSearch {
    fn open(&mut self, tag: OpenTag) {
        self.open_by_name
            .entry(tag.name.clone())
            .or_default()
            .push(self.stack.len());
        self.stack.push(tag);
    }

    fn close(&mut self, tag: &Tag) {
        let Some(index) = self
            .open_by_name
            .get(&tag.lowercase_name)
            .and_then(|positions| positions.last())
            .copied()
        else {
            return;
        };
        while self.stack.len() > index
            && let Some(mut open) = self.stack.pop()
        {
            if let Some(positions) = self.open_by_name.get_mut(&open.name) {
                positions.pop();
            }
            if self.stack.len() == index {
                open.closing_name = Some(tag.name_range.clone());
                self.finish(open, tag.range.end);
            } else {
                // An element that is not closed ends where its parent does.
                self.finish(open, tag.range.start);
            }
        }
    }

    fn finish(&mut self, tag: OpenTag, end: usize) {
        let is_better = self
            .best
            .as_ref()
            .is_none_or(|best| tag.range.start > best.range.start);
        if tag.range.start <= self.position && self.position <= end && is_better {
            self.best = Some(tag);
        }
    }
}

struct Tag {
    lowercase_name: String,
    is_closing: bool,
    name_range: Range<usize>,
    range: Range<usize>,
    self_closing: bool,
}

/// Finds tags outside of comments. Searches that fail are remembered, to stay fast on text full
/// of incomplete tags.
struct TagScanner<'a> {
    text: &'a str,
    position: usize,
    /// For each byte, whether a tag that reaches it outside of quotes is known to be incomplete.
    incomplete: Vec<bool>,
    has_no_comment_end: bool,
    has_no_raw_text_end: [bool; RAW_TEXT_ELEMENTS.len()],
}

impl<'a> TagScanner<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            position: 0,
            incomplete: Vec::new(),
            has_no_comment_end: false,
            has_no_raw_text_end: Default::default(),
        }
    }

    fn next_tag(&mut self) -> Option<Tag> {
        let text = self.text;
        loop {
            let start = self.position + text.get(self.position..)?.find('<')?;
            let rest = &text[start..];
            self.position = start + 1;
            if let Some(comment) = rest.strip_prefix("<!--") {
                if !self.has_no_comment_end {
                    match comment.find("-->") {
                        Some(length) => self.position = start + 4 + length + 3,
                        None => self.has_no_comment_end = true,
                    }
                }
                continue;
            }
            let is_closing = rest[1..].starts_with('/');
            let name_start = start + 1 + usize::from(is_closing);
            let after_start = &text[name_start..];
            if !after_start.starts_with(|character: char| character.is_ascii_alphabetic()) {
                continue;
            }
            let name_length = after_start
                .find(|character| !is_word(character) && !matches!(character, ':' | '.' | '-'))
                .unwrap_or(after_start.len());
            let name_end = name_start + name_length;
            let Some(end) = self.tag_end(name_end) else {
                continue;
            };
            self.position = end + 1;
            return Some(Tag {
                lowercase_name: text[name_start..name_end].to_ascii_lowercase(),
                is_closing,
                name_range: name_start..name_end,
                range: start..end + 1,
                self_closing: end > name_end && text[..end].ends_with('/'),
            });
        }
    }

    fn tag_end(&mut self, start: usize) -> Option<usize> {
        let bytes = self.text.as_bytes();
        let mut position = start;
        let end = loop {
            if self.incomplete.get(position) == Some(&true) {
                break None;
            }
            match bytes.get(position) {
                Some(b'>') => break Some(position),
                Some(quote @ (b'"' | b'\'')) => {
                    let rest = &bytes[position + 1..];
                    match rest.iter().position(|byte| byte == quote) {
                        Some(length) => position += length + 2,
                        None => break None,
                    }
                }
                Some(_) => position += 1,
                None => break None,
            }
        };
        if end.is_none() {
            self.incomplete.resize(bytes.len() + 1, false);
            let mut marked = start;
            while marked <= position {
                self.incomplete[marked] = true;
                match bytes.get(marked) {
                    Some(quote @ (b'"' | b'\'')) if marked < position => {
                        let rest = &bytes[marked + 1..];
                        marked += rest.iter().position(|byte| byte == quote).unwrap_or(0) + 2;
                    }
                    _ => marked += 1,
                }
            }
        }
        end
    }

    /// Moves to the end tag of a raw text element, or not at all if there is none.
    fn skip_raw_text(&mut self, name_index: usize) {
        let (Some(name), Some(has_no_end)) = (
            RAW_TEXT_ELEMENTS.get(name_index),
            self.has_no_raw_text_end.get_mut(name_index),
        ) else {
            return;
        };
        if *has_no_end {
            return;
        }
        let end = self.text[self.position..]
            .match_indices("</")
            .map(|(offset, _)| self.position + offset)
            .find(|end| is_word_at(self.text.as_bytes(), end + 2, name));
        match end {
            Some(end) => self.position = end,
            None => *has_no_end = true,
        }
    }
}

/// Replaces the bytes of `range` with `new_text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range<usize>,
    pub new_text: String,
}

/// The edits that apply `abbreviation` to `tag`: a name renames the element, `.class` adds
/// classes, `#id` and `[attribute=value]` set attributes. All ranges refer to the text `tag` was
/// found in. Fails when the abbreviation is not a single element.
///
/// What a snippet such as `a` = `a[href]` adds on its own does not replace an attribute of `tag`.
pub fn update_tag_edits(tag: &TagRange, abbreviation: &str) -> Result<Vec<TextEdit>, Error> {
    let abbreviation = abbreviation.trim();
    if abbreviation.is_empty() || has_operator(abbreviation) {
        return Err(Error::Invalid);
    }
    let html = markup::expand_element(abbreviation)?.text_without_placeholders();
    let mut tags = TagScanner::new(&html);
    let element = tags
        .next_tag()
        .filter(|element| element.range.start == 0 && !element.is_closing)
        .ok_or(Error::Invalid)?;
    let attributes_end = element.range.end - if element.self_closing { 2 } else { 1 };
    let new_attributes = html
        .get(element.name_range.end..attributes_end)
        .map(parse_attributes)
        .unwrap_or_default();

    let name = if abbreviation.starts_with(|character: char| character.is_ascii_alphabetic()) {
        html.get(element.name_range).ok_or(Error::Invalid)?
    } else {
        &tag.name
    };
    let explicit_attributes = abbreviation
        .split_once('[')
        .map(|(_, attributes)| attributes.to_lowercase())
        .unwrap_or_default();
    let mut attributes = tag.attributes.clone();
    for attribute in new_attributes {
        let attribute_name = attribute.name.to_lowercase();
        let existing = attributes
            .iter_mut()
            .find(|existing| existing.name.to_lowercase() == attribute_name);
        match existing {
            None => attributes.push(attribute),
            Some(Attribute {
                value: Some(classes),
                ..
            }) if attribute_name == "class" && !classes.is_empty() => {
                let mut names = classes.split_whitespace().collect::<Vec<_>>();
                let added = attribute.value.unwrap_or_default();
                for name in added.split_whitespace() {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                *classes = names.join(" ");
            }
            Some(existing) => {
                if matches!(attribute_name.as_str(), "id" | "class")
                    || explicit_attributes.contains(&attribute_name)
                {
                    existing.value = attribute.value;
                }
            }
        }
    }

    let mut new_text = format!("<{name}");
    for attribute in &attributes {
        new_text.push(' ');
        new_text.push_str(&attribute.name);
        if let Some(value) = &attribute.value {
            if value.contains('"') && !value.contains('\'') {
                new_text.push_str(&format!("='{value}'"));
            } else {
                let value = value.replace('"', "&quot;");
                new_text.push_str(&format!("=\"{value}\""));
            }
        }
    }
    new_text.push_str(if tag.self_closing { " />" } else { ">" });

    let mut edits = vec![TextEdit {
        range: tag.range.clone(),
        new_text,
    }];
    if let Some(closing_name) = &tag.closing_name
        && name != tag.name
    {
        edits.push(TextEdit {
            range: closing_name.clone(),
            new_text: name.to_string(),
        });
    }
    Ok(edits)
}

/// Whether there is an operator for more than one element, or text, outside of `[…]`.
fn has_operator(abbreviation: &str) -> bool {
    let mut rest = abbreviation;
    while let Some(position) = rest.find(['[', '>', '+', '^', '*', '{']) {
        let after = &rest[position + 1..];
        if !rest[position..].starts_with('[') {
            return true;
        }
        rest = match after.find(']') {
            Some(end) => &after[end + 1..],
            None => after,
        };
    }
    false
}
