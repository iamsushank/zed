use crate::{
    Error, MAX_NESTING, MAX_OUTPUT_LENGTH, MAX_REPEAT, MAX_STEPS, Scanner, is_space, is_word,
    parse_integer,
};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ValueToken {
    Text(String),
    Field { index: usize, name: String },
}

pub(crate) type Value = Vec<ValueToken>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ValueType {
    Raw,
    Quoted,
    Expression,
}

#[derive(Clone, Debug)]
pub(crate) struct NodeAttribute {
    /// Empty when the attribute has no name.
    pub(crate) name: String,
    pub(crate) value: Option<Value>,
    pub(crate) boolean: bool,
    pub(crate) implied: bool,
    pub(crate) value_type: ValueType,
    /// Written with a repeated shorthand operator, as in `..name`.
    pub(crate) multiple: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Node {
    /// Empty when the element has no name.
    pub(crate) name: String,
    pub(crate) value: Option<Value>,
    pub(crate) attributes: Option<Vec<NodeAttribute>>,
    pub(crate) children: Vec<Node>,
    /// Which repetition this is, when the element is repeated.
    pub(crate) repetition: Option<u64>,
    pub(crate) self_closing: bool,
}

/// What is left of the limits for one expansion.
pub(crate) struct Budget {
    steps: usize,
    bytes: usize,
}

impl Budget {
    pub(crate) fn new() -> Self {
        Self {
            steps: MAX_STEPS,
            bytes: MAX_OUTPUT_LENGTH,
        }
    }

    fn step(&mut self) -> Result<(), Error> {
        self.steps = self.steps.checked_sub(1).ok_or(Error::TooLarge)?;
        Ok(())
    }

