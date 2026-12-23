//! Postfix completion (`expr.if`): the templates per language, and finding the expression before
//! the dot in plain text.

mod builtins;

use std::sync::{Arc, LazyLock};

use anyhow::Result;
use collections::{HashMap, HashSet, IndexMap};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{
    expression::{TemplateFunctions, call_pure_function},
    model::{Expansion, ExpansionContext, LiveTemplate, TemplateVariable, expand},
};

pub use builtins::{POSTFIX_GROUPS, builtin_postfix_templates};

/// The variable that stands for the expression before the dot.
pub const EXPRESSION_VARIABLE: &str = "EXPR";

/// The languages that share a set of postfix templates.
pub struct PostfixGroup {
    pub id: &'static str,
    pub title: &'static str,
    /// Language identifiers as returned by [`crate::language_id`].
    pub languages: &'static [&'static str],
    templates: &'static [builtins::Definition],
}

/// A template that replaces `expression.key`. The body has the syntax of live templates, with
/// `$EXPR$` for the expression.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PostfixTemplate {
    /// Stable identity. In the user's file this is the key the template is stored under.
    #[serde(skip)]
    pub id: String,
    /// Id of the [`PostfixGroup`] whose languages the template is for.
    pub group: String,
    pub key: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<TemplateVariable>,
    /// Whether the template only applies to an expression that begins its line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_statement: bool,
    /// Whether an expression such as `a + b` is put in parentheses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wraps_compound: bool,
    /// Fields this version does not know, kept so that saving does not drop them.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl PostfixTemplate {
    /// The expressions the template can be applied to.
    pub fn applicable<'a>(
        &self,
        expressions: &'a [PostfixExpression],
    ) -> impl Iterator<Item = &'a PostfixExpression> + use<'a> {
        let is_statement = self.is_statement;
        expressions
            .iter()
            .filter(move |expression| !is_statement || expression.is_statement)
    }

    /// What `$EXPR$` stands for.
    pub fn expression_value(&self, expression: &str) -> String {
        if self.wraps_compound && is_compound(expression) {
            format!("({expression})")
        } else {
            expression.to_string()
        }
    }

    pub fn to_live_template(&self) -> LiveTemplate {
        LiveTemplate {
            id: self.id.clone(),
            abbreviation: self.key.clone(),
            description: self.description.clone(),
            body: self.body.clone(),
            variables: self.variables.clone(),
            ..LiveTemplate::default()
        }
    }

    /// What applying the template to `expression` results in, outside of any file.
    pub fn preview(&self, expression: &str) -> Result<Expansion> {
        struct NoFunctions;

        impl TemplateFunctions for NoFunctions {
            fn call(&self, _: &str) -> Option<String> {
                None
            }
        }

        expand(
            &self.to_live_template(),
            &ExpansionContext {
                functions: &NoFunctions,
                selection: None,
                predefined: &[
                    (EXPRESSION_VARIABLE, &self.expression_value(expression)),
                    ("TYPE", "Type"),
                    ("PAT", "pattern"),
                ],
                line_indentation: "",
                indentation_unit: "    ",
            },
        )
    }
}

/// An expression that ends at the dot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostfixExpression {
    pub start: usize,
    pub text: String,
    /// Whether nothing precedes it on its line.
    pub is_statement: bool,
}

/// The part of the user's file about postfix completion.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostfixSettings {
    pub enabled: bool,
    pub expand_with_tab: bool,
    pub show_in_completion: bool,
    /// Ids of disabled templates, both built-in and added ones.
    pub disabled: Vec<String>,
    /// Added templates.
    pub templates: IndexMap<String, PostfixTemplate>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl PostfixSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for PostfixSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            expand_with_tab: true,
            show_in_completion: true,
            disabled: Vec::new(),
            templates: IndexMap::default(),
            other: serde_json::Map::new(),
        }
    }
}

