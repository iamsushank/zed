use ::live_templates::{
    LiveTemplateStore, PostfixExpression, PostfixTemplate, expression_start,
    is_postfix_key_character,
};

use super::{
    live_templates::{
        ReplacedExpression, editable_buffer_at, is_in_comment_or_string, template_language_at,
    },
    template_chooser::{ChooserEntry, TemplateChooser},
    *,
};

const MAX_KEY_LENGTH: usize = 64;

/// How much text before the dot is searched for the start of the expression.
const MAX_EXPRESSION_LENGTH: usize = 4_000;

/// The text between a dot and a position, possibly empty. `None` when there is no dot, or when it
/// is part of a range such as `0..n`.
fn key_before(snapshot: &MultiBufferSnapshot, position: MultiBufferOffset) -> Option<String> {
    let mut characters = snapshot.reversed_chars_at(position);
    let mut reversed = Vec::new();
    loop {
        match characters.next()? {
            '.' => break,
            character if is_postfix_key_character(character) && reversed.len() < MAX_KEY_LENGTH => {
                reversed.push(character)
            }
            _ => return None,
        }
    }
    if characters.next() == Some('.') {
        return None;
    }
    Some(reversed.into_iter().rev().collect())
}

fn is_within_word(snapshot: &MultiBufferSnapshot, position: MultiBufferOffset) -> bool {
    snapshot
        .chars_at(position)
        .next()
        .is_some_and(|character| is_postfix_key_character(character) || character == '$')
}

/// Expressions that begin with an operand or an operator and end with an operand, so that the dot
/// after them belongs to that operand. In the grammars of all languages with postfix templates.
fn is_operator_expression(kind: &str) -> bool {
    matches!(
        kind,
        "binary_expression"
            | "unary_expression"
            | "ternary_expression"
            | "range_expression"
            | "as_expression"
            | "infix_expression"
            // Rust
            | "reference_expression"
            | "type_cast_expression"
            // TypeScript
            | "satisfies_expression"
            // Python
            | "binary_operator"
            | "unary_operator"
            | "boolean_operator"
            | "comparison_operator"
            | "not_operator"
            | "conditional_expression"
            // Java
            | "instanceof_expression"
            | "cast_expression"
            // Kotlin
            | "additive_expression"
            | "multiplicative_expression"
            | "comparison_expression"
            | "equality_expression"
            | "conjunction_expression"
            | "disjunction_expression"
            | "elvis_expression"
            | "check_expression"
            | "in_expression"
            | "is_expression"
            | "prefix_expression"
            // Zig
            | "BinaryExpr"
            | "UnaryExpr"
    )
}

/// Expressions that a dot can follow directly.
fn is_primary_expression(kind: &str) -> bool {
    matches!(
        kind,
        "call_expression"
            | "field_expression"
            | "index_expression"
            | "member_expression"
            | "subscript_expression"
            | "selector_expression"
            | "navigation_expression"
            | "indexing_expression"
            | "postfix_expression"
            | "non_null_expression"
            | "try_expression"
            | "macro_invocation"
            | "method_invocation"
            | "field_access"
            | "array_access"
            | "object_creation_expression"
            | "new_expression"
            | "call"
            | "attribute"
            | "subscript"
    )
}

fn is_binary_operator(kind: &str) -> bool {
    matches!(
        kind,
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "**"
            | "//"
            | "@"
            | "&"
            | "|"
            | "^"
            | "<<"
            | ">>"
            | "&&"
            | "||"
            | "=="
            | "!="
            | "==="
            | "!=="
            | "<"
            | ">"
            | "<="
            | ">="
            | "??"
            | "?:"
            | "and"
            | "or"
            | "in"
            | "is"
    )
}

fn is_unary_operator(kind: &str) -> bool {
    matches!(kind, "!" | "-" | "+" | "~" | "&" | "*" | "not")
}

/// Where the operands and operators before `node` begin that belong to the same expression, each
/// farther than the one before. A parser leaves them side by side in code it cannot parse.
fn unparsed_expression_starts(node: language::Node) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut first = node;
    while let Some(operator) = first.prev_sibling() {
        let operand = operator
            .prev_sibling()
            .filter(|operand| operand.is_named() && !operand.is_extra() && !operand.is_error());
        first = match operand {
            Some(operand) if is_binary_operator(operator.kind()) => operand,
            _ if is_unary_operator(operator.kind()) => operator,
            _ => break,
        };
        starts.push(first.start_byte());
    }
    starts
}