    pub(crate) fn text(&mut self, length: usize) -> Result<(), Error> {
        self.bytes = self.bytes.checked_sub(length).ok_or(Error::TooLarge)?;
        Ok(())
    }
}

pub(crate) fn parse(source: &str, is_jsx: bool, budget: &mut Budget) -> Result<Vec<Node>, Error> {
    let tokens = tokenize(source)?;
    let mut parser = Parser {
        tokens: &tokens,
        position: 0,
        nodes: Vec::new(),
        is_jsx,
    };
    let root = parser.statements(0)?;
    if parser.peek().is_some() {
        return Err(Error::Invalid);
    }
    let mut converter = Converter {
        tokens: &tokens,
        nodes: &parser.nodes,
        repeaters: Vec::new(),
        inserted: false,
        budget,
    };
    converter.group(root, None)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Context {
    Group,
    Attribute,
    Expression,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Operator {
    Child,
    Sibling,
    Climb,
    Class,
    Id,
    Close,
    Equal,
}

#[derive(Clone, Copy, Debug)]
struct Repeater {
    count: u64,
    implicit: bool,
}

#[derive(Clone, Debug)]
enum Token {
    Literal(String),
    WhiteSpace(String),
    Quote {
        single: bool,
    },
    Bracket {
        open: bool,
        context: Context,
    },
    Operator(Operator),
    Repeater(Repeater),
    RepeaterPlaceholder,
    RepeaterNumber {
        size: usize,
        reverse: bool,
        base: u64,
        parent: usize,
    },
    Field {
        index: Option<usize>,
        name: String,
    },
}

/// Nesting at a position of the source. Unmatched closing brackets make the counters negative,
/// which counts as being inside.
#[derive(Default)]
struct TokenizerState {
    attribute: i32,
    expression: i32,
    quote: Option<char>,
}

fn tokenize(source: &str) -> Result<Vec<Token>, Error> {
    let mut scanner = Scanner::new(source);
    let mut state = TokenizerState::default();
    let mut tokens = Vec::new();
    while let Some(character) = scanner.peek() {
        let token = next_token(&mut scanner, &mut state)?.ok_or(Error::Invalid)?;
        match &token {
            Token::Quote { .. } => {
                state.quote = if state.quote == Some(character) {
                    None
                } else {
                    Some(character)
                };
            }
            Token::Bracket { open, context } => {
                let change = if *open { 1 } else { -1 };
                match context {
                    Context::Group => {}
                    Context::Attribute => state.attribute += change,
                    Context::Expression => state.expression += change,
                }
            }
            _ => {}
        }
        tokens.push(token);
    }
    Ok(tokens)
}

fn next_token(scanner: &mut Scanner, state: &mut TokenizerState) -> Result<Option<Token>, Error> {
    if (state.expression != 0 || state.attribute != 0)
        && let Some((index, name)) = scanner.eat_field()?
    {
        return Ok(Some(Token::Field { index, name }));
    }

    let start = scanner.position;
    if scanner.eat('$') {
        if scanner.eat('#') {
            return Ok(Some(Token::RepeaterPlaceholder));
        }
        return repeater_number(scanner, start).map(Some);
    }
    if scanner.eat('*') {
        let digits_start = scanner.position;
        let repeater = if scanner.eat_while(|character| character.is_ascii_digit()) {
            Repeater {
                count: parse_integer(&scanner.text(digits_start..scanner.position))?,
                implicit: false,
            }
        } else {
            Repeater {
                count: 1,
                implicit: true,
            }
        };
        return Ok(Some(Token::Repeater(repeater)));
    }
    if scanner.eat_while(is_space) {
        return Ok(Some(Token::WhiteSpace(
            scanner.text(start..scanner.position),
        )));
    }
    if let Some(literal) = literal(scanner, state) {
        return Ok(Some(literal));
    }

    let Some(character) = scanner.next() else {
        return Ok(None);
    };
    if let Some(operator) = operator(character) {
        return Ok(Some(Token::Operator(operator)));
    }
    if is_quote(character) {
        return Ok(Some(Token::Quote {
            single: character == '\'',
        }));
    }
    Ok(bracket_context(character).map(|context| Token::Bracket {
        open: matches!(character, '(' | '[' | '{'),
        context,
    }))
}

fn repeater_number(scanner: &mut Scanner, start: usize) -> Result<Token, Error> {
    scanner.eat_while(|character| character == '$');
    let size = scanner.position - start;
    let mut reverse = false;
    let mut base = 1;
    let mut parent = 0;
    if scanner.eat('@') {
        while scanner.eat('^') {
            parent += 1;
        }
        reverse = scanner.eat('-');
        let digits_start = scanner.position;
        if scanner.eat_while(|character| character.is_ascii_digit()) {
            base = parse_integer(&scanner.text(digits_start..scanner.position))?;
        }
    }
    Ok(Token::RepeaterNumber {
        size,
        reverse,
        base,
        parent,
    })
}

fn literal(scanner: &mut Scanner, state: &mut TokenizerState) -> Option<Token> {
    let start = scanner.position;
    let outer_expression = state.expression;
    let mut value = String::new();
    while let Some(character) = scanner.peek() {
        if character == '\\' {
            scanner.position += 1;
            value.extend(scanner.next());
            continue;
        }
        if character == '/'
            && state.quote.is_none()
            && state.expression == 0
            && state.attribute == 0
        {
            // A slash between digits is part of a class name such as `w-1/2`.
            let is_digit = |position: Option<usize>| {
                position
                    .and_then(|position| scanner.characters.get(position))
                    .is_some_and(char::is_ascii_digit)
            };
            if is_digit(scanner.position.checked_sub(1)) && is_digit(Some(scanner.position + 1)) {
                value.push(character);
                scanner.position += 1;
                continue;
            }
        }
        if state.quote == Some(character)
            || character == '$'
            || is_active_operator(character, state)
        {
            break;
        }
        if outer_expression != 0 {
            if character == '{' {
                state.expression += 1;
            } else if character == '}' {
                if state.expression <= outer_expression {
                    break;
                }
                state.expression -= 1;
            }
        } else if state.quote.is_none() {
            if state.attribute == 0 && !is_element_name(character) {
                break;
            }
            if (is_space(character) && state.expression == 0)
                || (character == '*' && state.attribute == 0 && state.expression == 0)
                || is_quote(character)
                || bracket_context(character).is_some()
            {
                break;
            }
        }
        value.push(character);
        scanner.position += 1;
    }
    (scanner.position != start).then_some(Token::Literal(value))
}

fn is_active_operator(character: char, state: &TokenizerState) -> bool {
    match operator(character) {
        Some(operator) if state.quote.is_none() && state.expression == 0 => {
            state.attribute == 0 || operator == Operator::Equal
        }
        _ => false,
    }
}

fn operator(character: char) -> Option<Operator> {
    match character {
        '>' => Some(Operator::Child),
        '+' => Some(Operator::Sibling),
        '^' => Some(Operator::Climb),
        '.' => Some(Operator::Class),
        '#' => Some(Operator::Id),
        '/' => Some(Operator::Close),
        '=' => Some(Operator::Equal),
        _ => None,
    }
}

fn bracket_context(character: char) -> Option<Context> {
    match character {
        '(' | ')' => Some(Context::Group),
        '[' | ']' => Some(Context::Attribute),
        '{' | '}' => Some(Context::Expression),
        _ => None,
    }
}

fn is_quote(character: char) -> bool {
    matches!(character, '\'' | '"')
}

fn is_element_name(character: char) -> bool {
    is_word(character)
        || matches!(
            character,
            'ä' | 'Ä' | 'ö' | 'Ö' | 'ü' | 'Ü' | '-' | ':' | '!'
        )
}

/// Ranges are positions in the list of tokens.
struct TokenAttribute {
    name: AttributeName,
    value: Option<Range<usize>>,
    expression: bool,
    multiple: bool,
}

enum AttributeName {
    None,
    Shorthand(&'static str),
    Tokens(Range<usize>),
}

/// An element, or a group when `is_group`. Children are indices into [`Parser::nodes`], because
/// a node can still gain children after its parent is done.
#[derive(Default)]
struct TokenNode {
    is_group: bool,
    name: Option<Range<usize>>,
    attributes: Option<Vec<TokenAttribute>>,
    value: Option<Range<usize>>,
    repeater: Option<Repeater>,
    self_closing: bool,
    children: Vec<usize>,
}

impl TokenNode {
    fn is_empty(&self) -> bool {
        self.name.is_none() && self.value.is_none() && self.attributes.is_none()
    }
}

struct Parser<'a> {
    tokens: &'a [Token],
    position: usize,
    nodes: Vec<TokenNode>,
    is_jsx: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.position)
    }

    fn eat_if(&mut self, test: impl Fn(&Token) -> bool) -> bool {
        let matches = self.peek().is_some_and(test);
        if matches {
            self.position += 1;
        }
        matches
    }

    fn eat_operator(&mut self, expected: Operator) -> bool {
        self.eat_if(|token| matches!(token, Token::Operator(operator) if *operator == expected))
    }

    fn eat_bracket(&mut self, expected_context: Context, expected_open: bool) -> bool {
        self.eat_if(|token| is_bracket(token, expected_context, expected_open))
    }

    fn eat_repeater(&mut self) -> Option<Repeater> {
        let Some(Token::Repeater(repeater)) = self.peek() else {
            return None;
        };
        self.position += 1;
        Some(*repeater)
    }

    fn add_node(&mut self, node: TokenNode) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn statements(&mut self, depth: usize) -> Result<usize, Error> {
        let root = self.add_node(TokenNode {
            is_group: true,
            ..Default::default()
        });
        let mut parent = root;
        let mut stack = Vec::new();
        loop {
            let nesting = depth + stack.len();
            if nesting > MAX_NESTING {
                return Err(Error::TooLarge);
            }
            let node = if let Some(element) = self.element()? {
                self.add_node(element)
            } else if self.eat_bracket(Context::Group, true) {
                let group = self.statements(nesting + 1)?;
                // Whatever ended the group is dropped, but only `)` may be followed by a repeater.
                let is_closed = self
                    .peek()
                    .is_some_and(|token| is_bracket(token, Context::Group, false));
                self.position += 1;
                if is_closed {
                    let repeater = self.eat_repeater();
                    if let Some(node) = self.nodes.get_mut(group) {
                        node.repeater = repeater;
                    }
                }
                group
            } else {
                break;
            };
            if let Some(parent) = self.nodes.get_mut(parent) {
                parent.children.push(node);
            }
            if self.eat_operator(Operator::Child) {
                stack.push(parent);
                parent = node;
            } else if !self.eat_operator(Operator::Sibling) {
                while self.eat_operator(Operator::Climb) {
                    if let Some(ancestor) = stack.pop() {
                        parent = ancestor;
                    }
                }
            }
        }
        Ok(root)
    }

    fn element(&mut self) -> Result<Option<TokenNode>, Error> {
        let mut element = TokenNode {
            name: self.element_name(),
            ..Default::default()
        };
        loop {
            if element.repeater.is_none()
                && !element.is_empty()
                && let Some(repeater) = self.eat_repeater()
            {
                element.repeater = Some(repeater);
            } else if element.value.is_none()
                && let Some(text) = self.text()
            {
                element.value = Some(text);
            } else if let Some(attribute) = self.short_attribute(Operator::Id, "id") {
                element.attributes.get_or_insert_default().push(attribute);
            } else if let Some(attribute) = self.short_attribute(Operator::Class, "class") {
                element.attributes.get_or_insert_default().push(attribute);
            } else if self.eat_bracket(Context::Attribute, true) {
                let attributes = self.attribute_set()?;
                element
                    .attributes
                    .get_or_insert_default()
                    .extend(attributes);
            } else {
                if !element.is_empty() && self.eat_operator(Operator::Close) {
                    element.self_closing = true;
                    if element.repeater.is_none() {
                        element.repeater = self.eat_repeater();
                    }
                }
                break;
            }
        }
        Ok((!element.is_empty()).then_some(element))
    }

    fn element_name(&mut self) -> Option<Range<usize>> {
        let start = self.position;
        if self.is_jsx && self.eat_if(is_capitalized_literal) {
            loop {
                let position = self.position;
                if !self.eat_operator(Operator::Class) || !self.eat_if(is_capitalized_literal) {
                    self.position = position;
                    break;
                }
            }
        }
        while self.eat_if(|token| {
            matches!(
                token,
                Token::Literal(_) | Token::RepeaterNumber { .. } | Token::RepeaterPlaceholder
            )
        }) {}
        (self.position != start).then_some(start..self.position)
    }

    /// The tokens between the braces of a `{text}`.
    fn text(&mut self) -> Option<Range<usize>> {
        if !self.eat_bracket(Context::Expression, true) {
            return None;
        }
        let start = self.position;
        let mut depth = 0;
        while let Some(token) = self.peek() {
            if is_bracket(token, Context::Expression, true) {
                depth += 1;
            } else if is_bracket(token, Context::Expression, false) {
                if depth == 0 {
                    self.position += 1;
                    return Some(start..self.position - 1);
                }
                depth -= 1;
            }
            self.position += 1;
        }
        let end = if self.position > start
            && self
                .tokens
                .get(self.position - 1)
                .is_some_and(|token| is_bracket(token, Context::Expression, false))
        {
            self.position - 1
        } else {
            self.position
        };
        Some(start..end)
    }

    fn short_attribute(
        &mut self,
        operator: Operator,
        name: &'static str,
    ) -> Option<TokenAttribute> {
        if !self.eat_operator(operator) {
            return None;
        }
        let mut multiple = false;
        while self.eat_operator(operator) {
            multiple = true;
        }
        let expression = if self.is_jsx { self.text() } else { None };
        Some(TokenAttribute {
            name: AttributeName::Shorthand(name),
            expression: expression.is_some(),
            value: expression.or_else(|| self.literal(false)),
            multiple,
        })
    }

    fn attribute_set(&mut self) -> Result<Vec<TokenAttribute>, Error> {
        let mut attributes = Vec::new();
        while self.peek().is_some() {
            if let Some(attribute) = self.attribute()? {
                attributes.push(attribute);
            } else if self.eat_bracket(Context::Attribute, false) {
                break;
            } else if !self.eat_if(|token| matches!(token, Token::WhiteSpace(_))) {
                return Err(Error::Invalid);
            }
        }
        Ok(attributes)
    }

    fn attribute(&mut self) -> Result<Option<TokenAttribute>, Error> {
        let (name, value) = if let Some(value) = self.quoted()? {
            (AttributeName::None, Some(value))
        } else if let Some(name) = self.literal(true) {
            let value = if !self.eat_operator(Operator::Equal) {
                None
            } else if let Some(value) = self.quoted()? {
                Some(value)
            } else {
                self.literal(true)
            };
            (AttributeName::Tokens(name), value)
        } else {
            return Ok(None);
        };
        Ok(Some(TokenAttribute {
            name,
            value,
            expression: false,
            multiple: false,
        }))
    }

    /// A quoted value, including its quotes.
    fn quoted(&mut self) -> Result<Option<Range<usize>>, Error> {
        let start = self.position;
        let Some(Token::Quote { single: expected }) = self.peek() else {
            return Ok(None);
        };
        self.position += 1;
        while let Some(token) = self.peek() {
            self.position += 1;
            if matches!(token, Token::Quote { single } if single == expected) {
                return Ok(Some(start..self.position));
            }
        }
        Err(Error::Invalid)
    }

    fn literal(&mut self, allow_brackets: bool) -> Option<Range<usize>> {
        let start = self.position;
        let mut group_depth = 0;
        let mut attribute_depth = 0;
        let mut expression_depth = 0;
        while let Some(token) = self.peek() {
            if expression_depth > 0 {
                if is_bracket(token, Context::Expression, true) {
                    expression_depth += 1;
                } else if is_bracket(token, Context::Expression, false) {
                    expression_depth -= 1;
                }
            } else {
                match token {
                    Token::Quote { .. }
                    | Token::Operator(_)
                    | Token::WhiteSpace(_)
                    | Token::Repeater(_) => break,
                    Token::Bracket { open, context } => {
                        if !allow_brackets {
                            break;
                        }
                        let depth = match context {
                            Context::Group => &mut group_depth,
                            Context::Attribute => &mut attribute_depth,
                            Context::Expression => &mut expression_depth,
                        };
                        if *open {
                            *depth += 1;
                        } else if *depth == 0 {
                            break;
                        } else {
                            *depth -= 1;
                        }
                    }
                    _ => {}
                }
            }
            self.position += 1;
        }
        (self.position != start).then_some(start..self.position)
    }
}

fn is_bracket(token: &Token, expected_context: Context, expected_open: bool) -> bool {
    matches!(
        token,
        Token::Bracket { open, context } if *context == expected_context && *open == expected_open
    )
}

fn is_capitalized_literal(token: &Token) -> bool {
    matches!(token, Token::Literal(value) if value.starts_with(|c: char| c.is_ascii_uppercase()))
}

struct RepeaterState {
    count: u64,
    value: u64,
}

/// Unrolls repeated nodes and turns tokens into text.
struct Converter<'a> {
    tokens: &'a [Token],
    nodes: &'a [TokenNode],
    repeaters: Vec<RepeaterState>,
    /// Whether an implicit repeater (`li*`) or `$#` was already given its text. No text to wrap
    /// is supported, but the empty text still replaces the tab stop.
    inserted: bool,
    budget: &'a mut Budget,
}

