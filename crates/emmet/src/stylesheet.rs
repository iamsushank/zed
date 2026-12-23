use crate::{
    Error, Expansion, MAX_NESTING, Output, Scanner, is_space, is_word, parse_integer,
    snippets::STYLESHEET_SNIPPETS,
};
use std::sync::LazyLock;

const GLOBAL_KEYWORDS: &[&str] = &["auto", "inherit", "unset", "none"];

const UNITLESS_PROPERTIES: &[&str] = &[
    "z-index",
    "line-height",
    "opacity",
    "font-weight",
    "zoom",
    "flex",
    "flex-grow",
    "flex-shrink",
];

const GRADIENT_NAME: &str = "lg";

/// `terminator` is what ends a declaration.
pub(crate) fn expand(abbreviation: &str, terminator: &str) -> Result<Expansion, Error> {
    let tokens = tokenize(abbreviation, false)?;
    let mut properties = Parser::new(&tokens, false).properties()?;
    let mut output = Output::default();
    for (index, property) in properties.iter_mut().enumerate() {
        resolve_property(property, &SNIPPETS);
        if index > 0 {
            output.push_newline(0)?;
        }
        write_property(property, terminator, &mut output)?;
    }
    Ok(output.expansion)
}

/// Where a token was written. Tokens made up later have none, and two of those count as adjacent.
type Position = Option<usize>;

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    start: Position,
    end: Position,
}

#[derive(Clone, Debug)]
enum TokenKind {
    Literal(String),
    CustomProperty(String),
    Number {
        value: f64,
        is_float: bool,
        unit: String,
    },
    Color {
        red: u8,
        green: u8,
        blue: u8,
        alpha: f64,
    },
    /// Without its quotes.
    String {
        value: String,
        quote: char,
    },
    Field {
        index: usize,
        name: String,
    },
    Function {
        name: String,
        arguments: Vec<Value>,
    },
    Bracket {
        open: bool,
    },
    Operator(char),
    WhiteSpace,
}

/// Tokens separated by spaces. Commas separate values.
type Value = Vec<Token>;

impl Token {
    fn synthetic(kind: TokenKind) -> Self {
        Self {
            kind,
            start: None,
            end: None,
        }
    }

    fn literal(text: impl Into<String>) -> Self {
        Self::synthetic(TokenKind::Literal(text.into()))
    }

    fn field(index: usize, name: impl Into<String>) -> Self {
        Self::synthetic(TokenKind::Field {
            index,
            name: name.into(),
        })
    }
}

/// `is_value` reads the value of a snippet, where words may contain digits and dashes.
fn tokenize(source: &str, is_value: bool) -> Result<Vec<Token>, Error> {
    let mut scanner = Scanner::new(source);
    let mut depth = 0usize;
    let mut tokens = Vec::new();
    while !scanner.is_at_end() {
        let start = scanner.position;
        let kind = next_token(&mut scanner, depth == 0 && !is_value)?.ok_or(Error::Invalid)?;
        if let TokenKind::Bracket { open } = kind {
            if open {
                if depth == 0 {
                    merge_function_name(&scanner, &mut tokens);
                }
                depth += 1;
            } else {
                depth = depth.checked_sub(1).ok_or(Error::Invalid)?;
            }
        }
        // A dash right after a color or a number without unit separates values; it is not a sign.
        let expects_operator = match &kind {
            TokenKind::Color { .. } => true,
            TokenKind::Number { unit, .. } => unit.is_empty(),
            _ => false,
        };
        tokens.push(Token {
            kind,
            start: Some(start),
            end: Some(scanner.position),
        });
        if expects_operator {
            let start = scanner.position;
            if let Some(operator) = operator(&mut scanner) {
                tokens.push(Token {
                    kind: operator,
                    start: Some(start),
                    end: Some(scanner.position),
                });
            }
        }
    }
    Ok(tokens)
}