/// Whether the key can be typed after a dot and recognized as one.
pub fn is_postfix_key(key: &str) -> bool {
    key.starts_with(|character: char| character.is_alphabetic() || character == '_')
        && key.chars().all(is_postfix_key_character)
}

pub fn is_postfix_key_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The enabled templates by language, those of the user first.
#[derive(Default)]
pub struct PostfixIndex {
    by_language: HashMap<&'static str, Vec<Arc<PostfixTemplate>>>,
    keys: HashSet<String>,
}

impl PostfixIndex {
    pub fn new(builtins: &[Arc<PostfixTemplate>], settings: &PostfixSettings) -> Self {
        let mut index = Self::default();
        if !settings.enabled {
            return index;
        }
        let added = settings.templates.iter().map(|(id, template)| {
            Arc::new(PostfixTemplate {
                id: id.clone(),
                ..template.clone()
            })
        });
        for template in added.chain(builtins.iter().cloned()) {
            let group = POSTFIX_GROUPS
                .iter()
                .find(|group| group.id == template.group);
            let Some(group) = group.filter(|_| {
                is_postfix_key(&template.key) && !settings.disabled.contains(&template.id)
            }) else {
                continue;
            };
            index.keys.insert(template.key.clone());
            for language in group.languages {
                index
                    .by_language
                    .entry(language)
                    .or_default()
                    .push(template.clone());
            }
        }
        index
    }

