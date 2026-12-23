//! The postfix templates that ship with the editor.

use super::{PostfixGroup, PostfixTemplate};
use crate::builtins::{Variable, variable};

pub(super) struct Definition {
    key: &'static str,
    description: &'static str,
    body: &'static str,
    variables: &'static [Variable],
    is_statement: bool,
    wraps_compound: bool,
}

/// A template for any expression.
const fn expression(
    key: &'static str,
    description: &'static str,
    body: &'static str,
) -> Definition {
    Definition {
        key,
        description,
        body,
        variables: &[],
        is_statement: false,
        wraps_compound: false,
    }
}

/// A template for an expression that begins its line.
const fn statement(
    key: &'static str,
    description: &'static str,
    body: &'static str,
    variables: &'static [Variable],
) -> Definition {
    Definition {
        key,
        description,
        body,
        variables,
        is_statement: true,
        wraps_compound: false,
    }
}

impl Definition {
    const fn wrapping(mut self) -> Self {
        self.wraps_compound = true;
        self
    }
}

const NAME: Variable = variable("NAME")
    .expression("suggestVariableName()")
    .default("\"value\"");
const ITEM: Variable = variable("ITEM").default("\"item\"");
const GO_ITEM: Variable = variable("ITEM").default("\"v\"");
const KEY: Variable = variable("KEY").default("\"key\"");
const I: Variable = variable("I").default("\"i\"");

pub fn builtin_postfix_templates() -> Vec<PostfixTemplate> {
    POSTFIX_GROUPS
        .iter()
        .flat_map(|group| {
            group.templates.iter().map(|definition| PostfixTemplate {
                id: format!("{}.{}", group.id, definition.key),
                group: group.id.to_string(),
                key: definition.key.to_string(),
                description: definition.description.to_string(),
                body: definition.body.to_string(),
                variables: definition
                    .variables
                    .iter()
                    .map(Variable::to_template_variable)
                    .collect(),
                is_statement: definition.is_statement,
                wraps_compound: definition.wraps_compound,
                ..PostfixTemplate::default()
            })
        })
        .collect()
}