/// Joins the tokens of a function name with digits, such as `scale3d(`.
fn merge_function_name(scanner: &Scanner, tokens: &mut Vec<Token>) {
    let mut start = None;
    let mut end = None;
    while let Some(token) = tokens
        .pop_if(|token| matches!(token.kind, TokenKind::Literal(_) | TokenKind::Number { .. }))
    {
        start = token.start;
        end = end.or(token.end);
    }
    if let (Some(name_start), Some(name_end)) = (start, end) {
        tokens.push(Token {
            kind: TokenKind::Literal(scanner.text(name_start..name_end)),
            start,
            end,
        });
    }
}

fn next_token(scanner: &mut Scanner, is_short: bool) -> Result<Option<TokenKind>, Error> {
    if let Some((index, name)) = scanner.eat_field()? {
        // Variables have no meaning in stylesheets.
        let index = index.ok_or(Error::Invalid)?;
        return Ok(Some(TokenKind::Field { index, name }));
    }

    let start = scanner.position;
    if scanner.eat('-') && scanner.eat('-') {
        scanner.eat_while(is_keyword);
        return Ok(Some(TokenKind::CustomProperty(
            scanner.text(start..scanner.position),
        )));
    }
    scanner.position = start;

    if let Some(number) = eat_number(scanner) {
        let unit_start = scanner.position;
        if !scanner.eat('%') {
            scanner.eat_while(is_alpha_word);
        }
        // The original writes numbers this large in exponential notation.
        const MAX_NUMBER: f64 = 1e21;
        let value = number.parse::<f64>().map_err(|_| Error::Invalid)?;
        if value.abs() >= MAX_NUMBER {
            return Err(Error::TooLarge);
        }
        return Ok(Some(TokenKind::Number {
            value,
            is_float: number.contains('.'),
            unit: scanner.text(unit_start..scanner.position),
        }));
    }
    if scanner.eat('#') {
        return Ok(Some(
            color(scanner).unwrap_or_else(|| TokenKind::Literal("#".to_string())),
        ));
    }

    let Some(character) = scanner.peek() else {
        return Ok(None);
    };
    if matches!(character, '\'' | '"') {
        scanner.position += 1;
        let value_start = scanner.position;
        scanner.eat_while(|next| next != character);
        let value = scanner.text(value_start..scanner.position);
        scanner.eat(character);
        return Ok(Some(TokenKind::String {
            value,
            quote: character,
        }));
    }
    if matches!(character, '(' | ')') {
        scanner.position += 1;
        return Ok(Some(TokenKind::Bracket {
            open: character == '(',
        }));
    }
    if let Some(operator) = operator(scanner) {
        return Ok(Some(operator));
    }
    if scanner.eat_while(is_space) {
        return Ok(Some(TokenKind::WhiteSpace));
    }
    Ok(literal(scanner, is_short))
}

fn operator(scanner: &mut Scanner) -> Option<TokenKind> {
    let operator = scanner
        .peek()
        .filter(|character| matches!(character, '+' | '!' | ',' | ':' | '-'))?;
    scanner.position += 1;
    Some(TokenKind::Operator(operator))
}

/// `is_short` ends a word at the first digit or dash, so that `m10` is a name and a number.
fn literal(scanner: &mut Scanner, is_short: bool) -> Option<TokenKind> {
    let start = scanner.position;
    if scanner.eat_if(|character| matches!(character, '@' | '$')) {
        if start > 0 {
            scanner.eat_while(is_keyword);
        } else {
            scanner.eat_while(is_literal);
        }
    } else if scanner.eat_if(is_alpha_word) {
        if is_short {
            scanner.eat_while(is_literal);
        } else {
            scanner.eat_while(is_keyword);
        }
    } else {
        scanner.eat('.');
        scanner.eat_while(is_literal);
    }
    (scanner.position != start).then(|| TokenKind::Literal(scanner.text(start..scanner.position)))
}