impl Converter<'_> {
    fn statement(&mut self, index: usize, result: &mut Vec<Node>) -> Result<(), Error> {
        let nodes = self.nodes;
        let Some(node) = nodes.get(index) else {
            return Ok(());
        };
        let Some(repeater) = node.repeater else {
            self.budget.step()?;
            result.extend(self.items(index, node, None)?);
            return Ok(());
        };
        let count = repeater.count.max(1);
        if count > MAX_REPEAT {
            return Err(Error::TooLarge);
        }
        self.repeaters.push(RepeaterState { count, value: 0 });
        for value in 0..count {
            self.budget.step()?;
            if let Some(state) = self.repeaters.last_mut() {
                state.value = value;
            }
            let mut items = self.items(index, node, Some(value))?;
            if repeater.implicit
                && !self.inserted
                && let Some(last) = items.last_mut()
            {
                insert_empty_text(deepest(last));
            }
            result.append(&mut items);
        }
        self.repeaters.pop();
        if repeater.implicit {
            self.inserted = true;
        }
        Ok(())
    }

    fn items(
        &mut self,
        index: usize,
        node: &TokenNode,
        repetition: Option<u64>,
    ) -> Result<Vec<Node>, Error> {
        if node.is_group {
            self.group(index, repetition)
        } else {
            self.element(node, repetition)
        }
    }

    fn group(&mut self, index: usize, repetition: Option<u64>) -> Result<Vec<Node>, Error> {
        let nodes = self.nodes;
        let mut result = Vec::new();
        if let Some(node) = nodes.get(index) {
            for child in &node.children {
                self.statement(*child, &mut result)?;
            }
        }
        for item in &mut result {
            item.repetition = item.repetition.or(repetition);
        }
        Ok(result)
    }

    fn element(&mut self, node: &TokenNode, repetition: Option<u64>) -> Result<Vec<Node>, Error> {
        let name = match &node.name {
            Some(name) => self.name(name.clone())?,
            None => String::new(),
        };
        let value = match &node.value {
            Some(value) => Some(self.value(value.clone())?),
            None => None,
        };
        let mut children = Vec::new();
        for child in &node.children {
            self.statement(*child, &mut children)?;
        }
        let attributes = match &node.attributes {
            Some(attributes) => Some(
                attributes
                    .iter()
                    .map(|attribute| self.attribute(attribute))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            None => None,
        };

        // Text without a tab stop has no place for children, so they become its siblings.
        let is_plain_text = name.is_empty()
            && attributes.is_none()
            && value
                .as_ref()
                .is_some_and(|value| !value.iter().any(is_field));
        let mut element = Node {
            name,
            value,
            attributes,
            children: Vec::new(),
            repetition,
            self_closing: node.self_closing,
        };
        if is_plain_text {
            let mut result = vec![element];
            result.append(&mut children);
            Ok(result)
        } else {
            element.children = children;
            Ok(vec![element])
        }
    }

    fn attribute(&mut self, attribute: &TokenAttribute) -> Result<NodeAttribute, Error> {
        self.budget.step()?;
        let name = match &attribute.name {
            AttributeName::None => String::new(),
            AttributeName::Shorthand(name) => {
                self.budget.text(name.len())?;
                name.to_string()
            }
            AttributeName::Tokens(tokens) => self.name(tokens.clone())?,
        };
        let implied = name.starts_with('!');
        let boolean = name.ends_with('.');
        let name = name.strip_prefix('!').unwrap_or(&name);
        let name = name.strip_suffix('.').unwrap_or(name).to_string();

        let mut value_type = if attribute.expression {
            ValueType::Expression
        } else {
            ValueType::Raw
        };
        let value = match attribute.value.clone() {
            Some(mut range) => {
                let tokens = self.tokens.get(range.clone()).unwrap_or_default();
                match tokens.first() {
                    Some(Token::Quote { .. }) => {
                        value_type = ValueType::Quoted;
                        range.start += 1;
                        if matches!(self.last_token(&range), Some(Token::Quote { .. })) {
                            range.end -= 1;
                        }
                    }
                    Some(token) if is_bracket(token, Context::Expression, true) => {
                        value_type = ValueType::Expression;
                        range.start += 1;
                        if self
                            .last_token(&range)
                            .is_some_and(|token| is_bracket(token, Context::Expression, false))
                        {
                            range.end -= 1;
                        }
                    }
                    _ => {}
                }
                Some(self.value(range)?)
            }
            None => None,
        };
        Ok(NodeAttribute {
            name,
            value,
            boolean,
            implied,
            value_type,
            multiple: attribute.multiple,
        })
    }

    fn last_token(&self, range: &Range<usize>) -> Option<&Token> {
        self.tokens.get(range.clone())?.last()
    }

    fn name(&mut self, range: Range<usize>) -> Result<String, Error> {
        let mut name = String::new();
        for token in self.tokens.get(range).unwrap_or_default() {
            self.push_text(token, &mut name)?;
        }
        Ok(name)
    }

    fn value(&mut self, range: Range<usize>) -> Result<Value, Error> {
        let mut value = Vec::new();
        let mut text = String::new();
        for token in self.tokens.get(range).unwrap_or_default() {
            if let Token::Field {
                index: Some(index),
                name,
            } = token
            {
                self.budget.step()?;
                self.budget.text(name.len())?;
                if !text.is_empty() {
                    value.push(ValueToken::Text(std::mem::take(&mut text)));
                }
                value.push(ValueToken::Field {
                    index: *index,
                    name: name.clone(),
                });
            } else {
                self.push_text(token, &mut text)?;
            }
        }
        if !text.is_empty() {
            value.push(ValueToken::Text(text));
        }
        Ok(value)
    }

    fn push_text(&mut self, token: &Token, text: &mut String) -> Result<(), Error> {
        self.budget.step()?;
        let start = text.len();
        match token {
            Token::Literal(value) | Token::WhiteSpace(value) => text.push_str(value),
            Token::Quote { single } => text.push(if *single { '\'' } else { '"' }),
            Token::Bracket { open, context } => text.push(match (context, open) {
                (Context::Group, true) => '(',
                (Context::Group, false) => ')',
                (Context::Attribute, true) => '[',
                (Context::Attribute, false) => ']',
                (Context::Expression, true) => '{',
                (Context::Expression, false) => '}',
            }),
            Token::Operator(operator) => text.push(match operator {
                Operator::Child => '>',
                Operator::Sibling => '+',
                Operator::Climb => '^',
                Operator::Class => '.',
                Operator::Id => '#',
                Operator::Close => '/',
                Operator::Equal => '=',
            }),
            Token::Field {
                index: Some(index),
                name,
            } => {
                text.push_str("${");
                text.push_str(&index.to_string());
                if !name.is_empty() {
                    text.push(':');
                    text.push_str(name);
                }
                text.push('}');
            }
            Token::Field { index: None, name } => text.push_str(variable(name)),
            Token::RepeaterPlaceholder => self.inserted = true,
            Token::RepeaterNumber {
                size,
                reverse,
                base,
                parent,
            } => {
                let number = self.repeater_number(*reverse, *base, *parent);
                text.push_str(&format!("{number:0>size$}"));
            }
            Token::Repeater(_) => return Err(Error::Invalid),
        }
        self.budget.text(text.len() - start)
    }

    fn repeater_number(&self, reverse: bool, base: u64, parent: usize) -> u64 {
        let Some((repeater, ancestors)) = self.repeaters.split_last() else {
            return 1;
        };
        let mut number = if reverse {
            base + repeater.count - repeater.value - 1
        } else {
            base + repeater.value
        };
        if parent > 0
            && let Some(ancestor) = ancestors.get(ancestors.len().saturating_sub(parent))
        {
            number += repeater.count * ancestor.value;
        }
        number
    }
}

fn variable(name: &str) -> &str {
    match name {
        "lang" => "en",
        "locale" => "en-US",
        "charset" => "UTF-8",
        "indentation" => "\t",
        "newline" => "\n",
        _ => name,
    }
}

pub(crate) fn is_field(token: &ValueToken) -> bool {
    matches!(token, ValueToken::Field { .. })
}

pub(crate) fn deepest(mut node: &mut Node) -> &mut Node {
    while !node.children.is_empty() {
        let last = node.children.len() - 1;
        node = &mut node.children[last];
    }
    node
}

fn insert_empty_text(node: &mut Node) {
    let value = node.value.get_or_insert_default();
    if !matches!(value.last(), Some(ValueToken::Text(_))) {
        value.push(ValueToken::Text(String::new()));
    }
}
