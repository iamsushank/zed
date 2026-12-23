//! The fixed `if`, `while`, `try`, … wrappers that Surround With lists above the live templates
//! that use `$SELECTION$`. Their bodies use the live template syntax.

use collections::HashSet;

use crate::model::{LiveTemplate, TemplateVariable};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurrounderKind {
    /// Wraps whole lines.
    Statement,
    /// Wraps a selection within a line.
    Expression,
}

#[derive(Debug)]
pub struct Surrounder {
    pub description: &'static str,
    pub kind: SurrounderKind,
    body: &'static str,
    /// Variables with their default values.
    variables: &'static [(&'static str, &'static str)],
}

impl Surrounder {
    pub fn template(&self) -> LiveTemplate {
        LiveTemplate {
            abbreviation: self.description.to_string(),
            body: self.body.to_string(),
            variables: self
                .variables
                .iter()
                .map(|(name, default_value)| TemplateVariable {
                    name: name.to_string(),
                    default_value: default_value.to_string(),
                    ..TemplateVariable::default()
                })
                .collect(),
            ..LiveTemplate::default()
        }
    }
}

const fn statement(
    description: &'static str,
    body: &'static str,
    variables: &'static [(&'static str, &'static str)],
) -> Surrounder {
    Surrounder {
        description,
        kind: SurrounderKind::Statement,
        body,
        variables,
    }
}

const fn expression(description: &'static str, body: &'static str) -> Surrounder {
    Surrounder {
        description,
        kind: SurrounderKind::Expression,
        body,
        variables: &[],
    }
}

/// What is about to be surrounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurroundSelection {
    /// The text covers whole lines, or is the statement or line at a caret.
    pub lines: bool,
    /// The text is a selected part of a single line.
    pub inline: bool,
}