fn eat_number(scanner: &mut Scanner) -> Option<String> {
    let is_digit = |character: char| character.is_ascii_digit();
    let start = scanner.position;
    scanner.eat('-');
    let has_integer = scanner.eat_while(is_digit);
    let has_fraction = scanner.eat('.') && scanner.eat_while(is_digit);
    if !has_integer && !has_fraction {
        scanner.position = start;
        return None;
    }
    Some(scanner.text(start..scanner.position))
}

/// Reads what follows `#`: `abc`, `0`, `fff.5`, `t` for transparent, or nothing at the end.
fn color(scanner: &mut Scanner) -> Option<TokenKind> {
    let start = scanner.position;
    scanner.eat_while(|character| character.is_ascii_hexdigit());
    let digits = scanner.text(start..scanner.position);
    let is_transparent = digits.is_empty() && scanner.eat('t');
    let alpha = color_alpha(scanner);
    if digits.is_empty() && !is_transparent && alpha.is_none() && !scanner.is_at_end() {
        return None;
    }
    let default_alpha = if is_transparent { 0.0 } else { 1.0 };
    let digit = |index: usize| {
        digits
            .chars()
            .nth(index)
            .and_then(|digit| digit.to_digit(16))
            .unwrap_or(0) as u8
    };
    let pair = |first: usize, second: usize| digit(first) * 16 + digit(second);
    let (red, green, blue) = match digits.len() {
        0 => (0, 0, 0),
        1 => (pair(0, 0), pair(0, 0), pair(0, 0)),
        2 => (pair(0, 1), pair(0, 1), pair(0, 1)),
        3 => (pair(0, 0), pair(1, 1), pair(2, 2)),
        length => (pair(0, 1), pair(2, 3), pair(4 % length, 5 % length)),
    };
    Some(TokenKind::Color {
        red,
        green,
        blue,
        alpha: alpha.unwrap_or(default_alpha),
    })
}

fn color_alpha(scanner: &mut Scanner) -> Option<f64> {
    let start = scanner.position;
    if !scanner.eat('.') {
        return None;
    }
    if scanner.eat_while(|character| character.is_ascii_digit()) {
        scanner.text(start..scanner.position).parse().ok()
    } else {
        Some(1.0)
    }
}

fn is_alpha_word(character: char) -> bool {
    character == '_' || character.is_ascii_alphabetic()
}

fn is_keyword(character: char) -> bool {
    is_word(character) || character == '-'
}

fn is_literal(character: char) -> bool {
    is_alpha_word(character) || matches!(character, '%' | '/')
}

#[derive(Debug, Default)]
struct Property {
    name: Option<String>,
    values: Vec<Value>,
    important: bool,
}