    /// Whether any language has a template with this key. Needs no knowledge of the language,
    /// which is costlier to determine.
    pub fn has_key(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    pub fn templates(&self, language: &str) -> &[Arc<PostfixTemplate>] {
        self.by_language
            .get(language)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

fn is_identifier_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

fn character_before(text: &str, end: usize) -> Option<char> {
    text.get(..end)?.chars().next_back()
}

fn ends_with_identifier(text: &str, end: usize) -> bool {
    character_before(text, end).is_some_and(is_identifier_character)
}

fn has_generics(language: &str) -> bool {
    matches!(
        language,
        "java"
            | "kotlin"
            | "rust"
            | "typescript"
            | "typescriptreact"
            | "javascript"
            | "javascriptreact"
            | "vue"
            | "svelte"
    )
}

fn is_postfix_operator(character: char, language: &str) -> bool {
    match language {
        "rust" => character == '?',
        "kotlin" | "typescript" | "typescriptreact" => character == '!',
        _ => false,
    }
}

/// Where the bracket that `text[..end]` ends with is opened.
fn matching_bracket(text: &str, end: usize) -> Option<usize> {
    let mut expected = Vec::new();
    let mut position = end;
    while let Some(character) = character_before(text, position) {
        let start = position - character.len_utf8();
        match character {
            '"' | '\'' | '`' => {
                if let Some(start) = string_start(text, position) {
                    position = start;
                    continue;
                }
                // Not closing a string, as in a lifetime.
                if character != '\'' {
                    return None;
                }
            }
            ')' => expected.push('('),
            ']' => expected.push('['),
            '}' => expected.push('{'),
            '(' | '[' | '{' => {
                if expected.pop() != Some(character) {
                    return None;
                }
                if expected.is_empty() {
                    return Some(start);
                }
            }
            _ => {}
        }
        position = start;
    }
    None
}

/// Where the string literal that `text[..end]` ends with begins, including a prefix as in `f""`.
fn string_start(text: &str, end: usize) -> Option<usize> {
    let quote = character_before(text, end)?;
    let mut position = end - quote.len_utf8();
    while let Some(character) = character_before(text, position) {
        position -= character.len_utf8();
        if character == '\n' && quote != '`' {
            return None;
        }
        if character != quote {
            continue;
        }
        let before = text.get(..position)?;
        let backslashes = before.len() - before.trim_end_matches('\\').len();
        if backslashes % 2 == 1 {
            continue;
        }
        let is_prefix =
            |character: char| matches!(character.to_ascii_lowercase(), 'r' | 'b' | 'f' | 'u');
        while let Some(prefix) = character_before(text, position)
            && (is_prefix(prefix) || prefix == '#')
        {
            let start = position - prefix.len_utf8();
            let ends_name = character_before(text, start)
                .is_some_and(|before| is_identifier_character(before) && !is_prefix(before));
            if ends_name {
                break;
            }
            position = start;
        }
        return Some(position);
    }
    None
}

/// Where the `<…>` that `text[..end]` ends with is opened.
fn matching_angle_bracket(text: &str, end: usize) -> Option<usize> {
    const MAX_LENGTH: usize = 200;
    let mut depth = 0;
    for (index, character) in text.get(..end)?.char_indices().rev().take(MAX_LENGTH) {
        match character {
            '>' => depth += 1,
            '<' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            ',' | '.' | '?' | ':' | '&' | '[' | ']' | '$' | '_' => {}
            character if character.is_alphanumeric() || character.is_whitespace() => {}
            _ => return None,
        }
    }
    None
}

/// Where the chain of calls, members, indexing and literals begins that `text` ends with. `None`
/// when `text` does not end with an expression, or with a number that is still being typed.
pub fn expression_start(text: &str, language: &str) -> Option<usize> {
    let mut position = text.len();
    'chain: loop {
        let link_end = position;
        while let Some(character) = character_before(text, position) {
            match character {
                ')' | ']' | '}' => match matching_bracket(text, position) {
                    Some(start) => position = start,
                    None => {
                        position = link_end;
                        break 'chain;
                    }
                },
                '"' | '\'' | '`' => {
                    if let Some(start) = string_start(text, position) {
                        position = start;
                    }
                    break;
                }
                '!' if language == "rust" && ends_with_identifier(text, position - 1) => {
                    position -= 1;
                }
                character if is_postfix_operator(character, language) => position -= 1,
                '>' if has_generics(language) && position != text.len() => {
                    match matching_angle_bracket(text, position) {
                        Some(start)
                            if ends_with_identifier(text, start)
                                || text
                                    .get(..start)
                                    .is_some_and(|before| before.ends_with("::")) =>
                        {
                            position = start;
                        }
                        _ => break,
                    }
                }
                character if is_identifier_character(character) => {
                    position = text
                        .get(..position)?
                        .trim_end_matches(is_identifier_character)
                        .len();
                    break;
                }
                _ => break,
            }
        }
        if position == link_end {
            break;
        }

        let before = text.get(..position)?;
        if before.ends_with("?.") || before.ends_with("::") || before.ends_with("->") {
            position -= 2;
        } else if before.ends_with('.') && !before.ends_with("..") {
            position -= 1;
        } else {
            break;
        }
    }

    // A link that nothing precedes.
    let expression = text
        .get(position..)?
        .trim_start_matches(['.', ':', '?', '-', '>']);
    if expression.is_empty() || expression.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let start = text.len() - expression.len();

    let has_constructors = !matches!(language, "kotlin" | "rust" | "go" | "python");
    let before = text.get(..start)?;
    let keyword_end = before.trim_end().len();
    if has_constructors
        && keyword_end < start
        && let Some(before) = before
            .get(..keyword_end)
            .and_then(|text| text.strip_suffix("new"))
        && !ends_with_identifier(before, before.len())
    {
        return Some(before.len());
    }
    Some(start)
}

/// Whether an operator applied to the expression would only apply to a part of it.
pub fn is_compound(expression: &str) -> bool {
    let mut depth = 0;
    let mut previous = None;
    let mut characters = expression.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' | '\'' | '`' => {
                if !characters.any(|other| other == character) {
                    return true;
                }
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if depth != 0 => {}
            ':' if previous == Some(':') || characters.peek() == Some(&':') => {}
            '?' if characters.peek() == Some(&'.') => {}
            '+' | '-' | '*' | '/' | '%' | '<' | '>' | '=' | '&' | '|' | '^' | '?' | ':' | ',' => {
                return true;
            }
            character if character.is_whitespace() => return true,
            _ => {}
        }
        previous = Some(character);
    }
    false
}

/// A name for a variable that holds the expression: `getUserName()` gives `userName`,
/// `items.iter()` gives `items` and `new ArrayList<>()` gives `arrayList`.
pub fn suggest_variable_name(expression: &str, language: &str) -> Option<String> {
    static TYPE_ARGUMENTS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"<[^<>()]*>").ok());
    static ARGUMENTS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\((?:[^()]|\([^()]*\))*\)|\[[^\[\]]*\]").ok());
    static SEPARATOR: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\.|::|->|\s+").ok());

    let expression = TYPE_ARGUMENTS.as_ref()?.replace_all(expression, "");
    let expression = ARGUMENTS.as_ref()?.replace_all(&expression, "");
    let expression = expression.replace(['?', '!', '&', '*'], "");
    let names = SEPARATOR
        .as_ref()?
        .split(&expression)
        .filter(|name| {
            !name.starts_with(char::is_numeric)
                && !name.is_empty()
                && name.chars().all(is_identifier_character)
        })
        .collect::<Vec<_>>();
    let name = names
        .into_iter()
        .rfind(|name| !SKIPPED_NAMES.contains(name))?;
    let name = ["get", "is", "has", "to", "as"]
        .into_iter()
        .filter_map(|prefix| name.strip_prefix(prefix))
        .find_map(|rest| {
            rest.strip_prefix('_')
                .filter(|rest| !rest.is_empty())
                .or_else(|| rest.starts_with(char::is_uppercase).then_some(rest))
        })
        .unwrap_or(name);

    let function = if matches!(language, "rust" | "python") {
        "snakeCase"
    } else if name.starts_with(char::is_uppercase) {
        "decapitalize"
    } else {
        "camelCase"
    };
    let name = call_pure_function(function, &[name]).filter(|name| !name.is_empty())?;
    Some(if KEYWORDS.contains(&name.as_str()) {
        format!("{name}Value")
    } else {
        name
    })
}