pub fn surrounders_for(
    language: &str,
    selection: SurroundSelection,
) -> impl Iterator<Item = &'static Surrounder> {
    SURROUNDERS
        .iter()
        .find(|(languages, _)| languages.contains(&language))
        .map(|(_, surrounders)| *surrounders)
        .unwrap_or_default()
        .iter()
        .filter(move |surrounder| match surrounder.kind {
            SurrounderKind::Statement => selection.lines || !selection.inline,
            SurrounderKind::Expression => selection.inline,
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurroundMnemonic {
    pub key: char,
    /// For templates, the byte offset of the character in the abbreviation.
    pub abbreviation_offset: Option<usize>,
}

/// The keys that pick an entry of the Surround With popup. Surrounders get 1–9, 0 and then A–Z;
/// each template gets the first character of its abbreviation that is not taken yet.
pub fn assign_mnemonics<'a>(
    surrounder_count: usize,
    abbreviations: impl IntoIterator<Item = &'a str>,
) -> Vec<Option<SurroundMnemonic>> {
    let mut mnemonics = "1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ"
        .chars()
        .map(|key| {
            Some(SurroundMnemonic {
                key,
                abbreviation_offset: None,
            })
        })
        .chain(std::iter::repeat(None))
        .take(surrounder_count)
        .collect::<Vec<_>>();
    let mut used = mnemonics
        .iter()
        .flatten()
        .map(|mnemonic| mnemonic.key)
        .collect::<HashSet<_>>();
    for abbreviation in abbreviations {
        mnemonics.push(
            abbreviation
                .char_indices()
                .find(|(_, key)| used.insert(key.to_ascii_uppercase()))
                .map(|(offset, key)| SurroundMnemonic {
                    key,
                    abbreviation_offset: Some(offset),
                }),
        );
    }
    mnemonics
}

#[rustfmt::skip]
const SURROUNDERS: &[(&[&str], &[Surrounder])] = &[
    (
        &["java"],
        &[
            statement("if", "if ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("while", "while ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("do / while", "do {\n\t$SELECTION$\n} while ($COND$);$END$", &[]),
            statement("for", "for ($INIT$; $COND$; $UPDATE$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("try / catch", "try {\n\t$SELECTION$\n} catch ($EXC$ e) {\n\t$END$\n}", &[("EXC", "\"Exception\"")]),
            statement("try / finally", "try {\n\t$SELECTION$\n} finally {\n\t$END$\n}", &[]),
            statement("try / catch / finally", "try {\n\t$SELECTION$\n} catch ($EXC$ e) {\n\t$END$\n} finally {\n}", &[("EXC", "\"Exception\"")]),
            statement("synchronized", "synchronized ($LOCK$) {\n\t$SELECTION$\n}$END$", &[("LOCK", "\"this\"")]),
            statement("Runnable", "Runnable $NAME$ = new Runnable() {\n\tpublic void run() {\n\t\t$SELECTION$\n\t}\n};$END$", &[("NAME", "\"runnable\"")]),
            statement("{ }", "{\n\t$SELECTION$\n}$END$", &[]),
            statement("//region...//endregion Comments", "//region $DESC$\n$SELECTION$\n//endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("((Type)expr)", "(($TYPE$) $SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
    (
        &["kotlin"],
        &[
            statement("if", "if ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("while", "while ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("do / while", "do {\n\t$SELECTION$\n} while ($COND$)$END$", &[]),
            statement("for", "for ($ITEM$ in $ITER$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("try / catch", "try {\n\t$SELECTION$\n} catch (e: $EXC$) {\n\t$END$\n}", &[("EXC", "\"Exception\"")]),
            statement("try / finally", "try {\n\t$SELECTION$\n} finally {\n\t$END$\n}", &[]),
            statement("try / catch / finally", "try {\n\t$SELECTION$\n} catch (e: $EXC$) {\n\t$END$\n} finally {\n}", &[("EXC", "\"Exception\"")]),
            statement("{ } (function literal)", "{\n\t$SELECTION$\n}$END$", &[]),
            statement("run { }", "run {\n\t$SELECTION$\n}$END$", &[]),
            statement("//region...//endregion Comments", "//region $DESC$\n$SELECTION$\n//endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
    (
        &["typescript", "typescriptreact", "javascript", "javascriptreact", "vue", "svelte"],
        &[
            statement("if", "if ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("while", "while ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("do / while", "do {\n\t$SELECTION$\n} while ($COND$);$END$", &[]),
            statement("for", "for (let $I$ = 0; $I$ < $N$; $I$++) {\n\t$SELECTION$\n}$END$", &[("I", "\"i\"")]),
            statement("for...in", "for (const $KEY$ in $OBJ$) {\n\t$SELECTION$\n}$END$", &[("KEY", "\"key\"")]),
            statement("for...of", "for (const $ITEM$ of $ITER$) {\n\t$SELECTION$\n}$END$", &[("ITEM", "\"item\"")]),
            statement("try / catch", "try {\n\t$SELECTION$\n} catch (e) {\n\t$END$\n}", &[]),
            statement("try / finally", "try {\n\t$SELECTION$\n} finally {\n\t$END$\n}", &[]),
            statement("try / catch / finally", "try {\n\t$SELECTION$\n} catch (e) {\n\t$END$\n} finally {\n}", &[]),
            statement("{ }", "{\n\t$SELECTION$\n}$END$", &[]),
            statement("function", "function $NAME$() {\n\t$SELECTION$\n}$END$", &[]),
            statement("//region...//endregion Comments", "//region $DESC$\n$SELECTION$\n//endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
    (
        &["python"],
        &[
            statement("if", "if $COND$:\n\t$SELECTION$\n$END$", &[]),
            statement("if / else", "if $COND$:\n\t$SELECTION$\nelse:\n\t$END$", &[]),
            statement("while", "while $COND$:\n\t$SELECTION$\n$END$", &[]),
            statement("for", "for $ITEM$ in $ITER$:\n\t$SELECTION$\n$END$", &[]),
            statement("try / except", "try:\n\t$SELECTION$\nexcept $EXC$:\n\t$END$", &[("EXC", "\"Exception\"")]),
            statement("try / finally", "try:\n\t$SELECTION$\nfinally:\n\t$END$", &[]),
            statement("try / except / finally", "try:\n\t$SELECTION$\nexcept $EXC$:\n\t$END$\nfinally:\n\tpass", &[("EXC", "\"Exception\"")]),
            statement("with", "with $EXPR$:\n\t$SELECTION$\n$END$", &[]),
            statement("def", "def $NAME$():\n\t$SELECTION$\n$END$", &[]),
            statement("# region...# endregion Comments", "# region $DESC$\n$SELECTION$\n# endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("not (expr)", "not ($SELECTION$)$END$"),
        ],
    ),
    (
        &["go"],
        &[
            statement("if", "if $COND$ {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if $COND$ {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("for", "for $COND$ {\n\t$SELECTION$\n}$END$", &[]),
            statement("func", "func() {\n\t$SELECTION$\n}()$END$", &[]),
            statement("{ }", "{\n\t$SELECTION$\n}$END$", &[]),
            statement("// region...// endregion Comments", "// region $DESC$\n$SELECTION$\n// endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
    (
        &["zig"],
        &[
            statement("if", "if ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("while", "while ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("for", "for ($ITER$) |$ITEM$| {\n\t$SELECTION$\n}$END$", &[("ITEM", "\"item\"")]),
            statement("defer", "defer {\n\t$SELECTION$\n}$END$", &[]),
            statement("test", "test \"$NAME$\" {\n\t$SELECTION$\n}$END$", &[("NAME", "\"name\"")]),
            statement("{ }", "{\n\t$SELECTION$\n}$END$", &[]),
            statement("//region...//endregion Comments", "//region $DESC$\n$SELECTION$\n//endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
    (
        &["rust"],
        &[
            statement("if", "if $COND$ {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if $COND$ {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("if let", "if let $PAT$ = $EXPR$ {\n\t$SELECTION$\n}$END$", &[]),
            statement("while", "while $COND$ {\n\t$SELECTION$\n}$END$", &[]),
            statement("loop", "loop {\n\t$SELECTION$\n}$END$", &[]),
            statement("for", "for $ITEM$ in $ITER$ {\n\t$SELECTION$\n}$END$", &[]),
            statement("{ }", "{\n\t$SELECTION$\n}$END$", &[]),
            statement("unsafe { }", "unsafe {\n\t$SELECTION$\n}$END$", &[]),
            statement("// region...// endregion Comments", "// region $DESC$\n$SELECTION$\n// endregion$END$", &[("DESC", "\"Description\"")]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
    (
        &["c", "cpp", "csharp", "swift", "scala", "dart", "php", "objective-c"],
        &[
            statement("if", "if ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}", &[]),
            statement("while", "while ($COND$) {\n\t$SELECTION$\n}$END$", &[]),
            statement("do / while", "do {\n\t$SELECTION$\n} while ($COND$);$END$", &[]),
            statement("{ }", "{\n\t$SELECTION$\n}$END$", &[]),
            expression("(expr)", "($SELECTION$)$END$"),
            expression("!(expr)", "!($SELECTION$)$END$"),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptions(language: &str, lines: bool, inline: bool) -> Vec<&'static str> {
        surrounders_for(language, SurroundSelection { lines, inline })
            .map(|surrounder| surrounder.description)
            .collect()
    }

    #[test]
    fn test_surrounders_follow_the_selection() {
        assert_eq!(
            descriptions("zig", true, false),
            [
                "if",
                "if / else",
                "while",
                "for",
                "defer",
                "test",
                "{ }",
                "//region...//endregion Comments"
            ]
        );
        assert_eq!(descriptions("zig", false, true), ["(expr)", "!(expr)"]);
        assert_eq!(descriptions("rust", true, true).len(), 11);
        assert!(descriptions("plaintext", true, true).is_empty());
    }

    #[test]
    fn test_mnemonics() {
        let keys = |count, abbreviations: &[&'static str]| {
            assign_mnemonics(count, abbreviations.iter().copied())
                .into_iter()
                .map(|mnemonic| mnemonic.map(|mnemonic| mnemonic.key))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(11, &["T", "at", "ta", "xa"]),
            "1234567890AT"
                .chars()
                .map(Some)
                .chain([None, None, Some('x')])
                .collect::<Vec<_>>()
        );
        assert_eq!(
            assign_mnemonics(0, ["R", "RC"]),
            [
                Some(SurroundMnemonic {
                    key: 'R',
                    abbreviation_offset: Some(0)
                }),
                Some(SurroundMnemonic {
                    key: 'C',
                    abbreviation_offset: Some(1)
                }),
            ]
        );
    }

    #[test]
    fn test_every_surrounder_uses_the_selection_and_its_variables() {
        for (_, surrounders) in SURROUNDERS {
            for surrounder in *surrounders {
                assert!(crate::uses_selection(surrounder.body));
                let used = crate::body_variables(surrounder.body);
                for (name, _) in surrounder.variables {
                    assert!(used.iter().any(|used| used == name));
                }
            }
        }
    }
}