struct PostfixTarget {
    buffer: BufferSnapshot,
    /// After the key.
    end: usize,
    /// The expressions that end at the dot, innermost first.
    expressions: Vec<PostfixExpression>,
}

impl PostfixTarget {
    /// The expressions before `.key`, where the key ends at `position`.
    fn find(
        snapshot: &MultiBufferSnapshot,
        position: MultiBufferOffset,
        key: &str,
        language: &str,
    ) -> Option<Self> {
        let (buffer, end) = editable_buffer_at(snapshot, position)?;
        let dot = end.checked_sub(key.len() + 1)?;
        // In a multibuffer the text before the key may be from elsewhere.
        if !buffer
            .chars_at(buffer.clip_offset(dot, Bias::Left))
            .take(key.chars().count() + 1)
            .eq(std::iter::once('.').chain(key.chars()))
            || is_in_comment_or_string(buffer, dot, end)
        {
            return None;
        }

        let mut text = buffer
            .reversed_chars_at(dot)
            .take(MAX_EXPRESSION_LENGTH)
            .collect::<Vec<_>>();
        text.reverse();
        let text = text.into_iter().collect::<String>();
        let start = dot - text.len() + expression_start(&text, language)?;
        Some(Self {
            expressions: expressions_ending_at(buffer, language, start, dot, end)?,
            buffer: buffer.clone(),
            end,
        })
    }

    /// The range from the expression to the end of the key, unless a part of it is not shown.
    fn range_to_replace(
        &self,
        expression: &PostfixExpression,
        snapshot: &MultiBufferSnapshot,
    ) -> Option<Range<Anchor>> {
        let range = expression.start..self.end;
        let anchors = snapshot.buffer_anchor_range_to_anchor_range(
            self.buffer.anchor_after(range.start)..self.buffer.anchor_before(range.end),
        )?;
        let shown = anchors.to_offset(snapshot);
        (shown.end - shown.start == range.len()).then_some(anchors)
    }
}

/// The expression at `start..dot`, and the ones around it that end at the dot too. The syntax tree
/// has the key, up to `end`, as a member of the innermost one, or an error in its place.
fn expressions_ending_at(
    buffer: &BufferSnapshot,
    language: &str,
    start: usize,
    dot: usize,
    end: usize,
) -> Option<Vec<PostfixExpression>> {
    let expression_at = |start: usize| PostfixExpression {
        start,
        text: buffer.text_for_range(start..dot).collect(),
        is_statement: buffer
            .reversed_chars_at(start)
            .take_while(|character| *character != '\n')
            .all(char::is_whitespace),
    };
    let mut expressions = vec![expression_at(start)];

    let Some(layer) = buffer.syntax_layers_for_range(dot..end, false).last() else {
        return Some(expressions);
    };
    // What is on the next lines can be taken for a part of the member.
    let ends_line = buffer
        .chars_at(end)
        .take_while(|character| *character != '\n')
        .all(|character| character.is_whitespace() || character == ';');
    let mut starts = Vec::new();
    let mut outermost_start = start;
    let mut child = None;
    let mut node = layer
        .node()
        .descendant_for_byte_range(dot.saturating_sub(1), dot);
    while let Some(current) = node {
        node = current.parent();
        let kind = current.kind();
        if kind == "jsx_text" {
            return None;
        }
        if current.start_byte() < outermost_start {
            if current.is_error() {
                starts.extend(child.map(unparsed_expression_starts).unwrap_or_default());
                break;
            }
            if current.end_byte() > end && !ends_line {
                break;
            }
            outermost_start = current.start_byte();
            if is_operator_expression(kind) {
                starts.push(outermost_start);
            } else if is_primary_expression(kind) && current.end_byte() == dot && starts.is_empty()
            {
                // A chain over several lines, of which the text only gave the last part.
                expressions = vec![expression_at(outermost_start)];
            } else {
                break;
            }
        }
        child = Some(current);
    }

    for start in starts {
        let expression = expression_at(start);
        if contains_statement(&expression.text) {
            break;
        }
        if expressions.last().is_some_and(|inner| start < inner.start) {
            expressions.push(expression);
        }
    }
    if language == "rust"
        && expressions
            .iter()
            .any(|expression| is_between_items(layer.node(), expression.start, dot))
    {
        for expression in &mut expressions {
            expression.is_statement = false;
        }
    }
    Some(expressions)
}