struct Parser<'a> {
    tokens: &'a [Token],
    position: usize,
    is_value: bool,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token], is_value: bool) -> Self {
        Self {
            tokens,
            position: 0,
            is_value,
        }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.position)
    }

    fn eat_if(&mut self, test: impl Fn(&TokenKind) -> bool) -> bool {
        let matches = self.peek().is_some_and(|token| test(&token.kind));
        if matches {
            self.position += 1;
        }
        matches
    }

    fn eat_operator(&mut self, expected: char) -> bool {
        self.eat_if(|kind| matches!(kind, TokenKind::Operator(operator) if *operator == expected))
    }

    fn properties(&mut self) -> Result<Vec<Property>, Error> {
        let mut result = Vec::new();
        while self.peek().is_some() {
            if let Some(property) = self.property()? {
                result.push(property);
            } else if !self.eat_operator('+') {
                return Err(Error::Invalid);
            }
        }
        Ok(result)
    }

    fn property(&mut self) -> Result<Option<Property>, Error> {
        let mut property = Property::default();
        if self.is_value {
            self.eat_if(|kind| matches!(kind, TokenKind::WhiteSpace));
        } else if let Some(TokenKind::Literal(name)) = self.peek().map(|token| &token.kind) {
            let is_function = self
                .tokens
                .get(self.position + 1)
                .is_some_and(|token| matches!(token.kind, TokenKind::Bracket { .. }));
            if !is_function {
                self.position += 1;
                property.name = Some(name.clone());
                self.eat_if(is_value_delimiter);
            }
        }
        while self.peek().is_some() {
            if self.eat_operator('!') {
                property.important = true;
            } else if let Some(value) = self.value(self.is_value, 0)? {
                property.values.push(value);
            } else if !self.eat_operator(',') {
                break;
            }
        }
        let is_empty = property.name.is_none() && property.values.is_empty() && !property.important;
        Ok((!is_empty).then_some(property))
    }

    fn value(&mut self, skips_space: bool, depth: usize) -> Result<Option<Value>, Error> {
        if depth > MAX_NESTING {
            return Err(Error::TooLarge);
        }
        let mut result = Vec::new();
        while let Some(token) = self.peek() {
            match &token.kind {
                TokenKind::Literal(name) => {
                    self.position += 1;
                    result.push(match self.arguments(depth)? {
                        Some(arguments) => Token::synthetic(TokenKind::Function {
                            name: name.clone(),
                            arguments,
                        }),
                        None => token.clone(),
                    });
                }
                TokenKind::CustomProperty(_)
                | TokenKind::Number { .. }
                | TokenKind::Color { .. }
                | TokenKind::String { .. }
                | TokenKind::Field { .. } => {
                    self.position += 1;
                    result.push(token.clone());
                }
                kind if is_value_delimiter(kind)
                    || (skips_space && matches!(kind, TokenKind::WhiteSpace)) =>
                {
                    self.position += 1;
                }
                _ => break,
            }
        }
        Ok((!result.is_empty()).then_some(result))
    }

    fn arguments(&mut self, depth: usize) -> Result<Option<Vec<Value>>, Error> {
        if !self.eat_if(|kind| matches!(kind, TokenKind::Bracket { open: true })) {
            return Ok(None);
        }
        let mut arguments = Vec::new();
        while self.peek().is_some()
            && !self.eat_if(|kind| matches!(kind, TokenKind::Bracket { open: false }))
        {
            if let Some(value) = self.value(true, depth + 1)? {
                arguments.push(value);
            } else if !self.eat_operator(',') {
                return Err(Error::Invalid);
            }
        }
        Ok(Some(arguments))
    }
}

fn is_value_delimiter(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Operator(':' | '-'))
}

struct Snippet {
    key: &'static str,
    kind: SnippetKind,
}

