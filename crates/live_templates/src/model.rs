use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use serde::{Deserialize, Serialize};
use snippet::Snippet;

use crate::expression::{Expression, TemplateFunctions};

/// A template whose body uses IntelliJ's syntax: `$NAME$` is a variable (repeated occurrences are
/// linked), `$END$` the final caret, `$SELECTION$` the text being surrounded and `$$` a dollar
/// sign. Leading tabs in body lines are indentation units relative to the line the template is
/// expanded on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveTemplate {
    /// Stable identity. In the user's file this is the key the template is stored under.
    #[serde(skip)]
    pub id: String,
    #[serde(default)]
    pub group: String,
    pub abbreviation: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    /// Language identifiers as returned by [`crate::language_id`], or `any`.
    pub contexts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<TemplateVariable>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub scope: TemplateScope,
    /// Fields this version does not know, kept so that saving does not drop them.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

fn enabled_by_default() -> bool {
    true
}

impl Default for LiveTemplate {
    fn default() -> Self {
        Self {
            id: String::new(),
            group: String::new(),
            abbreviation: String::new(),
            description: String::new(),
            body: String::new(),
            contexts: Vec::new(),
            variables: Vec::new(),
            enabled: enabled_by_default(),
            scope: TemplateScope::default(),
            other: serde_json::Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateVariable {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expression: String,
    /// Used when the expression is empty or yields nothing.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default_value: String,
    /// Don't stop at the variable when it has a value.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skip_if_defined: bool,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateScope {
    /// Everywhere except in strings and comments.
    #[default]
    Code,
    Any,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Variable(String),
    End,
    Selection,
}

pub fn parse_body(body: &str) -> Vec<Segment> {
    fn flush(text: &mut String, segments: &mut Vec<Segment>) {
        if !text.is_empty() {
            segments.push(Segment::Text(std::mem::take(text)));
        }
    }

    let mut segments = Vec::new();
    let mut text = String::new();
    let mut rest = body;
    while let Some((before, after_dollar)) = rest.split_once('$') {
        text.push_str(before);
        if let Some(after_escape) = after_dollar.strip_prefix('$') {
            text.push('$');
            rest = after_escape;
            continue;
        }
        let Some((name, after_variable)) = after_dollar
            .split_once('$')
            .filter(|(name, _)| is_variable_name(name))
        else {
            text.push('$');
            rest = after_dollar;
            continue;
        };
        flush(&mut text, &mut segments);
        segments.push(match name {
            "END" => Segment::End,
            "SELECTION" => Segment::Selection,
            name => Segment::Variable(name.to_string()),
        });
        rest = after_variable;
    }
    text.push_str(rest);
    flush(&mut text, &mut segments);
    segments
}

fn is_variable_name(name: &str) -> bool {
    name.starts_with(|character: char| character.is_ascii_alphabetic() || character == '_')
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// Variable names in order of first appearance, without `END` and `SELECTION`.
pub fn body_variables(body: &str) -> Vec<String> {
    let mut names = Vec::new();
    for segment in parse_body(body) {
        if let Segment::Variable(name) = segment
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

pub fn uses_selection(body: &str) -> bool {
    parse_body(body).contains(&Segment::Selection)
}

/// The text `$SELECTION$` stands for.
#[derive(Clone, Copy, Debug)]
pub struct SurroundedText<'a> {
    /// Starts at the first character after the first line's indentation.
    pub text: &'a str,
    /// The first line's indentation, stripped from the later lines.
    pub indentation: &'a str,
}

/// Where a template is being expanded.
pub struct ExpansionContext<'a> {
    pub functions: &'a dyn TemplateFunctions,
    pub selection: Option<SurroundedText<'a>>,
    /// Variables that already have a value, which is inserted as it is and cannot be edited.
    pub predefined: &'a [(&'a str, &'a str)],
    /// Indentation of the line the template is expanded on.
    pub line_indentation: &'a str,
    /// What one leading tab of the body stands for.
    pub indentation_unit: &'a str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expansion {
    pub snippet: Snippet,
    /// The source `snippet` was parsed from.
    pub snippet_source: String,
    /// Names of the editable variables, in tab order.
    pub fields: Vec<String>,
    /// For each field, whether it asks for completion, as `complete()` does.
    pub completing: Vec<bool>,
}

pub fn expand(template: &LiveTemplate, context: &ExpansionContext) -> Result<Expansion> {
    expand_with_fields(template, context, &HashSet::default())
}

/// Expands a template at several carets so that all expansions have the same fields: a variable
/// that is editable at one of them is editable at all.
pub fn expand_each(
    template: &LiveTemplate,
    contexts: &[ExpansionContext],
) -> Result<Vec<Expansion>> {
    let expansions = contexts
        .iter()
        .map(|context| expand(template, context))
        .collect::<Result<Vec<_>>>()?;
    let editable = expansions
        .iter()
        .flat_map(|expansion| expansion.fields.iter().cloned())
        .collect::<HashSet<_>>();
    if expansions
        .iter()
        .all(|expansion| expansion.fields.len() == editable.len())
    {
        return Ok(expansions);
    }
    contexts
        .iter()
        .map(|context| expand_with_fields(template, context, &editable))
        .collect()
}

struct Field {
    number: usize,
    choices: Vec<String>,
}

fn expand_with_fields(
    template: &LiveTemplate,
    context: &ExpansionContext,
    always_editable: &HashSet<String>,
) -> Result<Expansion> {
    let segments = parse_body(&indent_body(
        &template.body,
        context.line_indentation,
        context.indentation_unit,
    ));
    let used_names = body_variables(&template.body);
    let declared = template
        .variables
        .iter()
        .map(|variable| (variable.name.as_str(), variable))
        .collect::<HashMap<_, _>>();

    let mut tab_order: Vec<&str> = Vec::new();
    for name in template
        .variables
        .iter()
        .map(|variable| &variable.name)
        .filter(|name| used_names.contains(name))
        .chain(&used_names)
    {
        if !tab_order.contains(&name.as_str()) {
            tab_order.push(name);
        }
    }

    let mut values = context
        .predefined
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect::<HashMap<_, _>>();
    tab_order.retain(|name| !values.contains_key(*name));
    let mut fields: HashMap<&str, Field> = HashMap::default();
    let mut field_names = Vec::new();
    let mut completing = Vec::new();
    for name in tab_order {
        let variable = declared.get(name).copied();
        let expression = variable.and_then(|variable| Expression::parse(&variable.expression));
        let evaluated = expression
            .as_ref()
            .and_then(|expression| expression.evaluate(context.functions, &values));
        let is_evaluated = evaluated.is_some();
        let mut value = evaluated.unwrap_or_default();
        if value.is_empty()
            && let Some(variable) = variable
        {
            value = Expression::parse(&variable.default_value)
                .and_then(|expression| expression.evaluate(context.functions, &values))
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| unquote(&variable.default_value).to_string());
        }

        let skipped = variable.is_some_and(|variable| variable.skip_if_defined)
            && (is_evaluated || !value.is_empty())
            && !always_editable.contains(name);
        if !skipped {
            let choices = expression
                .as_ref()
                .and_then(|expression| expression.choices(context.functions, &values))
                .filter(|choices| choices.first() == Some(&value))
                .unwrap_or_default();
            field_names.push(name.to_string());
            completing.push(expression.is_some_and(|expression| expression.asks_for_completion()));
            fields.insert(
                name,
                Field {
                    number: field_names.len(),
                    choices,
                },
            );
        }
        if is_evaluated || !value.is_empty() {
            values.insert(name.to_string(), value);
        }
    }

    let mut source = String::new();
    let mut has_end = false;
    let mut line_prefix = context.line_indentation.to_string();
    for (index, segment) in segments.iter().enumerate() {
        match segment {
            Segment::Text(text) => {
                source.push_str(&escape_text(text));
                if let Some((_, last_line)) = text.rsplit_once('\n') {
                    line_prefix = leading_whitespace(last_line).to_string();
                } else if index == 0 {
                    line_prefix.push_str(leading_whitespace(text));
                }
            }
            Segment::End => {
                if !has_end {
                    source.push_str("${0}");
                }
                has_end = true;
            }
            Segment::Selection => {
                if let Some(selection) = context.selection {
                    let lines = dedent(selection.text, Some(selection.indentation));
                    for (index, line) in lines.iter().enumerate() {
                        if index > 0 {
                            source.push('\n');
                            if !line.is_empty() {
                                source.push_str(&line_prefix);
                            }
                        }
                        source.push_str(&escape_text(line));
                    }
                }
            }
            Segment::Variable(name) => {
                let value = values.get(name).map(String::as_str).unwrap_or_default();
                match fields.get(name.as_str()) {
                    None => source.push_str(&escape_text(value)),
                    Some(Field { number, choices }) if choices.len() > 1 => {
                        let choices = choices.iter().map(|choice| escape_choice(choice));
                        source.push_str(&format!(
                            "${{{number}|{}|}}",
                            choices.collect::<Vec<_>>().join(",")
                        ));
                    }
                    Some(Field { number, .. }) if value.is_empty() => {
                        source.push_str(&format!("${{{number}}}"));
                    }
                    Some(Field { number, .. }) => {
                        source.push_str(&format!("${{{number}:{}}}", escape_text(value)));
                    }
                }
            }
        }
    }
    if !has_end {
        source.push_str("${0}");
    }

    let snippet = Snippet::parse(&source)
        .with_context(|| format!("expanding live template {:?}", template.abbreviation))?;
    Ok(Expansion {
        snippet,
        snippet_source: source,
        fields: field_names,
        completing,
    })
}

fn escape_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '\\' | '$' | '}') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn escape_choice(choice: &str) -> String {
    let mut escaped = String::with_capacity(choice.len());
    for character in choice.chars() {
        if matches!(character, '\\' | ',' | '|') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn unquote(text: &str) -> &str {
    let text = text.strip_prefix('"').unwrap_or(text);
    text.strip_suffix('"').unwrap_or(text)
}

fn leading_whitespace(line: &str) -> &str {
    line.split_at(line.len() - line.trim_start_matches([' ', '\t']).len())
        .0
}

fn indent_body(body: &str, line_indentation: &str, indentation_unit: &str) -> String {
    let body = body.replace("\r\n", "\n");
    let mut indented = String::with_capacity(body.len());
    for (index, line) in body.split('\n').enumerate() {
        if index > 0 {
            indented.push('\n');
            if !line.is_empty() {
                indented.push_str(line_indentation);
            }
        }
        let content = line.trim_start_matches('\t');
        for _ in 0..line.len() - content.len() {
            indented.push_str(indentation_unit);
        }
        indented.push_str(content);
    }
    indented
}

fn dedent<'a>(text: &'a str, indentation: Option<&'a str>) -> Vec<&'a str> {
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect::<Vec<_>>();
    if lines.len() > 1 && lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }

    let common_indentation = lines
        .iter()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| leading_whitespace(line))
        .reduce(common_prefix);
    let stripped = match (indentation, common_indentation) {
        (Some(indentation), Some(common)) => common_prefix(indentation, common),
        (indentation, common) => common.or(indentation).unwrap_or_default(),
    };
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            if index == 0 {
                line.trim_start()
            } else {
                line.strip_prefix(stripped)
                    .unwrap_or_else(|| line.trim_start())
            }
        })
        .collect()
}

