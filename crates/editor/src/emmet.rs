use ::emmet::{EmmetLanguage, Expansion, MAX_ABBREVIATION_LENGTH, Syntax};

use super::{live_templates::editable_buffer_at, *};

/// How much text before the caret is read to tell markup from what cannot have abbreviations.
const MAX_CONTEXT_LENGTH: usize = 200_000;

/// Quotes and brackets that were inserted automatically after the caret are part of an
/// abbreviation, and so are looked for up to here.
const LOOK_AHEAD_LENGTH: usize = 64;

/// How much text before an abbreviation in JSX is searched for `return` or `=>`.
const JSX_LOOK_BEHIND_LENGTH: usize = 200;

/// The elements that a word after `return` or `=>` is taken for, so that `return value` stays code.
const JSX_ELEMENTS: &[&str] = &[
    "a",
    "article",
    "aside",
    "b",
    "blockquote",
    "br",
    "button",
    "canvas",
    "code",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "em",
    "fieldset",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "i",
    "iframe",
    "img",
    "input",
    "label",
    "legend",
    "li",
    "main",
    "nav",
    "ol",
    "option",
    "p",
    "pre",
    "section",
    "select",
    "small",
    "span",
    "strong",
    "summary",
    "svg",
    "table",
    "tbody",
    "td",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
    "video",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbbreviationLanguage {
    /// The text before an abbreviation tells whether it can be one.
    Text(EmmetLanguage),
    /// The syntax tree does.
    Jsx,
}

fn abbreviation_language(buffer: &BufferSnapshot, cx: &App) -> Option<AbbreviationLanguage> {
    use AbbreviationLanguage::*;
    let name = buffer.language()?.name();
    let name = name.as_ref();
    let language = match name {
        "HTML" => EmmetLanguage::Html,
        "Vue" | "Vue.js" => EmmetLanguage::Vue,
        "Svelte" => EmmetLanguage::Svelte,
        "Django" => EmmetLanguage::Django,
        "Jinja" | "Jinja2" => EmmetLanguage::Jinja,
        "ERB" | "HTML+ERB" => EmmetLanguage::Erb,
        "CSS" => EmmetLanguage::Css,
        "SCSS" => EmmetLanguage::Scss,
        "Less" | "LESS" => EmmetLanguage::Less,
        // JavaScript files are parsed with the grammar of TSX.
        "TSX" | "JavaScript" => return Some(Jsx),
        _ => return None,
    };
    if matches!(language, EmmetLanguage::Jinja | EmmetLanguage::Erb) {
        let is_html = language == EmmetLanguage::Erb;
        let is_html = buffer.file().map_or(is_html, |file| {
            is_html_template(file.file_name(cx), is_html)
        });
        if !is_html {
            return None;
        }
    }
    Some(Text(language))
}

/// Whether a template is one of HTML, and not of something like `nginx.conf.j2`. A name such as
/// `_form.erb` does not tell.
fn is_html_template(file_name: &str, default: bool) -> bool {
    let is_html = |extension: &str| {
        ["html", "htm", "xhtml"]
            .iter()
            .any(|html| extension.eq_ignore_ascii_case(html))
    };
    let mut extensions = file_name.split('.').skip(1).collect::<Vec<_>>();
    let Some(last) = extensions.pop() else {
        return default;
    };
    is_html(last) || extensions.last().map_or(default, |inner| is_html(inner))
}

/// The end of a line up to a caret, with a few characters after it.
struct LineBeforeCaret {
    text: String,
    /// The offset of `text` in the buffer.
    start: usize,
    /// The caret's offset in `text`.
    column: usize,
}

impl LineBeforeCaret {
    fn new(buffer: &BufferSnapshot, caret: usize) -> Self {
        let row = buffer.offset_to_point(caret).row;
        let line_start = buffer.point_to_offset(Point::new(row, 0));
        let line_end = buffer.point_to_offset(Point::new(row, buffer.line_len(row)));
        // More than the longest abbreviation, so that a longer one is recognized as such.
        let start = caret
            .saturating_sub(MAX_ABBREVIATION_LENGTH + LOOK_AHEAD_LENGTH)
            .max(line_start);
        let start = buffer.clip_offset(start, Bias::Right);
        let end = buffer.clip_offset((caret + LOOK_AHEAD_LENGTH).min(line_end), Bias::Left);
        Self {
            text: buffer.text_for_range(start..end).collect(),
            start,
            column: caret - start,
        }
    }

    /// The range of the abbreviation in `text`.
    fn find(&self, syntax: Syntax) -> Option<Range<usize>> {
        let range = ::emmet::extract(&self.text, self.column, syntax, true)?.range;
        // Only ASCII characters are recognized, and a part of a word is no abbreviation.
        let is_within_word = self
            .text
            .get(..range.start)?
            .ends_with(|character: char| !character.is_ascii() && character.is_alphanumeric());
        (!range.is_empty() && !is_within_word).then_some(range)
    }
}

/// Whether an abbreviation at `start` is among the children of a JSX element, or is a value that
/// reads as markup.
fn is_jsx_abbreviation(buffer: &BufferSnapshot, start: usize, abbreviation: &str) -> bool {
    let Some(layer) = buffer
        .syntax_layers_for_range(start..start + 1, false)
        .last()
    else {
        return false;
    };
    // Text in another language, such as the CSS of a styled component.
    if buffer.language().map(|language| language.name()) != Some(layer.language.name()) {
        return false;
    }
    let Some(node) = layer.node().descendant_for_byte_range(start, start + 1) else {
        return false;
    };
    let kind = node.kind();
    if kind == "jsx_text" {
        return true;
    }
    if ["string", "comment", "template", "regex", "jsx"]
        .iter()
        .any(|part| kind.contains(part))
        || !reads_as_markup(abbreviation)
    {
        return false;
    }

    let text_start = buffer.clip_offset(start.saturating_sub(JSX_LOOK_BEHIND_LENGTH), Bias::Left);
    let text = buffer.text_for_range(text_start..start).collect::<String>();
    let text = text.trim_end();
    let text = text.strip_suffix('(').unwrap_or(text).trim_end();
    text.ends_with("=>")
        || text.strip_suffix("return").is_some_and(|before| {
            !before.ends_with(|character: char| {
                character.is_alphanumeric() || matches!(character, '_' | '$' | '.')
            })
        })
}

/// Whether an abbreviation is more likely markup than an expression such as `item.name`, `f(x)` or
/// `[1, 2]`.
fn reads_as_markup(abbreviation: &str) -> bool {
    let abbreviation = abbreviation.trim_start_matches('(');
    let name_length = abbreviation
        .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .unwrap_or(abbreviation.len());
    let (name, rest) = abbreviation.split_at(name_length);
    if name.is_empty() {
        return rest.strip_prefix(['.', '#']).is_some_and(|rest| {
            rest.starts_with(|character: char| {
                character.is_ascii_alphabetic() || matches!(character, '_' | '-')
            })
        });
    }
    !rest.starts_with('(')
        && (name.starts_with(|character: char| character.is_ascii_uppercase())
            || JSX_ELEMENTS.contains(&name))
}

/// Numbers the tab stops of an expansion so that each is visited on its own, in order. The
/// properties of a stylesheet abbreviation such as `m+p` are numbered independently, and would
/// otherwise get a caret each at the same time.
fn separate_tab_stops(expansion: &mut Expansion) {
    let mut line = 0;
    let mut offset = 0;
    let mut keys = Vec::with_capacity(expansion.fields.len());
    for field in &expansion.fields {
        let text = expansion.text.get(offset..field.range.start);
        line += text.unwrap_or_default().matches('\n').count();
        offset = field.range.start;
        // The final tab stop of a line comes after its others.
        keys.push(if field.index == 0 {
            (line, usize::MAX, offset)
        } else {
            (line, field.index, 0)
        });
    }
    let mut order = keys.clone();
    order.sort_unstable();
    order.dedup();
    let ends_in_final = order
        .last()
        .is_some_and(|(_, index, _)| *index == usize::MAX);
    for (field, key) in expansion.fields.iter_mut().zip(&keys) {
        if let Ok(position) = order.binary_search(key) {
            let is_final = ends_in_final && position + 1 == order.len();
            field.index = if is_final { 0 } else { position + 1 };
        }
    }
}

/// Continues the lines of an expansion at the indentation of the document.
fn indent_snippet(snippet: &str, line_indentation: &str, indentation_unit: &str) -> String {
    let mut lines = snippet.split('\n');
    let mut result = lines.next().unwrap_or_default().to_string();
    for line in lines {
        let content = line.trim_start_matches('\t');
        result.push('\n');
        result.push_str(line_indentation);
        result.push_str(&indentation_unit.repeat(line.len() - content.len()));
        result.push_str(content);
    }
    result
}

/// Where text of a buffer is in the editor, unless a part of it is not shown.
fn shown_range(
    snapshot: &MultiBufferSnapshot,
    buffer: &BufferSnapshot,
    range: Range<usize>,
) -> Option<Range<MultiBufferOffset>> {
    let shown = snapshot
        .buffer_anchor_range_to_anchor_range(
            buffer.anchor_after(range.start)..buffer.anchor_before(range.end),
        )?
        .to_offset(snapshot);
    (shown.end - shown.start == range.len()).then_some(shown)
}

/// Whether the attributes of a Svelte tag can be read like those of HTML. Expressions with spaces,
/// quotes or a `>` cannot, and rewriting the tag would break them.
fn has_readable_expressions(tag: &str) -> bool {
    let mut rest = tag;
    while let Some(position) = rest.find(['{', '"', '\'']) {
        let (found, tail) = rest.split_at(position).1.split_at(1);
        let end = if found == "{" {
            tail.find(|character: char| {
                character.is_whitespace() || matches!(character, '{' | '}' | '"' | '\'' | '>')
            })
            .filter(|end| tail[*end..].starts_with('}'))
        } else {
            tail.find(found)
        };
        let Some(end) = end else {
            return false;
        };
        rest = &tail[end + 1..];
    }
    true
}

/// The edits that apply an abbreviation to the tag around `position`, or why there are none.
fn tag_edits(
    buffer: &BufferSnapshot,
    position: usize,
    abbreviation: &str,
) -> Result<Vec<::emmet::TextEdit>, String> {
    let text = buffer.text();
    let Some(tag) = ::emmet::enclosing_tag(&text, position) else {
        return Err(NO_TAG_MESSAGE.to_string());
    };
    let is_svelte = buffer
        .language()
        .is_some_and(|language| language.name().as_ref() == "Svelte");
    let tag_text = text.get(tag.range.clone()).unwrap_or_default();
    if is_svelte && !has_readable_expressions(tag_text) {
        return Err(format!(
            "<{}> has an expression that cannot be kept.",
            tag.name
        ));
    }
    let mut edits = ::emmet::update_tag_edits(&tag, abbreviation).map_err(|error| match error {
        ::emmet::Error::Invalid => {
            format!("'{abbreviation}' does not describe a single element.")
        }
        ::emmet::Error::TooLarge => error.to_string(),
    })?;
    if is_svelte && let Some(edit) = edits.first_mut() {
        for attribute in &tag.attributes {
            let Some(value) = attribute.value.as_ref().filter(|value| {
                value.starts_with('{') && tag_text.contains(&format!("{}={value}", attribute.name))
            }) else {
                continue;
            };
            let name = &attribute.name;
            edit.new_text = edit
                .new_text
                .replace(&format!(" {name}=\"{value}\""), &format!(" {name}={value}"));
        }
    }
    Ok(edits)
}

const NO_TAG_MESSAGE: &str = "No tag at the caret";

impl Editor {
    /// Expands the Emmet abbreviation before the only caret. Returns whether there was one, so that
    /// the key can do something else otherwise.
    pub(super) fn expand_emmet_abbreviation_at_caret(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.mode.is_full() {
            return false;
        }
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let Some((snippet, range)) = self.find_emmet_expansion(&snapshot, cx) else {
            return false;
        };
        // Undoing restores the abbreviation, also when it was typed just before.
        self.finalize_last_transaction(cx);
        self.transact(window, cx, |editor, window, cx| {
            editor
                .insert_snippet_with_autoindent(&[range], snippet, None, window, cx)
                .log_err();
        });
        true
    }

    fn find_emmet_expansion(
        &self,
        snapshot: &MultiBufferSnapshot,
        cx: &App,
    ) -> Option<(Snippet, Range<MultiBufferOffset>)> {
        let selections = self.selections.disjoint_anchors_arc();
        let [selection] = selections.as_ref() else {
            return None;
        };
        let selection = selection.range().to_offset(snapshot);
        let is_word = |character: char| character.is_alphanumeric() || character == '_';
        if !selection.is_empty()
            || snapshot
                .reversed_chars_at(selection.end)
                .next()
                .is_none_or(char::is_whitespace)
            || snapshot.chars_at(selection.end).next().is_some_and(is_word)
        {
            return None;
        }
        let (buffer, caret) = editable_buffer_at(snapshot, selection.end)?;
        let language = abbreviation_language(buffer, cx)?;

        let mut line = LineBeforeCaret::new(buffer, caret);
        let syntax = match language {
            AbbreviationLanguage::Text(language) => {
                // Which of the two it is in HTML takes the text before.
                if line.find(Syntax::Html).is_none() && line.find(Syntax::Css).is_none() {
                    return None;
                }
                let start =
                    buffer.clip_offset(caret.saturating_sub(MAX_CONTEXT_LENGTH), Bias::Right);
                let before = buffer.text_for_range(start..caret).collect::<String>();
                let syntax = ::emmet::syntax_at(language, &before)?;
                line.find(syntax)?;
                syntax
            }
            AbbreviationLanguage::Jsx => {
                let mut range = line.find(Syntax::Jsx)?;
                if line.text[range.clone()].starts_with(['(', '{']) {
                    // The brackets are those of the code around the abbreviation.
                    line.text.truncate(line.column);
                    range = line.find(Syntax::Jsx)?;
                }
                let abbreviation = line.text.get(range.clone())?;
                // `name.if` is a postfix template that does not apply here, rather than a class.
                let is_member = abbreviation
                    .starts_with(|character: char| character.is_ascii_alphabetic())
                    && abbreviation.chars().all(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '_' | '.')
                    });
                if is_member && self.ends_with_postfix_key(snapshot, selection.end, cx)
                    || !is_jsx_abbreviation(buffer, line.start + range.start, abbreviation)
                {
                    return None;
                }
                Syntax::Jsx
            }
        };
        let mut random = rand::rng();
        let mut expanded = ::emmet::expand_at(&line.text, line.column, syntax, &mut || {
            rand::Rng::random::<f64>(&mut random)
        })?;
        if syntax.is_stylesheet() {
            separate_tab_stops(&mut expanded.expansion);
        }

        let range = line.start + expanded.range.start..line.start + expanded.range.end;
        let range = shown_range(snapshot, buffer, range)?;
        let line_indentation = buffer
            .indent_size_for_line(buffer.offset_to_point(caret).row)
            .chars()
            .collect::<String>();
        let settings = snapshot.language_settings_at(range.start, cx);
        let indentation_unit = if settings.hard_tabs {
            "\t".to_string()
        } else {
            " ".repeat(settings.tab_size.get() as usize)
        };
        let snippet = Snippet::parse(&indent_snippet(
            &expanded.expansion.to_snippet(),
            &line_indentation,
            &indentation_unit,
        ))
        .log_err()?;
        Some((snippet, range))
    }

    /// Whether the file is one with tags that an abbreviation can be applied to.
    pub(crate) fn can_update_tag_with_emmet(&self, cx: &App) -> bool {
        self.mode.is_full()
            && !self.read_only(cx)
            && self
                .buffer
                .read(cx)
                .as_singleton()
                .and_then(|buffer| buffer.read(cx).language())
                .is_some_and(|language| {
                    matches!(
                        language.name().as_ref(),
                        "HTML" | "Vue" | "Vue.js" | "Svelte" | "XML"
                    )
                })
    }

    /// Asks for an abbreviation and applies its name, classes and attributes to the tag around the
    /// caret.
    pub fn update_tag_with_emmet(
        &mut self,
        _: &UpdateTagWithEmmet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_update_tag_with_emmet(cx) {
            cx.propagate();
            return;
        }
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let caret = self.selections.newest_anchor().head();
        let tag = editable_buffer_at(&snapshot, caret.to_offset(&snapshot))
            .and_then(|(buffer, offset)| ::emmet::enclosing_tag(&buffer.text(), offset));
        let Some(tag) = tag else {
            self.show_no_tag_notice(window, cx);
            return;
        };
        self.show_inline_input(
            &format!(
                "Abbreviation for <{}>, e.g. section.card#main[data-x=1]",
                tag.name
            ),
            caret,
            None,
            Vec::new(),
            move |editor, abbreviation, window, cx| {
                editor.apply_emmet_to_tag(caret, abbreviation.trim(), window, cx);
                None
            },
            |editor, _, _, cx| {
                editor.set_inline_input_preview(None, cx);
                None
            },
            window,
            cx,
        );
    }

    fn show_no_tag_notice(&self, window: &mut Window, cx: &mut Context<Self>) {
        struct NoTagToast;
        let Some(workspace) = self.workspace() else {
            return;
        };
        window.defer(cx, move |_, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(NotificationId::unique::<NoTagToast>(), NO_TAG_MESSAGE).autohide(),
                    cx,
                );
            });
        });
    }

    /// Closes the prompt once the abbreviation is applied. An error is shown in it, so that the
    /// abbreviation can be corrected.
    fn apply_emmet_to_tag(
        &mut self,
        caret: Anchor,
        abbreviation: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if abbreviation.is_empty() {
            return;
        }
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let edits = editable_buffer_at(&snapshot, caret.to_offset(&snapshot))
            .filter(|_| !self.read_only(cx))
            .ok_or_else(|| "The file cannot be edited.".to_string())
            .and_then(|(buffer, offset)| {
                tag_edits(buffer, offset, abbreviation)?
                    .into_iter()
                    .map(|edit| {
                        let range = shown_range(&snapshot, buffer, edit.range)
                            .ok_or_else(|| "A part of the tag is not shown.".to_string())?;
                        Ok((range, edit.new_text))
                    })
                    .collect::<Result<Vec<_>, String>>()
            });
        match edits {
            Err(message) => {
                self.set_inline_input_preview(Some(InlineInputPreview::Error(message)), cx);
            }
            Ok(edits) => {
                self.take_inline_input(window, cx);
                self.finalize_last_transaction(cx);
                self.transact(window, cx, |editor, _, cx| {
                    editor.buffer.update(cx, |buffer, cx| {
                        buffer.edit(edits, None, cx);
                    });
                });
                self.request_autoscroll(Autoscroll::fit(), cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use futures::StreamExt as _;
    use gpui::{KeyBinding, TestAppContext, VisualTestContext};
    use indoc::indoc;
    use language::{LanguageConfig, LanguageMatcher, rust_lang};
    use project::Project;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::{
        editor_tests::init_test,
        test::{
            editor_lsp_test_context::EditorLspTestContext, editor_test_context::EditorTestContext,
        },
    };

    fn named_language(name: &str) -> Arc<Language> {
        match name {
            "TSX" => languages::language("tsx", tree_sitter_typescript::LANGUAGE_TSX.into()),
            "JavaScript" => {
                languages::language("javascript", tree_sitter_typescript::LANGUAGE_TSX.into())
            }
            "TypeScript" => languages::language(
                "typescript",
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            ),
            _ => Arc::new(Language::new(
                LanguageConfig {
                    name: SharedString::from(name.to_string()).into(),
                    ..LanguageConfig::default()
                },
                (name == "HTML").then(|| tree_sitter_html::LANGUAGE.into()),
            )),
        }
    }

    fn set_language(name: &str, cx: &mut EditorTestContext) {
        let language = named_language(name);
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(language), cx));
    }

    async fn emmet_test_context(language: &str, cx: &mut TestAppContext) -> EditorTestContext {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        set_language(language, &mut cx);
        cx
    }

    fn tab(cx: &mut EditorTestContext) {
        cx.update_editor(|editor, window, cx| editor.tab(&Tab, window, cx));
        cx.run_until_parked();
    }

    fn undo(cx: &mut EditorTestContext) {
        cx.update_editor(|editor, window, cx| editor.undo(&Undo, window, cx));
    }

    fn press_tab(text: &str, cx: &mut EditorTestContext) {
        cx.set_state(text);
        // The tab stops of an earlier expansion would take the key.
        cx.update_editor(|editor, _, _| while editor.snippet_stack.pop().is_some() {});
        cx.run_until_parked();
        tab(cx);
    }

    #[track_caller]
    fn assert_tab(before: &str, after: &str, cx: &mut EditorTestContext) {
        press_tab(before, cx);
        cx.assert_editor_state(after);
    }

    /// Asserts that Tab only inserts white space.
    #[track_caller]
    fn assert_not_expanded(before: &str, cx: &mut EditorTestContext) {
        press_tab(before, cx);
        let without_space = |text: &str| text.split_whitespace().collect::<String>();
        let after = cx.editor_state();
        assert_eq!(without_space(&after), without_space(before));
        assert_ne!(after, before);
    }

    #[gpui::test]
    async fn test_tab_in_html(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("HTML", cx).await;
        assert_tab(
            "<body>\n  ul>li.item*2ˇ\n</body>",
            indoc! {r#"
                <body>
                  <ul>
                      <li class="item">ˇ</li>
                      <li class="item"></li>
                  </ul>
                </body>"#},
            &mut cx,
        );
        cx.simulate_input("one");
        tab(&mut cx);
        cx.simulate_input("two");
        tab(&mut cx);
        cx.assert_editor_state(indoc! {r#"
            <body>
              <ul>
                  <li class="item">one</li>
                  <li class="item">two</li>
              </ul>ˇ
            </body>"#});

        assert_tab("<p>a</p>bˇ", "<p>a</p><b>ˇ</b>", &mut cx);
        assert_tab("p{\\$HOME é}ˇ", "<p>$HOME é</p>ˇ", &mut cx);
        assert_tab("aˇ", "<a href=\"ˇ\"></a>", &mut cx);
        assert_tab("p{a bˇ}", "<p>a b</p>ˇ", &mut cx);
        assert_tab(
            "<style>\n.a { m10ˇ",
            "<style>\n.a { margin: 10px;ˇ",
            &mut cx,
        );
    }

    #[gpui::test]
    async fn test_tab_without_an_abbreviation(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("HTML", cx).await;
        for state in [
            "ˇ",
            "  ˇ<p>",
            "div ˇ",
            "diˇv",
            "caféˇ",
            "12ˇ",
            "<div claˇ",
            "<a onclick=\"() => fooˇ\">",
            "<!-- divˇ -->",
            "<script>\n  fooˇ\n</script>",
            "<style>\n.aˇ",
            "divˇ\ndivˇ",
        ] {
            assert_not_expanded(state, &mut cx);
        }
        press_tab("«divˇ»", &mut cx);
        assert_eq!(cx.buffer_text(), "    div");

        cx.update_editor(|editor, _, _| editor.set_read_only(true));
        assert_tab("divˇ", "divˇ", &mut cx);
        cx.update_editor(|editor, _, _| editor.set_read_only(false));

        for language in ["Rust", "TypeScript", "Markdown", "Jinja2"] {
            set_language(language, &mut cx);
            assert_not_expanded("divˇ", &mut cx);
        }
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(rust_lang()), cx));
        assert_not_expanded("fn a() { divˇ }", &mut cx);
    }

    #[gpui::test]
    async fn test_tab_in_templates(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("Vue", cx).await;
        assert_tab(
            "<template>\n  .aˇ",
            "<template>\n  <div class=\"a\">ˇ</div>",
            &mut cx,
        );
        assert_not_expanded("<p>{{ valueˇ }}</p>", &mut cx);
        set_language("Svelte", &mut cx);
        assert_tab(
            "{#if a}\n  pˇ\n{/if}",
            "{#if a}\n  <p>ˇ</p>\n{/if}",
            &mut cx,
        );
        assert_not_expanded("<p>{valueˇ}</p>", &mut cx);
        set_language("Django", &mut cx);
        assert_tab(
            "{% block a %}\nnavˇ",
            "{% block a %}\n<nav>ˇ</nav>",
            &mut cx,
        );
        assert_not_expanded("{% if userˇ %}", &mut cx);
    }

    #[test]
    fn test_html_templates() {
        for (name, default, expected) in [
            ("page.html.j2", false, true),
            ("page.html", false, true),
            ("nginx.conf.j2", false, false),
            ("page.j2", false, false),
            ("_form.erb", true, true),
            ("index.html.erb", true, true),
            ("database.yml.erb", true, false),
        ] {
            assert_eq!(is_html_template(name, default), expected, "{name}");
        }
    }

    #[gpui::test]
    async fn test_tab_in_stylesheets(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("CSS", cx).await;
        assert_tab(".a {\n  m10ˇ\n}", ".a {\n  margin: 10px;ˇ\n}", &mut cx);
        assert_tab(".a {\n  mˇ\n}", ".a {\n  margin: ˇ;\n}", &mut cx);

        // One caret, and the next property with the next Tab.
        assert_tab(
            ".a {\n  m+pˇ\n}",
            ".a {\n  margin: ˇ;\n  padding: ;\n}",
            &mut cx,
        );
        cx.simulate_input("1px");
        tab(&mut cx);
        cx.assert_editor_state(".a {\n  margin: 1px;\n  padding: ˇ;\n}");
        // Each typed character, and the expansion.
        for _ in 0..4 {
            undo(&mut cx);
        }
        cx.assert_editor_state(".a {\n  m+pˇ\n}");

        for state in ["m10ˇ", ".aˇ {}", ".a { /* m10ˇ */ }", ".a { 10ˇ }"] {
            assert_not_expanded(state, &mut cx);
        }
        for language in ["SCSS", "Less"] {
            set_language(language, &mut cx);
            assert_tab(
                ".a { .b { m10ˇ } }",
                ".a { .b { margin: 10px;ˇ } }",
                &mut cx,
            );
        }
    }

    #[test]
    fn test_separate_tab_stops() {
        let numbers = |abbreviation| {
            let mut expansion = ::emmet::expand(abbreviation, Syntax::Css, &mut || 0.0).unwrap();
            separate_tab_stops(&mut expansion);
            expansion
                .fields
                .iter()
                .map(|field| field.index)
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers("m"), [0]);
        assert_eq!(numbers("m10"), [0; 0]);
        assert_eq!(numbers("m+p+m"), [1, 2, 0]);
        let single = numbers("trs");
        assert!(single.len() > 1);
        let double = numbers("trs+trs");
        let expected = (1..=double.len()).collect::<Vec<_>>();
        assert_eq!(double.len(), single.len() * 2);
        assert_eq!(double, expected);
    }

    #[gpui::test]
    async fn test_tab_in_jsx(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("TSX", cx).await;
        for language in ["TSX", "JavaScript"] {
            set_language(language, &mut cx);
            for (before, after) in [
                (
                    "const a = <div>\n  .cardˇ\n</div>;",
                    "const a = <div>\n  <div className=\"card\">ˇ</div>\n</div>;",
                ),
                (
                    "const a = <div>imgˇ</div>;",
                    "const a = <div><img src=\"ˇ\" alt=\"\" /></div>;",
                ),
                (
                    "const a = <div>ul>li*2ˇ</div>;",
                    "const a = <div><ul>\n    <li>ˇ</li>\n    <li></li>\n</ul></div>;",
                ),
                (
                    "const a = <>\n  <b>x</b>\n  ul>li.a+li{x}ˇ\n</>;",
                    "const a = <>\n  <b>x</b>\n  <ul>\n      <li className=\"a\">ˇ</li>\n      <li>x</li>\n  </ul>\n</>;",
                ),
                (
                    "function A() {\n  return (\n    divˇ\n  );\n}",
                    "function A() {\n  return (\n    <div>ˇ</div>\n  );\n}",
                ),
                ("const A = () => (divˇ);", "const A = () => (<div>ˇ</div>);"),
                (
                    "const A = () => .rowˇ;",
                    "const A = () => <div className=\"row\">ˇ</div>;",
                ),
                ("const A = () => Fooˇ;", "const A = () => <Foo>ˇ</Foo>;"),
            ] {
                assert_tab(before, after, &mut cx);
            }
            for state in [
                "const div = 1;\nfooˇ",
                "divˇ",
                "function f() {\n  return valueˇ;\n}",
                "function f() {\n  return item.nameˇ;\n}",
                "function f() {\n  return String(xˇ);\n}",
                "function f() {\n  return [1, 2]ˇ;\n}",
                "const f = () => ({ a: 1 }ˇ);",
                "const s = \"divˇ\";",
                "const s = `=> divˇ`;",
                "// return divˇ",
                "const a = <div claˇ></div>;",
                "const a = <div>{itemsˇ}</div>;",
                "const a = <div>{/* divˇ */}</div>;",
            ] {
                assert_not_expanded(state, &mut cx);
            }
        }
    }

    #[gpui::test]
    async fn test_expansion_is_one_undo_step(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("HTML", cx).await;
        cx.set_state("ˇ");
        cx.simulate_input("ul>li");
        tab(&mut cx);
        cx.assert_editor_state("<ul>\n    <li>ˇ</li>\n</ul>");
        undo(&mut cx);
        cx.assert_editor_state("ul>liˇ");
    }

    #[gpui::test]
    async fn test_live_templates_and_tab_stops_come_first(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("CSS", cx).await;
        let fs = FakeFs::new(cx.executor());
        cx.update(|_, cx| ::live_templates::init(fs, cx));
        let template = ::live_templates::LiveTemplate {
            id: "m10".into(),
            abbreviation: "m10".into(),
            body: "a: $A$; b: $B$;".into(),
            contexts: vec!["css".into()],
            ..Default::default()
        };
        cx.update(|_, cx| {
            ::live_templates::LiveTemplateStore::try_global(cx)
                .unwrap()
                .update(cx, |store, cx| store.save_template(template, cx))
        })
        .await
        .unwrap();
        cx.run_until_parked();

        // The key of a postfix template is no class, except on its own.
        set_language("TSX", &mut cx);
        assert_not_expanded("const a = <p>b.ifˇ</p>;", &mut cx);
        assert_tab(
            "const a = <p>.ifˇ</p>;",
            "const a = <p><div className=\"if\">ˇ</div></p>;",
            &mut cx,
        );

        set_language("CSS", &mut cx);
        assert_tab(".a { m10ˇ }", ".a { a: ˇ; b: ; }", &mut cx);
        cx.simulate_input("p5");
        tab(&mut cx);
        cx.assert_editor_state(".a { a: p5; b: ˇ; }");
    }

    #[gpui::test]
    async fn test_tab_accepts_an_open_completion_list(cx: &mut TestAppContext) {
        init_test(cx, |_| {});
        let language = Language::new(
            LanguageConfig {
                name: "HTML".into(),
                matcher: LanguageMatcher {
                    path_suffixes: vec!["html".into()],
                    ..LanguageMatcher::default()
                }
                .into(),
                ..LanguageConfig::default()
            },
            None,
        );
        let capabilities = lsp::ServerCapabilities {
            completion_provider: Some(Default::default()),
            ..Default::default()
        };
        let mut cx = EditorLspTestContext::new(language, capabilities, cx).await;
        cx.update(|_, cx| {
            cx.bind_keys([
                KeyBinding::new("tab", Tab, Some("Editor")),
                KeyBinding::new(
                    "tab",
                    ComposeCompletion::default(),
                    Some("Editor && showing_completions"),
                ),
            ])
        });
        let mut requests =
            cx.set_request_handler::<lsp::request::Completion, _, _>(|_, params, _| async move {
                let end = params.text_document_position.position;
                let start = lsp::Position::new(end.line, end.character.saturating_sub(3));
                Ok(Some(lsp::CompletionResponse::Array(vec![
                    lsp::CompletionItem {
                        label: "nav".into(),
                        kind: Some(lsp::CompletionItemKind::SNIPPET),
                        insert_text_format: Some(lsp::InsertTextFormat::SNIPPET),
                        text_edit: Some(lsp::CompletionTextEdit::Edit(lsp::TextEdit::new(
                            lsp::Range::new(start, end),
                            "<nav class=\"server\">$0</nav>".into(),
                        ))),
                        ..Default::default()
                    },
                ])))
            });
        cx.set_state("navˇ");
        cx.update_editor(|editor, window, cx| {
            editor.show_completions(&ShowCompletions, window, cx)
        });
        requests.next().await;
        cx.condition(|editor, _| editor.context_menu_visible())
            .await;
        cx.simulate_keystroke("tab");
        cx.run_until_parked();
        cx.assert_editor_state("<nav class=\"server\">ˇ</nav>");

        cx.set_state("navˇ");
        cx.update_editor(|editor, window, cx| editor.hide_context_menu(window, cx));
        cx.simulate_keystroke("tab");
        cx.assert_editor_state("<nav>ˇ</nav>");
    }

    async fn workspace_test_context(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, EditorTestContext) {
        init_test(cx, |_| {});
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut visual_context = VisualTestContext::from_window(*window, cx);
        let buffer = project.update(&mut visual_context, |project, cx| {
            project.create_local_buffer("", Some(named_language("HTML")), false, cx)
        });
        let editor = workspace.update_in(&mut visual_context, |workspace, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor
        });
        let context = EditorTestContext::for_editor_in(editor, &mut visual_context).await;
        (workspace, context)
    }

    fn enter_abbreviation(abbreviation: &str, cx: &mut EditorTestContext) {
        cx.dispatch_action(UpdateTagWithEmmet);
        cx.update_editor(|editor, window, cx| {
            let input = editor.pending_inline_input().unwrap().editor.clone();
            input.update(cx, |input, cx| input.set_text(abbreviation, window, cx));
        });
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| editor.confirm_inline_input(window, cx));
        cx.run_until_parked();
    }

    fn prompt_error(cx: &mut EditorTestContext) -> Option<InlineInputPreview> {
        cx.update_editor(|editor, _, _| editor.pending_inline_input()?.preview.clone())
    }

    #[gpui::test]
    async fn test_update_tag(cx: &mut TestAppContext) {
        let (_, mut cx) = workspace_test_context(cx).await;
        let text = "<div class=\"a\">\n  <p>é</p>\nˇ</div>";
        cx.set_state(text);
        enter_abbreviation("section.b#y[title='say \"hi\"']", &mut cx);
        assert_eq!(
            cx.buffer_text(),
            "<section class=\"a b\" id=\"y\" title=\"say &quot;hi&quot;\">\n  <p>é</p>\n</section>"
        );
        assert!(cx.update_editor(|editor, window, cx| {
            editor.pending_inline_input().is_none() && editor.focus_handle(cx).is_focused(window)
        }));
        undo(&mut cx);
        cx.assert_editor_state(text);

        // The prompt stays open to correct the abbreviation.
        enter_abbreviation("ul>li", &mut cx);
        assert_eq!(
            prompt_error(&mut cx),
            Some(InlineInputPreview::Error(
                "'ul>li' does not describe a single element.".into()
            ))
        );
        cx.assert_editor_state(text);
        enter_abbreviation(" ", &mut cx);
        assert_eq!(prompt_error(&mut cx), None);
        cx.assert_editor_state(text);
    }

    #[gpui::test]
    async fn test_update_tag_without_a_tag(cx: &mut TestAppContext) {
        let (workspace, mut cx) = workspace_test_context(cx).await;
        cx.set_state("tˇext <p>x</p>");
        cx.dispatch_action(UpdateTagWithEmmet);
        cx.run_until_parked();
        assert!(cx.update_editor(|editor, _, _| editor.pending_inline_input().is_none()));
        workspace.read_with(&cx.cx, |workspace, _| {
            assert_eq!(workspace.notification_ids().len(), 1);
        });
    }

    #[gpui::test]
    async fn test_update_tag_availability(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("HTML", cx).await;
        for (language, expected) in [
            ("HTML", true),
            ("Vue", true),
            ("XML", true),
            ("CSS", false),
            ("TSX", false),
        ] {
            set_language(language, &mut cx);
            cx.run_until_parked();
            let is_available =
                cx.update_editor(|editor, _, cx| editor.can_update_tag_with_emmet(cx));
            assert_eq!(is_available, expected, "{language}");
        }
        set_language("HTML", &mut cx);
        cx.update_editor(|editor, _, cx| {
            editor.set_read_only(true);
            assert!(!editor.can_update_tag_with_emmet(cx));
        });
    }

    #[gpui::test]
    async fn test_update_tag_in_svelte(cx: &mut TestAppContext) {
        let mut cx = emmet_test_context("Svelte", cx).await;
        cx.set_state("<Aˇ class={a} {...rest} on:click={b}>x</A>");
        enter_abbreviation(".c[id=d]", &mut cx);
        assert_eq!(
            cx.buffer_text(),
            "<A class=\"{a} c\" {...rest} on:click={b} id=\"d\">x</A>"
        );
        for text in [
            "<bˇ on:click={() => a()}>x</b>",
            "<bˇ class={a ? 'b' : 'c'}>x</b>",
        ] {
            cx.set_state(text);
            enter_abbreviation(".c", &mut cx);
            assert_eq!(
                prompt_error(&mut cx),
                Some(InlineInputPreview::Error(
                    "<b> has an expression that cannot be kept.".into()
                ))
            );
            cx.assert_editor_state(text);
        }
    }
}