enum SnippetKind {
    Raw(&'static str),
    Property {
        name: &'static str,
        /// The alternatives; the first is the default.
        values: Vec<Vec<Value>>,
        keywords: Vec<(String, Token)>,
        /// Snippets for more specific properties, such as `background-size` for `background`.
        dependencies: Vec<usize>,
    },
}

static SNIPPETS: LazyLock<Vec<Snippet>> = LazyLock::new(|| {
    let mut snippets = STYLESHEET_SNIPPETS
        .iter()
        .flat_map(|(keys, text)| keys.split('|').map(move |key| parse_snippet(key, text)))
        .collect::<Vec<_>>();
    snippets.sort_by_key(|snippet| snippet.key);

    let mut stack: Vec<(usize, &'static str)> = Vec::new();
    for index in 0..snippets.len() {
        let Some(SnippetKind::Property { name, .. }) =
            snippets.get(index).map(|snippet| &snippet.kind)
        else {
            continue;
        };
        let name = *name;
        while let Some((parent, parent_name)) = stack.last().copied() {
            let is_nested = name
                .strip_prefix(parent_name)
                .is_some_and(|rest| rest.starts_with('-'));
            if is_nested {
                if let Some(Snippet {
                    kind: SnippetKind::Property { dependencies, .. },
                    ..
                }) = snippets.get_mut(parent)
                {
                    dependencies.push(index);
                }
                break;
            }
            stack.pop();
        }
        stack.push((index, name));
    }
    snippets
});

fn parse_snippet(key: &'static str, text: &'static str) -> Snippet {
    let Some((name, alternatives)) = split_property(text) else {
        return Snippet {
            key,
            kind: SnippetKind::Raw(text),
        };
    };
    let values = alternatives
        .iter()
        .flat_map(|alternatives| alternatives.split('|'))
        .filter_map(|alternative| {
            let tokens = tokenize(alternative.trim(), true).ok()?;
            let properties = Parser::new(&tokens, true).properties().ok()?;
            Some(properties.into_iter().next()?.values)
        })
        .collect::<Vec<_>>();
    let mut keywords: Vec<(String, Token)> = Vec::new();
    for token in values.iter().flatten().flatten() {
        let (keyword, token) = match &token.kind {
            TokenKind::Literal(value) => (value.as_str(), token.clone()),
            TokenKind::Function { name, .. } => (name.as_str(), token.clone()),
            TokenKind::Field { name, .. } if !name.trim().is_empty() => {
                (name.trim(), Token::literal(name.trim()))
            }
            _ => continue,
        };
        match keywords.iter_mut().find(|(name, _)| name == keyword) {
            Some((_, existing)) => *existing = token,
            None => keywords.push((keyword.to_string(), token)),
        }
    }
    Snippet {
        key,
        kind: SnippetKind::Property {
            name,
            values,
            keywords,
            dependencies: Vec::new(),
        },
    }
}

/// Splits `property:values`; anything else is plain text.
fn split_property(text: &'static str) -> Option<(&'static str, Option<&'static str>)> {
    let name_end = text
        .find(|character: char| !character.is_ascii_lowercase() && character != '-')
        .unwrap_or(text.len());
    let (name, rest) = text.split_at(name_end);
    if name.is_empty() {
        return None;
    }
    if rest.is_empty() {
        return Some((name, None));
    }
    let values = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .trim_end_matches(';');
    (!values.is_empty() && !values.contains(['\n', '\r', ';'])).then_some((name, Some(values)))
}

fn resolve_property(property: &mut Property, snippets: &[Snippet]) {
    if !resolve_gradient(property)
        && let Some(name) = &property.name
        && let Some(snippet) = best_match(name, snippets.iter(), |snippet| snippet.key, true)
    {
        match &snippet.kind {
            SnippetKind::Raw(text) => fill_snippet(property, text),
            SnippetKind::Property { name, values, .. } => {
                apply_snippet(property, snippet, name, values, snippets)
            }
        }
    }

    let Some(name) = &property.name else {
        return;
    };
    let is_unitless = UNITLESS_PROPERTIES.contains(&name.as_str());
    for token in property.values.iter_mut().flatten() {
        if let TokenKind::Number {
            value,
            is_float,
            unit,
        } = &mut token.kind
        {
            let resolved = match unit.as_str() {
                "e" => "em",
                "p" => "%",
                "x" => "ex",
                "r" => "rem",
                "" if *value != 0.0 && !is_unitless => {
                    if *is_float {
                        "em"
                    } else {
                        "px"
                    }
                }
                _ => continue,
            };
            *unit = resolved.to_string();
        }
    }
}

fn resolve_gradient(property: &mut Property) -> bool {
    let arguments = match property.values.as_mut_slice() {
        [value] => match value.as_mut_slice() {
            [
                Token {
                    kind: TokenKind::Function { name, arguments },
                    ..
                },
            ] if name == GRADIENT_NAME => Some(std::mem::take(arguments)),
            _ => None,
        },
        _ => None,
    };
    let arguments = match arguments {
        Some(arguments) => arguments,
        None if property.name.as_deref() == Some(GRADIENT_NAME) => {
            vec![vec![Token::field(0, "")]]
        }
        None => return false,
    };
    property.name = Some("background-image".to_string());
    property.values = vec![vec![Token::synthetic(TokenKind::Function {
        name: "linear-gradient".to_string(),
        arguments,
    })]];
    true
}

/// Leaves `property` alone when part of its name matches neither the snippet nor a keyword.
fn apply_snippet(
    property: &mut Property,
    snippet: &Snippet,
    name: &str,
    values: &[Vec<Value>],
    snippets: &[Snippet],
) {
    let unmatched = unmatched_part(property.name.as_deref().unwrap_or_default(), snippet.key);
    if !unmatched.is_empty() {
        if !property.values.is_empty() {
            return;
        }
        let Some(keyword) = resolve_keyword(unmatched, snippet, snippets) else {
            return;
        };
        property.values.push(vec![keyword]);
    }
    property.name = Some(name.to_string());
    if !property.values.is_empty() {
        for token in property.values.iter_mut().flatten() {
            resolve_token(token, snippet, snippets);
        }
    } else if let Some(default) = values.first() {
        // A default is only worth selecting when there are others to choose from.
        property.values = if values.len() == 1 || default.iter().any(has_field) {
            default.clone()
        } else {
            default
                .iter()
                .map(|value| wrap_with_fields(value, &mut 1))
                .collect()
        };
    }
}

fn resolve_token(token: &mut Token, snippet: &Snippet, snippets: &[Snippet]) {
    match &mut token.kind {
        TokenKind::Literal(text) => {
            if let Some(keyword) = resolve_keyword(text, snippet, snippets) {
                *token = keyword;
            }
        }
        TokenKind::Function { name, arguments } => {
            if let Some(Token {
                kind:
                    TokenKind::Function {
                        name: keyword,
                        arguments: defaults,
                    },
                ..
            }) = resolve_keyword(name, snippet, snippets)
            {
                *name = keyword;
                arguments.extend(defaults.into_iter().skip(arguments.len()));
            }
        }
        _ => {}
    }
}

fn resolve_keyword(keyword: &str, snippet: &Snippet, snippets: &[Snippet]) -> Option<Token> {
    if let SnippetKind::Property {
        keywords,
        dependencies,
        ..
    } = &snippet.kind
    {
        let find = |keywords: &[(String, Token)]| {
            best_match(keyword, keywords.iter(), |(name, _)| name, false)
                .map(|(_, token)| token.clone())
        };
        if let Some(token) = find(keywords) {
            return Some(token);
        }
        for dependency in dependencies {
            if let Some(SnippetKind::Property { keywords, .. }) =
                snippets.get(*dependency).map(|snippet| &snippet.kind)
                && let Some(token) = find(keywords)
            {
                return Some(token);
            }
        }
    }
    best_match(keyword, GLOBAL_KEYWORDS.iter(), |name| name, false)
        .map(|name| Token::literal(*name))
}

/// Turns a plain text snippet into tokens, with the values of `property` in place of its first
/// tab stops.
fn fill_snippet(property: &mut Property, text: &str) {
    let mut input = property
        .values
        .first_mut()
        .map(std::mem::take)
        .unwrap_or_default()
        .into_iter();
    let mut value = Vec::new();
    let mut text_start = 0;
    let mut offset = 0;
    while let Some(position) = text.get(offset..).and_then(|rest| rest.find("${")) {
        let start = offset + position;
        let Some((index, name, end)) = parse_snippet_field(text, start) else {
            offset = start + 2;
            continue;
        };
        if start > text_start {
            value.push(Token::literal(&text[text_start..start]));
        }
        value.push(input.next().unwrap_or_else(|| Token::field(index, name)));
        text_start = end;
        offset = end;
    }
    if text_start < text.len() {
        value.push(Token::literal(&text[text_start..]));
    }
    property.name = None;
    property.values = vec![value];
}

fn parse_snippet_field(text: &str, start: usize) -> Option<(usize, &str, usize)> {
    let content_start = start + 2;
    let end = content_start + text.get(content_start..)?.find('}')?;
    let content = text.get(content_start..end)?;
    let (index, name) = content.split_once(':').unwrap_or((content, ""));
    Some((parse_integer(index).ok()? as usize, name, end + 1))
}

fn has_field(value: &Value) -> bool {
    value.iter().any(|token| match &token.kind {
        TokenKind::Field { .. } => true,
        TokenKind::Function { arguments, .. } => arguments.iter().any(has_field),
        _ => false,
    })
}

fn wrap_with_fields(value: &Value, next_index: &mut usize) -> Value {
    let mut result = Vec::new();
    for token in value {
        let text = match &token.kind {
            TokenKind::Literal(text) => text.clone(),
            TokenKind::Number { value, unit, .. } => format!("{value}{unit}"),
            TokenKind::Color { .. } => color_text(&token.kind),
            TokenKind::String { value, quote } => format!("{quote}{value}{quote}"),
            TokenKind::Function { name, .. } => name.clone(),
            _ => {
                result.push(token.clone());
                continue;
            }
        };
        result.push(Token::field(*next_index, text));
        *next_index += 1;
        if let TokenKind::Function { arguments, .. } = &token.kind {
            result.push(Token::literal("("));
            for (index, argument) in arguments.iter().enumerate() {
                if index > 0 {
                    result.push(Token::literal(", "));
                }
                result.extend(wrap_with_fields(argument, next_index));
            }
            result.push(Token::literal(")"));
        }
    }
    result
}

fn best_match<'a, T>(
    abbreviation: &str,
    items: impl Iterator<Item = &'a T>,
    name: impl Fn(&'a T) -> &'a str,
    allow_partial: bool,
) -> Option<&'a T> {
    let mut best = None;
    let mut best_score = 0.0;
    for item in items {
        let score = score_match(abbreviation, name(item), allow_partial);
        if score == 1.0 {
            return Some(item);
        }
        if score > 0.0 && score >= best_score {
            best_score = score;
            best = Some(item);
        }
    }
    best
}

/// How well the characters of `abbreviation` occur in order in `text`, from 0 to 1. The first
/// characters must be equal. Characters near the start of `text` or right after a dash count
/// more. With `allow_partial`, only the start of `abbreviation` has to occur.
fn score_match(abbreviation: &str, text: &str, allow_partial: bool) -> f64 {
    if abbreviation.eq_ignore_ascii_case(text) {
        return 1.0;
    }
    let abbreviation = abbreviation.as_bytes();
    let text = text.as_bytes();
    let (Some(first), Some(text_first)) = (abbreviation.first(), text.first()) else {
        return 0.0;
    };
    if !first.eq_ignore_ascii_case(text_first)
        || (!allow_partial && abbreviation.len() > text.len())
    {
        return 0.0;
    }
    let shorter = abbreviation.len().min(text.len());
    let longer = abbreviation.len().max(text.len());
    let mut score = longer;
    let mut matched = 1;
    let mut position = 1;
    for (index, byte) in abbreviation.iter().enumerate().skip(1) {
        let mut is_after_dash = false;
        let mut found = false;
        while let Some(text_byte) = text.get(position) {
            if byte.eq_ignore_ascii_case(text_byte) {
                found = true;
                score += longer - if is_after_dash { index } else { position };
                break;
            }
            is_after_dash = *text_byte == b'-';
            position += 1;
        }
        if !found {
            if !allow_partial {
                return 0.0;
            }
            break;
        }
        matched += 1;
    }
    let sum = |count: usize| (count * (count + 1) / 2) as f64;
    let match_ratio = matched as f64 / longer as f64;
    let max_score = sum(longer) - sum(longer - shorter);
    (score as f64 * match_ratio) / max_score
}

/// What is left of `abbreviation` after the characters that occur in order in `key`.
fn unmatched_part<'a>(abbreviation: &'a str, key: &str) -> &'a str {
    let mut rest = key;
    for (index, character) in abbreviation.char_indices() {
        match rest.split_once(character) {
            Some((_, tail)) => rest = tail,
            None => return &abbreviation[index..],
        }
    }
    ""
}