fn common_prefix<'a>(left: &'a str, right: &str) -> &'a str {
    let length = left
        .bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    // Only ever called with ASCII whitespace.
    left.get(..length).unwrap_or_default()
}

/// A template body that inserts `text` as it is, without the indentation its lines share.
pub fn body_from_text(text: &str, indentation: Option<&str>) -> String {
    dedent(text, indentation).join("\n").replace('$', "$$")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::builtin_templates;

    struct Functions(HashMap<&'static str, &'static str>);

    impl TemplateFunctions for Functions {
        fn call(&self, function: &str) -> Option<String> {
            self.0.get(function).map(|value| value.to_string())
        }
    }

    fn variable(name: &str, expression: &str, default_value: &str) -> TemplateVariable {
        TemplateVariable {
            name: name.to_string(),
            expression: expression.to_string(),
            default_value: default_value.to_string(),
            ..TemplateVariable::default()
        }
    }

    fn template(body: &str, variables: Vec<TemplateVariable>) -> LiveTemplate {
        LiveTemplate {
            body: body.to_string(),
            variables,
            ..LiveTemplate::default()
        }
    }

    fn builtin(id: &str) -> LiveTemplate {
        builtin_templates()
            .into_iter()
            .find(|template| template.id == id)
            .unwrap_or_else(|| panic!("no built-in template {id}"))
    }

    #[track_caller]
    fn expand_with(
        template: &LiveTemplate,
        functions: &[(&'static str, &'static str)],
        selection: Option<SurroundedText>,
        line_indentation: &str,
    ) -> Expansion {
        expand(
            template,
            &ExpansionContext {
                functions: &Functions(functions.iter().copied().collect()),
                selection,
                predefined: &[],
                line_indentation,
                indentation_unit: "\t",
            },
        )
        .unwrap()
    }

    #[track_caller]
    fn expand_plain(template: &LiveTemplate) -> Expansion {
        expand_with(template, &[], None, "")
    }

    fn ranges(expansion: &Expansion, tabstop: usize) -> Vec<(isize, isize)> {
        expansion.snippet.tabstops[tabstop]
            .ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect()
    }

    #[test]
    fn test_parse_body() {
        assert_eq!(
            parse_body("a $X$ $$ $END$ $SELECTION$ $ b"),
            [
                Segment::Text("a ".into()),
                Segment::Variable("X".into()),
                Segment::Text(" $ ".into()),
                Segment::End,
                Segment::Text(" ".into()),
                Segment::Selection,
                Segment::Text(" $ b".into()),
            ]
        );
        assert_eq!(
            body_variables("for ($I$ = 0; $I$ < $N$; $I$++) $END$"),
            ["I", "N"]
        );
        assert_eq!(
            parse_body("$5 and $é$"),
            [Segment::Text("$5 and $é$".into())]
        );
    }

    #[test]
    fn test_expansion_numbers_and_links_fields() {
        let expansion = expand_plain(&template(
            "for (let $I$ = 0; $I$ < $N$; $I$++) {\n\t$END$\n}",
            vec![variable("I", "", "\"i\"")],
        ));
        assert_eq!(
            expansion.snippet_source,
            "for (let ${1:i} = 0; ${1:i} < ${2}; ${1:i}++) {\n\t${0}\n\\}"
        );
        assert_eq!(
            expansion.snippet.text,
            "for (let i = 0; i < ; i++) {\n\t\n}"
        );
        assert_eq!(ranges(&expansion, 0), [(9, 10), (16, 17), (22, 23)]);
        assert_eq!(ranges(&expansion, 1), [(20, 20)]);
        assert_eq!(ranges(&expansion, 2), [(30, 30)]);
    }

    #[test]
    fn test_final_caret_is_appended_without_end() {
        let expansion = expand_plain(&template("console.log()", vec![]));
        assert_eq!(expansion.snippet_source, "console.log()${0}");
    }

    #[test]
    fn test_special_characters_survive() {
        let body = r#"$$x ${1:a} \n \$$ } {} \\ $$$V$ `|,"#;
        let expansion = expand_plain(&template(body, vec![variable("V", "", r#""a\\}$b""#)]));
        assert_eq!(
            expansion.snippet.text,
            r#"$x ${1:a} \n \$ } {} \\ $a\}$b `|,"#
        );
        assert_eq!(expansion.fields, ["V"]);
        assert_eq!(expansion.snippet.tabstops.len(), 2);
    }

    #[test]
    fn test_skip_if_defined() {
        let skipped = |name: &str, expression: &str| TemplateVariable {
            skip_if_defined: true,
            ..variable(name, expression, "")
        };
        let expansion = expand_with(
            &template(
                "print(\"$C$.$M$\");",
                vec![skipped("C", "className()"), skipped("M", "methodName()")],
            ),
            &[("className", "Foo")],
            None,
            "",
        );
        assert_eq!(expansion.snippet_source, "print(\"Foo.${1}\");${0}");
        assert_eq!(expansion.fields, ["M"]);

        let expansion = expand_with(
            &builtin("any.todo"),
            &[("commentStart", ""), ("commentEnd", "")],
            None,
            "",
        );
        assert_eq!(expansion.snippet_source, "TODO: ${0}");
    }

    #[test]
    fn test_expansions_at_several_carets_share_fields() {
        let template = template(
            "log($NAME$, $VALUE$)$END$",
            vec![TemplateVariable {
                skip_if_defined: true,
                ..variable("NAME", "className()", "")
            }],
        );
        let outside = Functions(HashMap::default());
        let inside = Functions(HashMap::from_iter([("className", "A")]));
        let context = |functions| ExpansionContext {
            functions,
            selection: None,
            predefined: &[],
            line_indentation: "",
            indentation_unit: "\t",
        };
        let expansions = expand_each(&template, &[context(&outside), context(&inside)]).unwrap();
        assert_eq!(expansions[0].snippet_source, "log(${1}, ${2})${0}");
        assert_eq!(expansions[1].snippet_source, "log(${1:A}, ${2})${0}");
    }

    #[test]
    fn test_completing_fields_and_choices() {
        let expansion = expand_plain(&template(
            "update $table$ set $col$ = $value$ where $END$",
            vec![
                variable("table", "dbObjectName()", ""),
                variable("col", "complete()", ""),
                variable("value", "", ""),
            ],
        ));
        assert_eq!(expansion.completing, [true, true, false]);

        let expansion = expand_plain(&template(
            "$KIND$",
            vec![variable("KIND", r#"enum("a,b", "c|d", "e\\f")"#, "")],
        ));
        assert_eq!(expansion.snippet.text, "a,b");
        assert_eq!(
            expansion.snippet.tabstops[0].choices,
            Some(vec!["a,b".into(), "c|d".into(), r"e\f".into()])
        );
    }

    #[test]
    fn test_unsupported_function_falls_back_to_the_default() {
        let expansion = expand_plain(&template(
            "$A$ $B$",
            vec![
                variable("A", "groovyScript(\"1\")", "\"fallback\""),
                variable("B", "broken(", "plain text"),
            ],
        ));
        assert_eq!(expansion.snippet.text, "fallback plain text");
    }

    #[test]
    fn test_selection_is_indented_relative_to_the_template() {
        let expansion = expand_with(
            &template("if ($C$) {\n\t$SELECTION$\n}$END$", vec![]),
            &[],
            Some(SurroundedText {
                text: "foo();\n    if (x) {\n\n        bar(\"$\\\\\");\n    }",
                indentation: "    ",
            }),
            "    ",
        );
        assert_eq!(
            expansion.snippet.text,
            "if () {\n    \tfoo();\n    \tif (x) {\n\n    \t    bar(\"$\\\\\");\n    \t}\n    }"
        );
    }

    #[test]
    fn test_line_indentation() {
        let expansion = expand_with(&builtin("rust.tmod"), &[], None, "  ");
        assert_eq!(
            expansion.snippet.text,
            "#[cfg(test)]\n  mod tests {\n  \tuse super::*;\n\n  \t#[test]\n  \tfn it_works() {\n  \t\t\n  \t}\n  }"
        );
    }

    #[test]
    fn test_builtin_expansions() {
        for (id, text, fields) in [
            ("java.St", "String ", vec![]),
            ("java.psfi", "public static final int ", vec![]),
            ("java.soutc", "System.out::println", vec![]),
            ("java.else-if", "else if () {\n\t\n}", vec!["CONDITION"]),
            (
                "kt.maino",
                "@JvmStatic\nfun main(args: Array<String>) {\n\t\n}",
                vec![],
            ),
            ("kt.fun0", "fun (): Unit {\n\t\n}", vec!["NAME", "RETURN"]),
            (
                "kt.fun2",
                "fun (x: Any, y: Any): Unit {\n\t\n}",
                vec![
                    "NAME",
                    "PARAM1",
                    "PARAM1TYPE",
                    "PARAM2",
                    "PARAM2TYPE",
                    "RETURN",
                ],
            ),
            ("kt.closure", "{ x -> x }", vec!["PARAM", "PARAM_COPY"]),
            (
                "php.fore",
                "foreach ( as $value) {\n\t\n}",
                vec!["ITERABLE", "VALUE"],
            ),
            (
                "php.forek",
                "foreach ( as $key => $value) {\n\t\n}",
                vec!["ITERABLE", "KEY", "VALUE"],
            ),
            (
                "php.prosf",
                "protected static function ()\n{\n\t\n}",
                vec!["NAME", "PARAMETERS"],
            ),
            ("go.pf", "fmt.Printf(\"\\n\", )", vec!["FMT"]),
        ] {
            let expansion = expand_plain(&builtin(id));
            assert_eq!(expansion.snippet.text, text, "{id}");
            assert_eq!(expansion.fields, fields, "{id}");
        }

        let guard = expand_with(
            &builtin("c.incg"),
            &[("fileName", "my_widget.hpp")],
            None,
            "",
        );
        assert_eq!(
            guard.snippet.text,
            "#ifndef MY_WIDGET_HPP\n#define MY_WIDGET_HPP\n\n\n\n#endif // MY_WIDGET_HPP"
        );

        let component = expand_with(
            &builtin("ts.rafce.tsx"),
            &[("fileNameWithoutExtension", "user-card")],
            None,
            "",
        );
        assert_eq!(
            component.snippet.text,
            "type Props = {};\n\nconst UserCard = ({}: Props) => {\n\treturn (\n\t\t<div>\n\t\t\t\n\t\t</div>\n\t);\n};\n\nexport default UserCard;"
        );
    }

    #[test]
    fn test_every_builtin_parses_and_expands() {
        let templates = builtin_templates();
        let ids = templates
            .iter()
            .map(|template| template.id.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(ids.len(), templates.len());

        for template in &templates {
            let id = &template.id;
            assert!(!template.description.is_empty(), "{id}");
            assert!(!template.contexts.is_empty(), "{id}");

            let used = body_variables(&template.body);
            for variable in &template.variables {
                assert!(used.contains(&variable.name), "{id}: {}", variable.name);
                for expression in [&variable.expression, &variable.default_value] {
                    assert_eq!(
                        crate::unsupported_functions(expression),
                        Vec::<String>::new(),
                        "{id}"
                    );
                }
            }

            let expansion = expand_with(
                template,
                &[],
                Some(SurroundedText {
                    text: "one {\n  $two\n}",
                    indentation: "",
                }),
                "  ",
            );
            assert_eq!(
                expansion.snippet.tabstops.len(),
                expansion.fields.len() + 1,
                "{id}"
            );

            let mut expected = String::new();
            for segment in parse_body(&indent_body(&template.body, "  ", "\t")) {
                match segment {
                    Segment::Text(text) => expected.push_str(&text),
                    Segment::Variable(name) => {
                        let default_value = template
                            .variables
                            .iter()
                            .find(|variable| variable.name == name)
                            .map(|variable| match variable.expression.as_str() {
                                "PARAM" => "x",
                                "date()" => "DATE",
                                _ => unquote(&variable.default_value),
                            });
                        expected.push_str(default_value.unwrap_or_default());
                    }
                    Segment::Selection => {
                        let line = expected.rsplit('\n').next().unwrap_or_default();
                        let prefix = if expected.contains('\n') {
                            leading_whitespace(line).to_string()
                        } else {
                            "  ".to_string()
                        };
                        expected.push_str(&format!("one {{\n{prefix}  $two\n{prefix}}}"));
                    }
                    Segment::End => {}
                }
            }
            if id == "any.date" {
                assert_eq!(expansion.snippet.text.len(), "2026-01-31".len());
            } else {
                assert_eq!(expansion.snippet.text, expected, "{id}");
            }
        }
    }

    #[test]
    fn test_body_from_text() {
        let body = body_from_text("if ($a) {\n      echo \"$a$\";\n    }\n", Some("    "));
        assert_eq!(body, "if ($$a) {\n  echo \"$$a$$\";\n}");
        assert!(body_variables(&body).is_empty());
        assert_eq!(
            expand_plain(&template(&body, vec![])).snippet.text,
            "if ($a) {\n  echo \"$a$\";\n}"
        );
        assert_eq!(
            parse_body(&body_from_text("$END$ $SELECTION$", None)),
            [Segment::Text("$END$ $SELECTION$".into())]
        );
        assert_eq!(body_from_text("a\n\t\tb\n\t\t\tc", None), "a\nb\n\tc");
        assert_eq!(body_from_text("single", None), "single");
    }
}