#[rustfmt::skip]
pub const POSTFIX_GROUPS: &[PostfixGroup] = &[
    PostfixGroup {
        id: "ts",
        title: "JavaScript / TypeScript",
        languages: &["typescript", "typescriptreact", "javascript", "javascriptreact", "vue", "svelte"],
        templates: &[
            statement("if", "if (expr)", "if ($EXPR$) {\n\t$END$\n}", &[]),
            statement("else", "if (!expr)", "if (!$EXPR$) {\n\t$END$\n}", &[]).wrapping(),
            expression("not", "!expr", "!$EXPR$$END$").wrapping(),
            statement("const", "const name = expr", "const $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("var", "const name = expr", "const $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("let", "let name = expr", "let $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("return", "return expr", "return $EXPR$;$END$", &[]),
            statement("log", "console.log(expr)", "console.log($EXPR$);$END$", &[]),
            expression("await", "await expr", "await $EXPR$$END$").wrapping(),
            expression("par", "(expr)", "($EXPR$)$END$"),
            statement("for", "for (const item of expr)", "for (const $ITEM$ of $EXPR$) {\n\t$END$\n}", &[ITEM]),
            statement("forin", "for (const key in expr)", "for (const $KEY$ in $EXPR$) {\n\t$END$\n}", &[KEY]),
            statement("fori", "for (let i = 0; i < expr; i++)", "for (let $I$ = 0; $I$ < $EXPR$; $I$++) {\n\t$END$\n}", &[I]),
            statement("nn", "if (expr != null)", "if ($EXPR$ != null) {\n\t$END$\n}", &[]),
            statement("notnull", "if (expr != null)", "if ($EXPR$ != null) {\n\t$END$\n}", &[]),
            statement("null", "if (expr == null)", "if ($EXPR$ == null) {\n\t$END$\n}", &[]),
            statement("try", "try { expr } catch", "try {\n\t$EXPR$;$END$\n} catch (e) {\n\t\n}", &[]),
            expression("cast", "(expr as Type)", "($EXPR$ as $TYPE$)$END$"),
            expression("typeof", "typeof expr", "typeof $EXPR$$END$").wrapping(),
            statement("throw", "throw expr", "throw $EXPR$;$END$", &[]),
        ],
    },
    PostfixGroup {
        id: "rust",
        title: "Rust",
        languages: &["rust"],
        templates: &[
            statement("if", "if expr", "if $EXPR$ {\n\t$END$\n}", &[]),
            statement("else", "if !expr", "if !$EXPR$ {\n\t$END$\n}", &[]).wrapping(),
            expression("not", "!expr", "!$EXPR$$END$").wrapping(),
            statement("let", "let name = expr;", "let $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("letm", "let mut name = expr;", "let mut $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("match", "match expr", "match $EXPR$ {\n\t$PAT$ => $END$,\n}", &[]),
            statement("while", "while expr", "while $EXPR$ {\n\t$END$\n}", &[]),
            statement("for", "for item in expr", "for $ITEM$ in $EXPR$ {\n\t$END$\n}", &[ITEM]),
            statement("return", "return expr;", "return $EXPR$;$END$", &[]),
            statement("println", "println!(\"{:?}\", expr)", "println!(\"{:?}\", $EXPR$);$END$", &[]),
            expression("dbg", "dbg!(expr)", "dbg!($EXPR$)$END$"),
            expression("ok", "Ok(expr)", "Ok($EXPR$)$END$"),
            expression("err", "Err(expr)", "Err($EXPR$)$END$"),
            expression("some", "Some(expr)", "Some($EXPR$)$END$"),
            expression("box", "Box::new(expr)", "Box::new($EXPR$)$END$"),
            expression("ref", "&expr", "&$EXPR$$END$").wrapping(),
            expression("refm", "&mut expr", "&mut $EXPR$$END$").wrapping(),
            expression("par", "(expr)", "($EXPR$)$END$"),
            statement("iflet", "if let Some(x) = expr", "if let Some($ITEM$) = $EXPR$ {\n\t$END$\n}", &[ITEM]),
        ],
    },
    PostfixGroup {
        id: "py",
        title: "Python",
        languages: &["python"],
        templates: &[
            statement("if", "if expr:", "if $EXPR$:\n\t$END$", &[]),
            statement("ifn", "if expr is None:", "if $EXPR$ is None:\n\t$END$", &[]),
            statement("ifnn", "if expr is not None:", "if $EXPR$ is not None:\n\t$END$", &[]),
            statement("nn", "if expr is not None:", "if $EXPR$ is not None:\n\t$END$", &[]),
            statement("null", "if expr is None:", "if $EXPR$ is None:\n\t$END$", &[]),
            expression("not", "not expr", "not $EXPR$$END$").wrapping(),
            statement("var", "name = expr", "$NAME$ = $EXPR$$END$", &[NAME]),
            statement("return", "return expr", "return $EXPR$$END$", &[]),
            statement("print", "print(expr)", "print($EXPR$)$END$", &[]),
            statement("for", "for item in expr:", "for $ITEM$ in $EXPR$:\n\t$END$", &[ITEM]),
            statement("fori", "for i in range(expr):", "for $I$ in range($EXPR$):\n\t$END$", &[I]),
            statement("while", "while expr:", "while $EXPR$:\n\t$END$", &[]),
            expression("len", "len(expr)", "len($EXPR$)$END$"),
            expression("par", "(expr)", "($EXPR$)$END$"),
            expression("await", "await expr", "await $EXPR$$END$").wrapping(),
            statement("try", "try: expr except", "try:\n\t$EXPR$$END$\nexcept Exception as e:\n\traise", &[]),
        ],
    },
    PostfixGroup {
        id: "go",
        title: "Go",
        languages: &["go"],
        templates: &[
            statement("if", "if expr {}", "if $EXPR$ {\n\t$END$\n}", &[]),
            statement("else", "if !expr {}", "if !$EXPR$ {\n\t$END$\n}", &[]).wrapping(),
            expression("not", "!expr", "!$EXPR$$END$").wrapping(),
            statement("var", "name := expr", "$NAME$ := $EXPR$$END$", &[NAME]),
            statement("return", "return expr", "return $EXPR$$END$", &[]),
            statement("print", "fmt.Println(expr)", "fmt.Println($EXPR$)$END$", &[]),
            statement("for", "for _, v := range expr", "for _, $ITEM$ := range $EXPR$ {\n\t$END$\n}", &[GO_ITEM]),
            statement("fori", "for i := 0; i < expr; i++", "for $I$ := 0; $I$ < $EXPR$; $I$++ {\n\t$END$\n}", &[I]),
            statement("nn", "if expr != nil", "if $EXPR$ != nil {\n\t$END$\n}", &[]),
            statement("null", "if expr == nil", "if $EXPR$ == nil {\n\t$END$\n}", &[]),
            expression("par", "(expr)", "($EXPR$)$END$"),
            expression("len", "len(expr)", "len($EXPR$)$END$"),
        ],
    },
    PostfixGroup {
        id: "zig",
        title: "Zig",
        languages: &["zig"],
        templates: &[
            statement("if", "if (expr)", "if ($EXPR$) {\n\t$END$\n}", &[]),
            expression("not", "!expr", "!$EXPR$$END$").wrapping(),
            statement("const", "const name = expr;", "const $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("var", "var name = expr;", "var $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("return", "return expr;", "return $EXPR$;$END$", &[]),
            statement("try", "try expr;", "try $EXPR$;$END$", &[]),
            statement("defer", "defer expr;", "defer $EXPR$;$END$", &[]),
            statement("nn", "if (expr) |item|", "if ($EXPR$) |$ITEM$| {\n\t$END$\n}", &[ITEM]),
            statement("null", "if (expr == null)", "if ($EXPR$ == null) {\n\t$END$\n}", &[]),
            statement("switch", "switch (expr)", "switch ($EXPR$) {\n\t$END$\n}", &[]),
            statement("print", "std.debug.print(\"{any}\\n\", .{expr})", "std.debug.print(\"{any}\\n\", .{$EXPR$});$END$", &[]),
            expression("par", "(expr)", "($EXPR$)$END$"),
        ],
    },
    PostfixGroup {
        id: "java",
        title: "Java",
        languages: &["java"],
        templates: &[
            statement("if", "if (expr)", "if ($EXPR$) {\n\t$END$\n}", &[]),
            statement("else", "if (!expr)", "if (!$EXPR$) {\n\t$END$\n}", &[]).wrapping(),
            expression("not", "!expr", "!$EXPR$$END$").wrapping(),
            statement("var", "T name = expr;", "var $NAME$ = $EXPR$;$END$", &[NAME]),
            statement("return", "return expr;", "return $EXPR$;$END$", &[]),
            statement("sout", "System.out.println(expr)", "System.out.println($EXPR$);$END$", &[]),
            statement("for", "for (var item : expr)", "for (var $ITEM$ : $EXPR$) {\n\t$END$\n}", &[ITEM]),
            statement("fori", "for (int i = 0; i < expr; i++)", "for (int $I$ = 0; $I$ < $EXPR$; $I$++) {\n\t$END$\n}", &[I]),
            statement("nn", "if (expr != null)", "if ($EXPR$ != null) {\n\t$END$\n}", &[]),
            statement("null", "if (expr == null)", "if ($EXPR$ == null) {\n\t$END$\n}", &[]),
            statement("while", "while (expr)", "while ($EXPR$) {\n\t$END$\n}", &[]),
            expression("par", "(expr)", "($EXPR$)$END$"),
            expression("cast", "((Type) expr)", "(($TYPE$) $EXPR$)$END$").wrapping(),
            statement("try", "try { expr } catch", "try {\n\t$EXPR$;$END$\n} catch (Exception e) {\n\tthrow new RuntimeException(e);\n}", &[]),
            statement("throw", "throw expr;", "throw $EXPR$;$END$", &[]),
        ],
    },
    PostfixGroup {
        id: "kt",
        title: "Kotlin",
        languages: &["kotlin"],
        templates: &[
            statement("if", "if (expr)", "if ($EXPR$) {\n\t$END$\n}", &[]),
            statement("else", "if (!expr)", "if (!$EXPR$) {\n\t$END$\n}", &[]).wrapping(),
            expression("not", "!expr", "!$EXPR$$END$").wrapping(),
            statement("val", "val name = expr", "val $NAME$ = $EXPR$$END$", &[NAME]),
            statement("var", "var name = expr", "var $NAME$ = $EXPR$$END$", &[NAME]),
            statement("return", "return expr", "return $EXPR$$END$", &[]),
            statement("sout", "println(expr)", "println($EXPR$)$END$", &[]),
            statement("for", "for (item in expr)", "for ($ITEM$ in $EXPR$) {\n\t$END$\n}", &[ITEM]),
            statement("fori", "for (i in 0 until expr)", "for ($I$ in 0 until $EXPR$) {\n\t$END$\n}", &[I]),
            statement("nn", "if (expr != null)", "if ($EXPR$ != null) {\n\t$END$\n}", &[]),
            statement("null", "if (expr == null)", "if ($EXPR$ == null) {\n\t$END$\n}", &[]),
            expression("let", "expr?.let { }", "$EXPR$?.let {\n\t$END$\n}").wrapping(),
            statement("while", "while (expr)", "while ($EXPR$) {\n\t$END$\n}", &[]),
            expression("par", "(expr)", "($EXPR$)$END$"),
            expression("cast", "(expr as Type)", "($EXPR$ as $TYPE$)$END$"),
            statement("try", "try { expr } catch", "try {\n\t$EXPR$$END$\n} catch (e: Exception) {\n\tthrow e\n}", &[]),
            statement("when", "when (expr)", "when ($EXPR$) {\n\t$END$\n}", &[]),
        ],
    },
];