fn write_property(property: &Property, terminator: &str, output: &mut Output) -> Result<(), Error> {
    if let Some(name) = &property.name {
        output.push_lines(name)?;
        output.push(": ")?;
        if property.values.is_empty() {
            output.push_field(0, "")?;
        }
        write_values(&property.values, output)?;
        if property.important {
            output.push(" !important")?;
        }
        output.push(terminator)
    } else {
        for token in property.values.iter().flatten() {
            write_token(token, output)?;
        }
        if property.important {
            if !property.values.is_empty() {
                output.push(" ")?;
            }
            output.push("!important")?;
        }
        Ok(())
    }
}

fn write_values(values: &[Value], output: &mut Output) -> Result<(), Error> {
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            output.push(", ")?;
        }
        let mut previous_end: Option<Position> = None;
        for token in value {
            // A tab stop written right after another token, as in `foo${1}`, stays attached.
            let is_attached =
                matches!(token.kind, TokenKind::Field { .. }) && previous_end == Some(token.start);
            if previous_end.is_some() && !is_attached {
                output.push(" ")?;
            }
            write_token(token, output)?;
            previous_end = Some(token.end);
        }
    }
    Ok(())
}

fn write_token(token: &Token, output: &mut Output) -> Result<(), Error> {
    match &token.kind {
        TokenKind::Literal(text) | TokenKind::CustomProperty(text) => output.push_lines(text),
        TokenKind::Number { value, unit, .. } => {
            output.push(&format_number(*value, 4))?;
            output.push(unit)
        }
        TokenKind::Color { .. } => output.push(&color_text(&token.kind)),
        TokenKind::String { value, quote } => output.push_lines(&format!("{quote}{value}{quote}")),
        TokenKind::Field { index, name } => output.push_field(*index, name),
        TokenKind::Function { name, arguments } => {
            output.push(name)?;
            output.push("(")?;
            write_values(arguments, output)?;
            output.push(")")
        }
        TokenKind::Bracket { .. } | TokenKind::Operator(_) | TokenKind::WhiteSpace => Ok(()),
    }
}