/// Methods that say nothing about the value they return.
const SKIPPED_NAMES: &[&str] = &[
    "get",
    "new",
    "iter",
    "into_iter",
    "iter_mut",
    "clone",
    "unwrap",
    "expect",
    "to_string",
    "to_owned",
    "as_ref",
    "collect",
    "await",
    "toString",
    "valueOf",
    "build",
    "of",
];

const KEYWORDS: &[&str] = &[
    "if", "else", "for", "while", "do", "return", "class", "fn", "let", "const", "var", "val",
    "def", "func", "type", "match", "in", "is", "as", "new", "this", "self", "super", "import",
    "package", "struct", "enum", "impl", "trait", "loop", "break", "continue", "true", "false",
    "null", "nil", "None", "default", "switch", "case", "try", "catch",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::body_variables;

    #[track_caller]
    fn assert_expression(text: &str, language: &str, expected: &str) {
        let start = expression_start(text, language).unwrap_or(text.len());
        assert_eq!(&text[start..], expected, "{language}: {text}");
    }

    fn template(id: &str) -> PostfixTemplate {
        builtin_postfix_templates()
            .into_iter()
            .find(|template| template.id == id)
            .unwrap_or_else(|| panic!("no template {id}"))
    }

    fn index(settings: PostfixSettings) -> PostfixIndex {
        let builtins = builtin_postfix_templates()
            .into_iter()
            .map(Arc::new)
            .collect::<Vec<_>>();
        PostfixIndex::new(&builtins, &settings)
    }

    #[test]
    fn test_expression_start() {
        for (text, language, expected) in [
            (
                "const x = foo.bar(1, (2)).baz[0]",
                "typescript",
                "foo.bar(1, (2)).baz[0]",
            ),
            ("return \"a.b\".length", "typescript", "\"a.b\".length"),
            (
                "let v = vec![1, 2].iter().map(|x| x * 2)",
                "rust",
                "vec![1, 2].iter().map(|x| x * 2)",
            ),
            ("    file.read()?", "rust", "file.read()?"),
            ("x = Foo::<u8>::new()", "rust", "Foo::<u8>::new()"),
            ("f(a as &'a str)", "rust", "f(a as &'a str)"),
            (
                "var a = new ArrayList<String>()",
                "java",
                "new ArrayList<String>()",
            ),
            ("x = renew Foo()", "java", "Foo()"),
            ("val n = user?.name!!", "kotlin", "user?.name!!"),
            ("print(len(xs))", "python", "print(len(xs))"),
            ("print(f\"(\")", "python", "print(f\"(\")"),
            ("x = rb\"a\\\"b\"", "python", "rb\"a\\\"b\""),
            ("x = 𠮷v", "java", "𠮷v"),
            ("x = a𠮷", "java", "a𠮷"),
            ("x = \"é\".größe(\"→\")", "java", "\"é\".größe(\"→\")"),
            ("x = 吉r`hi`", "typescript", "`hi`"),
            ("x = 𠮷r`hi`", "typescript", "`hi`"),
            ("a + b", "go", "b"),
            ("0..n", "rust", "n"),
            ("items\n    .iter()", "rust", "iter()"),
            ("  f(", "go", ""),
            ("a)", "go", ""),
            ("  ", "typescript", ""),
            ("x = 1", "typescript", ""),
            ("é", "rust", "é"),
            ("→", "rust", ""),
            ("a?", "typescript", ""),
            ("}).b", "typescript", "b"),
        ] {
            assert_expression(text, language, expected);
        }
    }

    #[test]
    fn test_compound_expressions() {
        for (expression, expected) in [
            ("a + b", true),
            ("a.b(c + d)", false),
            ("Foo::new()", false),
            ("user?.name", false),
            ("x > 0", true),
            ("a ? b : c", true),
            ("\"a + b\".len()", false),
            ("f(\"(\")", false),
            ("größe", false),
        ] {
            assert_eq!(is_compound(expression), expected, "{expression}");
        }
    }

    #[test]
    fn test_suggested_names() {
        for (expression, language, expected) in [
            ("user.getName()", "typescript", Some("name")),
            ("getUserName()", "java", Some("userName")),
            ("new ArrayList<String>()", "java", Some("arrayList")),
            ("ModelRoutesVo", "java", Some("modelRoutesVo")),
            ("self.items.iter()", "rust", Some("items")),
            ("Foo::<u8>::new()", "rust", Some("foo")),
            ("name.to_string()", "rust", Some("name")),
            ("userName", "python", Some("user_name")),
            ("a[0].isEmpty(b(c), d)", "java", Some("empty")),
            ("x.match", "python", Some("matchValue")),
            ("пользователь.имя()", "kotlin", Some("имя")),
            ("[1, 2]", "typescript", None),
            ("\"text\"", "rust", None),
        ] {
            assert_eq!(
                suggest_variable_name(expression, language).as_deref(),
                expected,
                "{expression}"
            );
        }
    }

    #[test]
    fn test_every_builtin_parses_and_expands() {
        let templates = builtin_postfix_templates();
        let ids = templates
            .iter()
            .map(|template| template.id.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(ids.len(), templates.len());

        // Characters with a meaning in snippets, templates or both.
        let expression = r"f(`${a}$b$END$`, '\\n}', {})";
        for template in &templates {
            let id = &template.id;
            assert!(is_postfix_key(&template.key), "{id}");
            assert!(!template.description.is_empty(), "{id}");
            let used = body_variables(&template.body);
            assert!(used.iter().any(|name| name == EXPRESSION_VARIABLE), "{id}");
            for variable in &template.variables {
                assert!(used.contains(&variable.name), "{id}: {}", variable.name);
            }

            let expansion = template.preview(expression).unwrap();
            assert_eq!(
                expansion.snippet.text.matches(expression).count(),
                1,
                "{id}"
            );
            assert!(!expansion.fields.iter().any(|name| name == "EXPR"), "{id}");
            assert_eq!(
                expansion.snippet.tabstops.len(),
                expansion.fields.len() + 1,
                "{id}"
            );
            let expected = template
                .variables
                .iter()
                .fold(template.body.clone(), |body, variable| {
                    body.replace(
                        &format!("${}$", variable.name),
                        variable.default_value.trim_matches('"'),
                    )
                })
                .replace("$TYPE$", "Type")
                .replace("$PAT$", "pattern")
                .replace("$END$", "")
                .replace('\t', "    ")
                .replace("$EXPR$", expression);
            assert_eq!(expansion.snippet.text, expected, "{id}");
        }
    }

    #[test]
    fn test_expansions() {
        let source = |id: &str, expression: &str| {
            let expansion = template(id).preview(expression).unwrap();
            expansion.snippet_source
        };
        assert_eq!(source("ts.const", "user"), "const ${1:value} = user;${0}");
        assert_eq!(
            source("zig.nn", "maybe"),
            "if (maybe) |${1:item}| {\n    ${0}\n\\}"
        );
        assert_eq!(source("java.not", "x > y"), "!(x > y)${0}");
        assert_eq!(source("java.not", "x.y"), "!x.y${0}");
        assert_eq!(source("java.par", "x > y"), "(x > y)${0}");
    }

    #[test]
    fn test_statement_templates_need_a_statement() {
        let expressions =
            [("b", false), ("a + b", true)].map(|(text, is_statement)| PostfixExpression {
                start: 0,
                text: text.into(),
                is_statement,
            });
        let applicable = |id: &str| {
            template(id)
                .applicable(&expressions)
                .map(|expression| expression.text.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(applicable("ts.if"), ["a + b"]);
        assert_eq!(applicable("ts.not"), ["b", "a + b"]);
    }

    #[test]
    fn test_index() {
        let keys = |index: &PostfixIndex, language: &str| {
            index
                .templates(language)
                .iter()
                .map(|template| template.key.clone())
                .collect::<Vec<_>>()
        };
        let id_of = |index: &PostfixIndex, language: &str, key: &str| {
            index
                .templates(language)
                .iter()
                .find(|template| template.key == key)
                .map(|template| template.id.clone())
        };

        let builtins = index(PostfixSettings::default());
        for language in [
            "typescript",
            "rust",
            "python",
            "go",
            "zig",
            "java",
            "kotlin",
        ] {
            let keys = keys(&builtins, language);
            for key in ["if", "not", "return", "par"] {
                assert!(keys.iter().any(|other| other == key), "{language}: {key}");
            }
        }
        assert!(builtins.has_key("sout") && !builtins.has_key("nothing"));
        assert!(builtins.templates("markdown").is_empty());

        let custom = |key: &str| PostfixTemplate {
            group: "ts".into(),
            key: key.into(),
            body: "when($EXPR$)$END$".into(),
            ..PostfixTemplate::default()
        };
        let mut settings = PostfixSettings {
            templates: IndexMap::from_iter([
                ("mine".to_string(), custom("if")),
                ("unusable".to_string(), custom("bad key")),
            ]),
            ..PostfixSettings::default()
        };
        let customized = index(settings.clone());
        assert_eq!(
            id_of(&customized, "typescriptreact", "if").as_deref(),
            Some("mine")
        );
        assert_eq!(id_of(&customized, "rust", "if").as_deref(), Some("rust.if"));
        assert!(!customized.has_key("bad key"));

        settings.disabled = vec!["mine".into(), "ts.not".into()];
        let disabled = index(settings.clone());
        assert_eq!(
            id_of(&disabled, "typescript", "if").as_deref(),
            Some("ts.if")
        );
        assert_eq!(id_of(&disabled, "typescript", "not"), None);

        settings.enabled = false;
        assert!(!index(settings).has_key("if"));
    }
}