/// Whether the expression at `start..end` is directly in a Rust file, where there are no
/// statements. Not when something else does not parse, such as a function without its closing brace
/// that the expression may be in.
fn is_between_items(root: language::Node, start: usize, end: usize) -> bool {
    root.kind() == "source_file"
        && root.children(&mut root.walk()).all(|child| {
            if child.start_byte() < end && child.end_byte() >= end {
                child.start_byte() == start
            } else {
                !child.is_error()
            }
        })
}

/// Whether there is a brace or a semicolon outside of strings.
fn contains_statement(text: &str) -> bool {
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match character {
            '{' | '}' | ';' => return true,
            '"' | '\'' | '`' => {
                let mut rest = characters.clone();
                while let Some(other) = rest.next() {
                    if other == '\\' {
                        rest.next();
                    } else if other == character {
                        characters = rest;
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

impl Editor {
    /// The only caret, if nothing is selected and it is not inside a word.
    fn postfix_caret(&self, snapshot: &MultiBufferSnapshot) -> Option<MultiBufferOffset> {
        let selections = self.selections.disjoint_anchors_arc();
        let [selection] = selections.as_ref() else {
            return None;
        };
        let range = selection.range().to_offset(snapshot);
        (range.is_empty() && !is_within_word(snapshot, range.end)).then_some(range.end)
    }

    /// Applies the postfix template whose key is before the caret. Returns whether there was one,
    /// so that the key can do something else otherwise.
    pub(super) fn expand_postfix_template_at_caret(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.mode.is_full() {
            return false;
        }
        let Some(store) = LiveTemplateStore::try_global(cx) else {
            return false;
        };
        let store = store.read(cx);
        if !store.postfix_settings().expand_with_tab {
            return false;
        }
        let index = store.postfix_index().clone();

        let snapshot = self.buffer.read(cx).snapshot(cx);
        let Some(caret) = self.postfix_caret(&snapshot) else {
            return false;
        };
        let Some(key) = key_before(&snapshot, caret).filter(|key| index.has_key(key)) else {
            return false;
        };
        let Some(language) = template_language_at(&snapshot, caret) else {
            return false;
        };
        let templates = index
            .templates(&language)
            .iter()
            .filter(|template| template.key == key)
            .collect::<Vec<_>>();
        if templates.is_empty() {
            return false;
        }
        let Some(target) = PostfixTarget::find(&snapshot, caret, &key, &language) else {
            return false;
        };
        templates
            .into_iter()
            .find(|template| template.applicable(&target.expressions).next().is_some())
            .is_some_and(|template| {
                self.apply_postfix_template(template.clone(), &target, &snapshot, window, cx)
            })
    }

    /// Applies the template to the expression, or lets the user choose when there are several.
    /// Returns whether either was possible.
    fn apply_postfix_template(
        &mut self,
        template: Arc<PostfixTemplate>,
        target: &PostfixTarget,
        snapshot: &MultiBufferSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut choices = template
            .applicable(&target.expressions)
            .filter_map(|expression| {
                Some((
                    expression.text.clone(),
                    target.range_to_replace(expression, snapshot)?,
                ))
            })
            .collect::<Vec<_>>();
        if choices.len() < 2 {
            let Some((expression, range)) = choices.pop() else {
                return false;
            };
            self.replace_with_postfix_template(&template, &expression, range, window, cx)
                .log_err();
            return true;
        }

        let Some(workspace) = self.workspace() else {
            return false;
        };
        let entries = choices
            .iter()
            .map(|(expression, _)| ChooserEntry {
                label: expression.split_whitespace().join(" ").into(),
                description: None,
                key: None,
            })
            .collect();
        let replaced_text = choices
            .last()
            .map(|(_, range)| snapshot.text_for_range(range.clone()).collect::<String>())
            .unwrap_or_default();
        self.hide_context_menu(window, cx);
        let editor = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |_, cx| {
                    TemplateChooser::new(
                        "Expressions",
                        "",
                        entries,
                        None,
                        move |index, window, cx| {
                            let (Some((expression, range)), Some((_, outermost))) =
                                (choices.get(index), choices.last())
                            else {
                                return;
                            };
                            editor
                                .update(cx, |editor, cx| {
                                    let snapshot = editor.buffer.read(cx).snapshot(cx);
                                    let is_unchanged = snapshot
                                        .text_for_range(outermost.clone())
                                        .collect::<String>()
                                        == replaced_text;
                                    if editor.read_only(cx) || !is_unchanged {
                                        return Ok(());
                                    }
                                    editor.replace_with_postfix_template(
                                        &template,
                                        expression,
                                        range.clone(),
                                        window,
                                        cx,
                                    )
                                })
                                .flatten()
                                .log_err();
                        },
                        cx,
                    )
                });
            });
        });
        true
    }

    fn replace_with_postfix_template(
        &mut self,
        template: &PostfixTemplate,
        expression: &str,
        range: Range<Anchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let range = range.to_offset(&self.buffer.read(cx).snapshot(cx));
        self.expand_live_template(
            &template.to_live_template(),
            vec![range],
            None,
            Some(ReplacedExpression {
                text: expression,
                value: &template.expression_value(expression),
            }),
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use language::rust_lang;
    use project::Project;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::{editor_tests::init_test, test::editor_test_context::EditorTestContext};

    async fn postfix_test_context(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, EditorTestContext) {
        init_test(cx, |_| {});
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| ::live_templates::init(fs.clone(), cx));
        let project = Project::test(fs, [], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut visual_context = VisualTestContext::from_window(*window, cx);
        let buffer = project.update(&mut visual_context, |project, cx| {
            project.create_local_buffer("", Some(rust_lang()), false, cx)
        });
        let editor = workspace.update_in(&mut visual_context, |workspace, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor
        });
        let context = EditorTestContext::for_editor_in(editor, &mut visual_context).await;
        (workspace, context)
    }

    fn set_language(name: &str, cx: &mut EditorTestContext) {
        let grammar = match name {
            "rust" => tree_sitter_rust::LANGUAGE,
            "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
            "python" => tree_sitter_python::LANGUAGE,
            "go" => tree_sitter_go::LANGUAGE,
            _ => panic!("no grammar for {name}"),
        };
        let language = languages::language(name, grammar.into());
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(language), cx));
    }

    /// For a language whose grammar comes with an extension.
    fn set_language_without_grammar(name: &'static str, cx: &mut EditorTestContext) {
        let language = Arc::new(language::Language::new(
            language::LanguageConfig {
                name: name.into(),
                ..Default::default()
            },
            None,
        ));
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(language), cx));
    }

    fn press_tab(text: &str, cx: &mut EditorTestContext) {
        cx.set_state(text);
        // The tab stops of an earlier template would take the key.
        cx.update_editor(|editor, _, _| while editor.snippet_stack.pop().is_some() {});
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| editor.tab(&Tab, window, cx));
        cx.run_until_parked();
    }

    #[track_caller]
    fn assert_tab(before: &str, after: &str, cx: &mut EditorTestContext) {
        press_tab(before, cx);
        cx.assert_editor_state(after);
    }

    fn chooser(
        workspace: &Entity<Workspace>,
        cx: &EditorTestContext,
    ) -> Option<Entity<TemplateChooser>> {
        workspace.read_with(&cx.cx, |workspace, cx| {
            workspace.active_modal::<TemplateChooser>(cx)
        })
    }

    fn choices(workspace: &Entity<Workspace>, cx: &EditorTestContext) -> Vec<String> {
        chooser(workspace, cx).map_or_else(Vec::new, |chooser| {
            chooser.read_with(&cx.cx, |chooser, _| {
                chooser
                    .entries
                    .iter()
                    .map(|entry| entry.label.to_string())
                    .collect()
            })
        })
    }

    /// The expressions before the key at the caret, marked with `!` when they begin their line.
    fn expressions(text: &str, cx: &mut EditorTestContext) -> Vec<String> {
        cx.set_state(text);
        cx.run_until_parked();
        cx.update_editor(|editor, _, cx| {
            let snapshot = editor.buffer.read(cx).snapshot(cx);
            let Some(caret) = editor.postfix_caret(&snapshot) else {
                return Vec::new();
            };
            let Some(key) = key_before(&snapshot, caret) else {
                return Vec::new();
            };
            let language = template_language_at(&snapshot, caret).unwrap();
            PostfixTarget::find(&snapshot, caret, &key, &language).map_or_else(Vec::new, |target| {
                target
                    .expressions
                    .into_iter()
                    .map(|expression| {
                        let mark = if expression.is_statement { "!" } else { "" };
                        format!("{mark}{}", expression.text)
                    })
                    .collect()
            })
        })
    }

    async fn change_settings(
        cx: &mut EditorTestContext,
        change: impl FnOnce(&mut ::live_templates::PostfixSettings) + Send + 'static,
    ) {
        cx.update(|_, cx| {
            let store = LiveTemplateStore::try_global(cx).unwrap();
            store.update(cx, |store, cx| store.change_postfix_settings(cx, change))
        })
        .await
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_tab_replaces_the_expression(cx: &mut TestAppContext) {
        let (_, mut cx) = postfix_test_context(cx).await;
        for (before, after) in [
            (
                "fn main() {\n    items.iter().forˇ\n}",
                "fn main() {\n    for «itemˇ» in items.iter() {\n        \n    }\n}",
            ),
            (
                "fn main() {\n    std::fs::read(path)?.len().letˇ\n}",
                "fn main() {\n    let «lenˇ» = std::fs::read(path)?.len();\n}",
            ),
            (
                "fn main() {\n    let a = 1;\n    a.ifˇ",
                "fn main() {\n    let a = 1;\n    if a {\n        ˇ\n    }",
            ),
            (
                "fn main() {\n    foo(größe[\"→\"].notˇ)\n}",
                "fn main() {\n    foo(!größe[\"→\"]ˇ)\n}",
            ),
            (
                "fn main() {\n    f(\"${1:a}\\\\\", '}').ifˇ\n}",
                "fn main() {\n    if f(\"${1:a}\\\\\", '}') {\n        ˇ\n    }\n}",
            ),
            (
                "fn main() {\n    items\n        .iter() // all.of(them\n        .count().letˇ\n}",
                "fn main() {\n    let «countˇ» = items\n        .iter() // all.of(them\n        .count();\n}",
            ),
            (
                "fn main() {\n    items\n        .iter()\n        .count().letˇ\n}",
                "fn main() {\n    let «countˇ» = items\n        .iter()\n        .count();\n}",
            ),
        ] {
            assert_tab(before, after, &mut cx);
        }
    }

    #[gpui::test]
    async fn test_replacing_is_one_undo_step(cx: &mut TestAppContext) {
        let (_, mut cx) = postfix_test_context(cx).await;
        cx.set_state("fn main() {\n    ˇ\n}");
        cx.simulate_input("ready.if");
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| editor.tab(&Tab, window, cx));
        cx.assert_editor_state("fn main() {\n    if ready {\n        ˇ\n    }\n}");
        cx.update_editor(|editor, window, cx| editor.undo(&Undo, window, cx));
        cx.assert_editor_state("fn main() {\n    ready.ifˇ\n}");
    }

    #[gpui::test]
    async fn test_tab_without_an_applicable_template(cx: &mut TestAppContext) {
        let (_, mut cx) = postfix_test_context(cx).await;
        for (before, after) in [
            // Not at the start of a statement, no such key, no expression.
            ("f(foo.ifˇ)", "f(foo.if    ˇ)"),
            ("foo.nothingˇ", "foo.nothing ˇ"),
            ("  .okˇ", "  .ok   ˇ"),
            ("1.okˇ", "1.ok    ˇ"),
            ("a..okˇ", "a..ok   ˇ"),
            ("foo.ˇ", "foo.    ˇ"),
            // Within a longer name.
            ("foo.okˇay", "foo.ok  ˇay"),
            ("foo.okˇ𠮷", "foo.ok  ˇ𠮷"),
            // Comments and strings.
            ("// foo.okˇ", "// foo.ok   ˇ"),
            ("\"foo.okˇ\"", "\"foo.ok ˇ\""),
            // Several carets.
            ("a.okˇ\na.okˇ", "a.ok    ˇ\na.ok    ˇ"),
            // Between the items of a file there are no statements.
            ("fn a() {}\nfoo.ifˇ\n", "fn a() {}\nfoo.if  ˇ\n"),
        ] {
            assert_tab(before, after, &mut cx);
        }

        cx.set_state("foo.okˇ");
        cx.update_editor(|editor, window, cx| {
            editor.set_read_only(true);
            editor.tab(&Tab, window, cx);
        });
        cx.assert_editor_state("foo.okˇ");
        cx.update_editor(|editor, _, _| editor.set_read_only(false));

        change_settings(&mut cx, |settings| {
            settings.disabled = vec!["rust.ok".into()]
        })
        .await;
        assert_tab("foo.okˇ", "foo.ok  ˇ", &mut cx);
        assert_tab("foo.errˇ", "Err(foo)ˇ", &mut cx);
        change_settings(&mut cx, |settings| settings.expand_with_tab = false).await;
        assert_tab("foo.errˇ", "foo.err ˇ", &mut cx);
    }

    #[gpui::test]
    async fn test_choosing_among_expressions(cx: &mut TestAppContext) {
        let (workspace, mut cx) = postfix_test_context(cx).await;
        press_tab("fn f() {\n    let a = x > y.notˇ;\n}", &mut cx);
        assert_eq!(choices(&workspace, &cx), ["y", "x > y"]);
        let open = chooser(&workspace, &cx).unwrap();
        open.update_in(&mut cx.cx, |chooser, window, cx| {
            chooser.select_next(&Default::default(), window, cx);
            chooser.confirm(&Default::default(), window, cx);
        });
        cx.run_until_parked();
        cx.assert_editor_state("fn f() {\n    let a = !(x > y)ˇ;\n}");
        assert!(chooser(&workspace, &cx).is_none());
        cx.update_editor(|editor, window, cx| editor.undo(&Undo, window, cx));
        cx.assert_editor_state("fn f() {\n    let a = x > y.notˇ;\n}");

        press_tab("fn f() {\n    let a = x > y.notˇ;\n}", &mut cx);
        let open = chooser(&workspace, &cx).unwrap();
        open.update_in(&mut cx.cx, |chooser, window, cx| {
            chooser.confirm(&Default::default(), window, cx);
        });
        cx.assert_editor_state("fn f() {\n    let a = x > !yˇ;\n}");

        // Only one of them begins the statement.
        press_tab("fn f() {\n    x > y.ifˇ\n}", &mut cx);
        assert!(chooser(&workspace, &cx).is_none());
        cx.assert_editor_state("fn f() {\n    if x > y {\n        ˇ\n    }\n}");
    }

    #[gpui::test]
    async fn test_wider_expressions(cx: &mut TestAppContext) {
        let (_, mut cx) = postfix_test_context(cx).await;
        // What the key does to the syntax tree depends on whether it is a keyword and on what
        // follows, so every case is tried with several.
        let cases: &[(&str, &str, &str, &[&str], &[(&str, &[&str])])] = &[
            (
                "rust",
                "fn f() {\n    ",
                ";\n    g();\n}\n",
                &["", "n", "not", "if", "match", "let", "return"],
                &[
                    ("a + b", &["b", "!a + b"]),
                    ("a + b * c", &["c", "b * c", "!a + b * c"]),
                    ("let x = a > b", &["b", "a > b"]),
                    ("x = a > b", &["b", "a > b"]),
                    ("foo(a, b && c.d(e)?", &["c.d(e)?", "b && c.d(e)?"]),
                    ("!a", &["a", "!!a"]),
                    ("&a[1]", &["a[1]", "!&a[1]"]),
                    ("0..n", &["n", "!0..n"]),
                    ("items\n        .rev()", &["!items\n        .rev()"]),
                    ("a + b(|| { c; })", &["b(|| { c; })"]),
                ],
            ),
            (
                "typescript",
                "function f() {\n  ",
                "\n  g()\n}\n",
                &["", "n", "not", "if", "typeof", "return"],
                &[
                    ("a + b", &["b", "!a + b"]),
                    ("const x = a > b", &["b", "a > b"]),
                    ("x = a ? b : c", &["c", "a ? b : c"]),
                    ("foo(a, !b", &["b", "!b"]),
                    ("x = new A<B>(1)", &["new A<B>(1)"]),
                    ("await foo()", &["foo()"]),
                    ("items.filter(Boolean)", &["!items.filter(Boolean)"]),
                ],
            ),
            (
                "python",
                "def f():\n    ",
                "\n    y = 1\n",
                &["", "n", "nn", "not", "if", "for", "return", "while", "try"],
                &[
                    ("a + b", &["b", "!a + b"]),
                    ("x = a > b", &["b", "a > b"]),
                    ("a and b", &["b", "!a and b"]),
                    ("a * b + c", &["c", "!a * b + c"]),
                    ("a + b * c", &["c", "b * c", "!a + b * c"]),
                    ("not a", &["a", "!not a"]),
                    ("foo(a, b + c[1]", &["c[1]", "b + c[1]"]),
                    ("print(xs", &["xs"]),
                ],
            ),
            (
                "go",
                "package a\n\nfunc f() {\n\t",
                "\n\tg()\n}\n",
                &["", "n", "not", "if", "for", "var", "return"],
                &[
                    ("a + b", &["b", "!a + b"]),
                    ("x := a > b", &["b", "a > b"]),
                    ("foo(a, b + c", &["c", "b + c"]),
                    ("&a", &["a", "!&a"]),
                    ("os.Open(name)", &["!os.Open(name)"]),
                ],
            ),
        ];
        let mut failures = Vec::new();
        for (language, before, after, keys, cases) in cases {
            set_language(language, &mut cx);
            for (text, expected) in *cases {
                let closing = if text.starts_with("foo(") || text.starts_with("print(") {
                    ")"
                } else {
                    ""
                };
                for key in *keys {
                    let found =
                        expressions(&format!("{before}{text}.{key}ˇ{closing}{after}"), &mut cx);
                    if found != *expected {
                        failures.push(format!("{language} {text}.{key}: {found:?}"));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[gpui::test]
    async fn test_languages(cx: &mut TestAppContext) {
        let (_, mut cx) = postfix_test_context(cx).await;
        for (language, before, after) in [
            (
                "typescript",
                "function f() {\n\tuser.getName().constˇ\n}",
                "function f() {\n\tconst «nameˇ» = user.getName();\n}",
            ),
            (
                "tsx",
                "const a = <p title={b.typeofˇ}>c</p>;",
                "const a = <p title={typeof bˇ}>c</p>;",
            ),
            (
                "tsx",
                "const a = <p>\nb.ifˇ\n</p>;",
                "const a = <p>\nb.if    ˇ\n</p>;",
            ),
            (
                "typescript",
                "const a = `b ${c.typeofˇ}`;",
                "const a = `b ${typeof cˇ}`;",
            ),
            (
                "python",
                "def f():\n    user_names.forˇ\n    g()\n",
                "def f():\n    for «itemˇ» in user_names:\n        \n    g()\n",
            ),
            (
                "go",
                "package a\n\nfunc f() {\n\tos.Open(name).varˇ\n}",
                "package a\n\nfunc f() {\n\t«openˇ» := os.Open(name)\n}",
            ),
        ] {
            set_language(language, &mut cx);
            assert_tab(before, after, &mut cx);
        }

        for (language, before, after) in [
            (
                "Java",
                "class A { void f() {\n  name().varˇ\n} }",
                "class A { void f() {\n  var «nameˇ» = name();\n} }",
            ),
            (
                "Java",
                "class A { void f() {\n  a.setName(b.getName().varˇ);\n} }",
                "class A { void f() {\n  a.setName(b.getName().var ˇ);\n} }",
            ),
            (
                "Kotlin",
                "fun f() {\n    user?.name.nnˇ\n}",
                "fun f() {\n    if (user?.name != null) {\n        ˇ\n    }\n}",
            ),
            (
                "Zig",
                "fn f() void {\n    maybe.nnˇ\n}",
                "fn f() void {\n    if (maybe) |«itemˇ»| {\n        \n    }\n}",
            ),
        ] {
            set_language_without_grammar(language, &mut cx);
            assert_tab(before, after, &mut cx);
        }
    }

    #[gpui::test]
    async fn test_templates_of_the_user(cx: &mut TestAppContext) {
        let (_, mut cx) = postfix_test_context(cx).await;
        change_settings(&mut cx, |settings| {
            settings.templates.insert(
                "mine".into(),
                PostfixTemplate {
                    group: "rust".into(),
                    key: "neu".into(),
                    body: "let $NAME$: $EXPR$ = $EXPR$::new(\"$TEXT$\");$END$".into(),
                    variables: vec![
                        ::live_templates::TemplateVariable {
                            name: "NAME".into(),
                            expression: "suggestVariableName()".into(),
                            ..Default::default()
                        },
                        ::live_templates::TemplateVariable {
                            name: "TEXT".into(),
                            expression: "expressionText()".into(),
                            ..Default::default()
                        },
                    ],
                    is_statement: true,
                    ..PostfixTemplate::default()
                },
            );
        })
        .await;
        assert_tab(
            "fn f() {\n    UserStore.neuˇ\n}",
            "fn f() {\n    let «user_storeˇ»: UserStore = UserStore::new(\"UserStore\");\n}",
            &mut cx,
        );
    }
}