fn color_text(kind: &TokenKind) -> String {
    let TokenKind::Color {
        red,
        green,
        blue,
        alpha,
    } = kind
    else {
        return String::new();
    };
    let channels = [*red, *green, *blue];
    if channels == [0; 3] && *alpha == 0.0 {
        "transparent".to_string()
    } else if *alpha != 1.0 {
        format!("rgba({red}, {green}, {blue}, {})", format_number(*alpha, 8))
    } else if channels.iter().all(|channel| channel % 17 == 0) {
        format!("#{:x}{:x}{:x}", red >> 4, green >> 4, blue >> 4)
    } else {
        format!("#{red:02x}{green:02x}{blue:02x}")
    }
}

/// `number` with at most `digits` decimals. Ties are rounded away from zero, unlike in `format!`.
fn format_number(number: f64, digits: usize) -> String {
    let mut text = format!("{:.digits$}", number.abs());
    // Only a multiple of 1 / 2^(digits + 1) can be exactly halfway.
    let scaled = number.abs() * (1u64 << (digits + 1)) as f64;
    if scaled.fract() == 0.0 && scaled < (1u64 << 53) as f64 {
        let doubled = scaled as u128 * 5u128.pow(digits as u32);
        let rounded = doubled.div_ceil(2);
        let unit = 10u128.pow(digits as u32);
        text = format!("{}.{:0>digits$}", rounded / unit, rounded % unit);
    }
    let text = text.trim_end_matches('0').trim_end_matches('.');
    let sign = if number < 0.0 { "-" } else { "" };
    format!("{sign}{text}")
}
