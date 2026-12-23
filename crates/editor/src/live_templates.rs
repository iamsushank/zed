use std::sync::LazyLock;

use ::live_templates::{
    EXPRESSION_VARIABLE, ExpansionContext, ExpansionKey, LiveTemplate, LiveTemplateStore,
    SurroundedText, TemplateFunctions, TemplateScope, expand_each, language_id,
    retain_applicable_at, suggest_variable_name,
};
use project::{CompletionDisplayOptions, CompletionSource};
use regex::Regex;
use settings::SnippetSortOrder;

use super::{completions::USER_SNIPPETS_SERVER_ID, *};

const MAX_ABBREVIATION_LENGTH: usize = 64;

/// Enough to see what precedes a template, without copying a large file.
const TEXT_BEFORE_LENGTH: usize = 1_000;

const NAME_LOOKUP_LENGTH: usize = 20_000;

fn is_abbreviation_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$' | '!' | '#' | '@' | '-')
}

/// The text before a position that can be a template's abbreviation, possibly empty. `None` after a
/// dot, where members are typed.
fn abbreviation_before(
    snapshot: &MultiBufferSnapshot,
    position: MultiBufferOffset,
) -> Option<String> {
    let mut reversed = Vec::new();
    for character in snapshot.reversed_chars_at(position) {
        if character == '.' || reversed.len() > MAX_ABBREVIATION_LENGTH {
            return None;
        }
        if !is_abbreviation_character(character) {
            break;
        }
        reversed.push(character);
    }
    Some(reversed.into_iter().rev().collect())
}

/// Whether fuzzy matching can find the query in the text.
pub(super) fn is_subsequence(query: &str, text: &str) -> bool {
    let mut characters = text.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|query_character| characters.any(|character| character == query_character))
}

/// The buffer at a position, unless the text there cannot be edited, as in a deleted diff hunk.
pub(super) fn editable_buffer_at(
    snapshot: &MultiBufferSnapshot,
    position: MultiBufferOffset,
) -> Option<(&BufferSnapshot, usize)> {
    let anchor = snapshot.anchor_before(position);
    if anchor.diff_base_anchor().is_some() {
        return None;
    }
    let (anchor, buffer) = snapshot.anchor_to_buffer_anchor(anchor)?;
    buffer
        .capability
        .editable()
        .then(|| (buffer, text::ToOffset::to_offset(&anchor, buffer)))
}

pub(super) fn template_language_at(
    snapshot: &MultiBufferSnapshot,
    position: MultiBufferOffset,
) -> Option<String> {
    let (buffer, offset) = editable_buffer_at(snapshot, position)?;
    // Hidden languages are those within comments, regular expressions and the like.
    let language = buffer
        .syntax_layers_for_range(offset..offset, false)
        .last()
        .map(|layer| layer.language.clone())
        .or_else(|| buffer.language().cloned())?;
    Some(language_id(language.name().as_ref()))
}

/// Whether text at `start..end` is part of a comment or a string that begins before it.
pub(super) fn is_in_comment_or_string(buffer: &BufferSnapshot, start: usize, end: usize) -> bool {
    let Some(layer) = buffer.syntax_layers_for_range(start..end, false).last() else {
        return false;
    };
    let lookup_start = if start == end {
        start.saturating_sub(1)
    } else {
        start
    };
    let mut node = layer.node().descendant_for_byte_range(lookup_start, end);
    while let Some(current) = node {
        let kind = current.kind();
        if kind.ends_with("substitution")
            || matches!(kind, "interpolation" | "interpolated_expression")
        {
            return false;
        }
        if current.start_byte() < start {
            let extends_beyond = current.end_byte() > start;
            if kind.contains("comment") {
                let is_closed = !extends_beyond
                    && buffer
                        .chars_at(current.start_byte())
                        .take(2)
                        .eq("/*".chars());
                return !is_closed;
            }
            if extends_beyond
                && (kind.contains("string")
                    || kind.contains("heredoc")
                    || matches!(kind, "char_literal" | "character_literal" | "rune_literal"))
            {
                return true;
            }
        }
        node = current.parent();
    }
    false
}

/// Drops the templates that do not apply to an abbreviation at `start..end`.
pub(super) fn retain_applicable(
    templates: &mut Vec<Arc<LiveTemplate>>,
    snapshot: &MultiBufferSnapshot,
    language: &str,
    start: MultiBufferOffset,
    end: MultiBufferOffset,
) {
    retain_applicable_at(templates, language, || {
        let text_start =
            snapshot.clip_offset(start.saturating_sub_usize(TEXT_BEFORE_LENGTH), Bias::Left);
        snapshot.text_for_range(text_start..start).collect()
    });
    if templates
        .iter()
        .any(|template| template.scope == TemplateScope::Code)
        && let Some((buffer, buffer_end)) = editable_buffer_at(snapshot, end)
        && is_in_comment_or_string(buffer, buffer_end.saturating_sub(end - start), buffer_end)
    {
        templates.retain(|template| template.scope == TemplateScope::Any);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnclosingItem {
    Type,
    Function,
}

/// The name of the innermost type or function around a position.
fn enclosing_name(buffer: &BufferSnapshot, offset: usize, item: EnclosingItem) -> Option<String> {
    let mut unparsed_start =
        buffer.clip_offset(offset.saturating_sub(NAME_LOOKUP_LENGTH), Bias::Left);
    let layer = buffer.syntax_layers_for_range(offset..offset, false).last();
    if let Some(layer) = layer {
        let mut error_start = None;
        let mut node = layer
            .node()
            .descendant_for_byte_range(offset.saturating_sub(1), offset);
        while let Some(current) = node {
            node = current.parent();
            if current.is_error() {
                error_start = Some(current.start_byte());
            }
            let kind = current.kind();
            let is_definition = [
                "_declaration",
                "_definition",
                "_item",
                "_specifier",
                "_spec",
            ]
            .iter()
            .any(|suffix| kind.ends_with(suffix));
            let words: &[&str] = match item {
                EnclosingItem::Type => &[
                    "class",
                    "interface",
                    "struct",
                    "enum",
                    "trait",
                    "impl",
                    "object",
                    "record",
                ],
                EnclosingItem::Function => &["function", "method", "constructor"],
            };
            if !is_definition
                || !kind.split('_').any(|word| words.contains(&word))
                || current.start_byte() >= offset
            {
                continue;
            }

            let mut name = current.child_by_field_name(if kind.starts_with("impl") {
                "type"
            } else {
                "name"
            });
            // In C the name is inside the declarator, which may be nested.
            let mut declarator = current.child_by_field_name("declarator");
            while name.is_none() && declarator.is_some() {
                let inner = declarator.and_then(|node| node.child_by_field_name("declarator"));
                if inner.is_none() {
                    name = declarator;
                }
                declarator = inner;
            }
            let name = name.or_else(|| {
                (0..current.named_child_count())
                    .filter_map(|index| current.named_child(index as u32))
                    .find(|child| child.kind().ends_with("identifier"))
            });
            if let Some(name) = name {
                let text = buffer
                    .text_for_range(name.start_byte()..name.end_byte())
                    .collect::<String>();
                let without_parameters = text.split('<').next().unwrap_or_default();
                let simple_name = without_parameters
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .trim();
                if !simple_name.is_empty() {
                    return Some(simple_name.to_string());
                }
            }
        }
        unparsed_start = unparsed_start.max(error_start?);
    }

    // Code being typed may not parse, and some languages have no grammar here.
    static TYPE_DEFINITION: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:class|interface|struct|enum|trait|object|record|impl(?:<[^>\n]*>)?(?:\s+[\w:<>]+\s+for)?)\s+([A-Za-z_$][\w$]*)",
        )
        .log_err()
    });
    static FUNCTION_DEFINITION: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"\b(?:fn|def|func|function|fun)\s+(?:\([^)\n]*\)\s*)?([A-Za-z_$][\w$]*)\s*[(<]")
            .log_err()
    });
    let regex = match item {
        EnclosingItem::Type => &TYPE_DEFINITION,
        EnclosingItem::Function => &FUNCTION_DEFINITION,
    };
    let text = buffer
        .text_for_range(unparsed_start..offset)
        .collect::<String>();
    let captures = regex.as_ref()?.captures_iter(&text).last()?;
    Some(captures.get(1)?.as_str().to_string())
}

/// The expression that a postfix template replaces.
pub(super) struct ReplacedExpression<'a> {
    pub(super) text: &'a str,
    /// What `$EXPR$` stands for: the text, possibly in parentheses.
    pub(super) value: &'a str,
}

/// Where one copy of a template goes.
struct ExpansionSite<'a> {
    snapshot: &'a MultiBufferSnapshot,
    position: MultiBufferOffset,
    line_indentation: String,
    indentation_unit: String,
    expression: Option<&'a str>,
    cx: &'a App,
}

impl<'a> ExpansionSite<'a> {
    fn new(
        snapshot: &'a MultiBufferSnapshot,
        position: MultiBufferOffset,
        expression: Option<&'a str>,
        cx: &'a App,
    ) -> Self {
        let line_start = Point::new(position.to_point(snapshot).row, 0);
        let line_indentation = snapshot
            .text_for_range(line_start..position.to_point(snapshot))
            .flat_map(str::chars)
            .take_while(|character| matches!(character, ' ' | '\t'))
            .collect();
        let settings = snapshot.language_settings_at(position, cx);
        let indentation_unit = if settings.hard_tabs {
            "\t".to_string()
        } else {
            " ".repeat(settings.tab_size.get() as usize)
        };
        Self {
            snapshot,
            position,
            line_indentation,
            indentation_unit,
            expression,
            cx,
        }
    }

    fn enclosing_name(&self, item: EnclosingItem) -> Option<String> {
        let (buffer, offset) = editable_buffer_at(self.snapshot, self.position)?;
        enclosing_name(buffer, offset, item)
    }

    /// What starts and ends a comment here, or nothing within one.
    fn comment_delimiters(&self) -> (String, String) {
        let is_in_comment = editable_buffer_at(self.snapshot, self.position)
            .is_some_and(|(buffer, offset)| is_in_comment_or_string(buffer, offset, offset));
        if is_in_comment {
            return Default::default();
        }
        let scope = self.snapshot.language_scope_at(self.position);
        let line_comment = scope
            .as_ref()
            .and_then(|scope| scope.line_comment_prefixes().first());
        let block_comment = scope.as_ref().and_then(|scope| scope.block_comment());
        match (line_comment, block_comment) {
            (None, Some(block_comment)) => (
                format!("{} ", block_comment.start.trim_end()),
                format!(" {}", block_comment.end.trim_start()),
            ),
            (Some(line_comment), _) => (format!("{} ", line_comment.trim_end()), String::new()),
            (None, None) => ("// ".to_string(), String::new()),
        }
    }
}

impl TemplateFunctions for ExpansionSite<'_> {
    fn call(&self, function: &str) -> Option<String> {
        let file = || self.snapshot.file_at(self.position);
        match function {
            "className" => self.enclosing_name(EnclosingItem::Type),
            "methodName" | "functionName" => self.enclosing_name(EnclosingItem::Function),
            "fileName" => Some(file()?.file_name(self.cx).to_string()),
            "fileNameWithoutExtension" => {
                let name = file()?.file_name(self.cx);
                Some(match name.rsplit_once('.') {
                    Some((stem, _)) if !stem.is_empty() => stem.to_string(),
                    _ => name.to_string(),
                })
            }
            "filePath" => {
                let file = file()?;
                let path = file
                    .as_local()
                    .map_or_else(|| file.full_path(self.cx), |file| file.abs_path(self.cx));
                Some(path.to_string_lossy().into_owned())
            }
            "user" => Some(
                util::paths::home_dir()
                    .file_name()?
                    .to_string_lossy()
                    .into_owned(),
            ),
            "clipboard" => self.cx.read_from_clipboard()?.text(),
            "commentStart" => Some(self.comment_delimiters().0),
            "commentEnd" => Some(self.comment_delimiters().1),
            "lineCommentStart" => self
                .snapshot
                .language_scope_at(self.position)
                .and_then(|scope| Some(scope.line_comment_prefixes().first()?.trim_end().into())),
            "expressionText" => Some(self.expression?.to_string()),
            "suggestVariableName" => suggest_variable_name(
                self.expression?,
                &template_language_at(self.snapshot, self.position)?,
            ),
            _ => None,
        }
    }
}

fn live_template_completion(template: &LiveTemplate, range: Range<text::Anchor>) -> Completion {
    let text = if template.description.is_empty() {
        template.abbreviation.clone()
    } else {
        format!("{} {}", template.abbreviation, template.description)
    };
    Completion {
        match_start: Some(range.start),
        replace_range: range,
        new_text: template.abbreviation.clone(),
        label: CodeLabel::new(text, 0..template.abbreviation.len(), Vec::new()),
        documentation: None,
        source: CompletionSource::LiveTemplate {
            template_id: template.id.as_str().into(),
        },
        icon_path: None,
        icon_color: None,
        snippet_deduplication_key: None,
        insert_text_mode: None,
        confirm: None,
        group: None,
    }
}

pub(super) struct LiveTemplateCompletion {
    completion: Completion,
    /// Whether the user added or edited the template.
    is_customized: bool,
}

/// Adds the templates, keeping one item for a label that a snippet has too. Snippets of the user
/// win over built-in templates, and templates over the snippets of a language server.
pub(super) fn merge_live_templates(
    completions: &mut Vec<Completion>,
    mut templates: Vec<LiveTemplateCompletion>,
) {
    if templates.is_empty() {
        return;
    }
    let user_snippets = completions
        .iter()
        .filter(|completion| completion.source.server_id() == Some(USER_SNIPPETS_SERVER_ID))
        .map(|completion| completion.label.filter_text().to_string())
        .collect::<HashSet<_>>();
    templates.retain(|template| {
        template.is_customized || !user_snippets.contains(template.completion.label.filter_text())
    });

    let abbreviations = templates
        .iter()
        .map(|template| template.completion.label.filter_text().to_string())
        .collect::<HashSet<_>>();
    completions.retain(|completion| {
        // Functions and the like can have the name of a template, and stay.
        let is_snippet = match completion.kind() {
            Some(CompletionItemKind::SNIPPET) => true,
            Some(CompletionItemKind::KEYWORD) | None => completion.is_snippet(),
            _ => false,
        };
        !is_snippet || !abbreviations.contains(completion.label.filter_text())
    });
    completions.extend(templates.into_iter().map(|template| template.completion));
}

impl Editor {
    /// Expands the abbreviation before the carets. Returns whether there was one, so that the key
    /// can do something else otherwise.
    pub(super) fn expand_live_template_at_carets(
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
        if store.expansion_key() != ExpansionKey::Tab {
            return false;
        }
        let index = store.index().clone();

        let snapshot = self.buffer.read(cx).snapshot(cx);
        let mut carets = Vec::new();
        let mut abbreviation = None;
        for selection in self.selections.disjoint_anchors_arc().iter() {
            let caret = selection.head().to_offset(&snapshot);
            let is_within_word = snapshot
                .chars_at(caret)
                .next()
                .is_some_and(|character| character.is_alphanumeric() || character == '_');
            if selection.start != selection.end
                && !selection.range().to_offset(&snapshot).is_empty()
                || is_within_word
            {
                return false;
            }
            match abbreviation_before(&snapshot, caret) {
                Some(found)
                    if !found.is_empty()
                        && abbreviation.as_ref().is_none_or(|other| *other == found) =>
                {
                    abbreviation = Some(found);
                }
                _ => return false,
            }
            carets.push(caret);
        }
        let Some(abbreviation) = abbreviation else {
            return false;
        };
        if !index.has_abbreviation(&abbreviation) {
            return false;
        }

        let ranges = carets
            .into_iter()
            .map(|caret| caret.saturating_sub_usize(abbreviation.len())..caret)
            .collect::<Vec<_>>();
        let mut applicable: Option<Vec<Arc<LiveTemplate>>> = None;
        for range in &ranges {
            let Some(language) = template_language_at(&snapshot, range.end) else {
                return false;
            };
            let mut templates = index.with_abbreviation(&language, &abbreviation);
            retain_applicable(&mut templates, &snapshot, &language, range.start, range.end);
            match &mut applicable {
                None => applicable = Some(templates),
                Some(applicable) => applicable
                    .retain(|template| templates.iter().any(|other| other.id == template.id)),
            }
        }
        let applicable = applicable.unwrap_or_default();
        match applicable.as_slice() {
            [] => false,
            [template] => {
                self.expand_live_template(template, ranges, None, None, window, cx)
                    .log_err();
                true
            }
            templates => {
                let newest_caret = self.selections.newest_anchor().head().to_offset(&snapshot);
                self.show_live_template_menu(
                    templates,
                    newest_caret.saturating_sub_usize(abbreviation.len())..newest_caret,
                    &snapshot,
                    window,
                    cx,
                );
                true
            }
        }
    }

    /// Lists the templates that apply at the caret.
    pub fn insert_live_template(
        &mut self,
        _: &InsertLiveTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.mode.is_full() {
            cx.propagate();
            return;
        }
        if self.read_only(cx) {
            return;
        }
        let Some(store) = LiveTemplateStore::try_global(cx) else {
            return;
        };
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let selection = self.selections.newest_anchor().range().to_offset(&snapshot);
        let position = selection.start;
        let Some(language) = template_language_at(&snapshot, position) else {
            return;
        };
        let mut templates = store.read(cx).index().all(&language);
        let abbreviation = abbreviation_before(&snapshot, position)
            .filter(|abbreviation| {
                selection.is_empty()
                    && templates
                        .iter()
                        .any(|template| is_subsequence(abbreviation, &template.abbreviation))
            })
            .unwrap_or_default();
        let start = position.saturating_sub_usize(abbreviation.len());
        retain_applicable(&mut templates, &snapshot, &language, start, position);
        self.show_live_template_menu(&templates, start..position, &snapshot, window, cx);
    }

    /// Replaces each range with the template. Undone in one step.
    pub(super) fn expand_live_template(
        &mut self,
        template: &LiveTemplate,
        ranges: Vec<Range<MultiBufferOffset>>,
        surrounded: Option<SurroundedText>,
        expression: Option<ReplacedExpression>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let expansions = {
            let predefined = expression
                .as_ref()
                .map(|expression| (EXPRESSION_VARIABLE, expression.value));
            let sites = ranges
                .iter()
                .map(|range| {
                    ExpansionSite::new(
                        &snapshot,
                        range.start,
                        expression.as_ref().map(|expression| expression.text),
                        cx,
                    )
                })
                .collect::<Vec<_>>();
            let contexts = sites
                .iter()
                .map(|site| ExpansionContext {
                    functions: site,
                    selection: surrounded,
                    predefined: predefined.as_slice(),
                    line_indentation: &site.line_indentation,
                    indentation_unit: &site.indentation_unit,
                })
                .collect::<Vec<_>>();
            expand_each(template, &contexts)?
        };
        let show_completions = expansions
            .first()
            .map(|expansion| expansion.completing.clone())
            .unwrap_or_default();
        let insertions = ranges
            .into_iter()
            .zip(expansions.iter().map(|expansion| &expansion.snippet))
            .collect::<Vec<_>>();

        // Undoing restores the abbreviation, also when it was typed just before.
        self.finalize_last_transaction(cx);
        let mut result = Ok(());
        self.transact(window, cx, |editor, window, cx| {
            result = editor.insert_snippets(&insertions, show_completions, None, window, cx);
        });
        result
    }

    /// Lists the templates at the caret, filtered by the text in `range`. Typing filters further.
    fn show_live_template_menu(
        &mut self,
        templates: &[Arc<LiveTemplate>],
        range: Range<MultiBufferOffset>,
        snapshot: &MultiBufferSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hide_context_menu(window, cx);
        let query = snapshot.text_for_range(range.clone()).collect::<String>();
        let Some((start, _)) =
            snapshot.anchor_to_buffer_anchor(snapshot.anchor_before(range.start))
        else {
            return;
        };
        let Some((end, _)) = snapshot.anchor_to_buffer_anchor(snapshot.anchor_before(range.end))
        else {
            return;
        };
        let Some(buffer) = self.buffer.read(cx).buffer(end.buffer_id) else {
            return;
        };
        let completions = templates
            .iter()
            .map(|template| live_template_completion(template, start..end))
            .collect::<Vec<_>>();

        let query = Arc::new(query);
        let id = post_inc(&mut self.next_completion_id);
        let mut menu = CompletionsMenu::new(
            id,
            CompletionsMenuSource::LiveTemplates,
            true,
            false,
            snapshot.anchor_after(range.end),
            Some(query.clone()),
            false,
            buffer.clone(),
            completions.into(),
            None,
            CompletionDisplayOptions::default(),
            SnippetSortOrder::Inline,
            None,
            None,
            cx,
        );
        let matches = menu.do_async_filtering(query, end, &buffer, cx);
        let task = cx.spawn_in(window, async move |editor, cx| {
            let matches = matches.await;
            editor
                .update_in(cx, |editor, window, cx| {
                    menu.set_filter_results(matches, None, window, cx);
                    if !menu.visible() || !editor.focus_handle.is_focused(window) {
                        return;
                    }
                    *editor.context_menu.borrow_mut() = Some(CodeContextMenu::Completions(menu));
                    crate::hover_popover::hide_hover(editor, cx);
                    if editor.show_edit_predictions_in_menu() {
                        editor.update_visible_edit_prediction(window, cx);
                    } else {
                        editor.discard_edit_prediction(EditPredictionDiscardReason::Ignored, cx);
                    }
                    cx.notify();
                })
                .log_err();
        });
        self.completion_tasks.push((id, task));
    }

    /// The templates to list with the other completions. Unless the user asked for completions,
    /// they are left out where a word is likely meant as such, since Enter would replace it.
    pub(super) fn live_template_completions(
        &self,
        position: Anchor,
        is_requested: bool,
        requires_strong_match: bool,
        cx: &App,
    ) -> Vec<LiveTemplateCompletion> {
        if !self.mode.is_full() || self.read_only(cx) {
            return Vec::new();
        }
        let Some(store) = LiveTemplateStore::try_global(cx) else {
            return Vec::new();
        };
        let store = store.read(cx);
        if !store.show_in_completion() {
            return Vec::new();
        }
        let snapshot = self.buffer.read(cx).read(cx);
        let caret = position.to_offset(&snapshot);
        let Some(abbreviation) = abbreviation_before(&snapshot, caret) else {
            return Vec::new();
        };
        let Some(first_character) = abbreviation.chars().next() else {
            return Vec::new();
        };
        if requires_strong_match && abbreviation.chars().nth(1).is_none() {
            return Vec::new();
        }
        let Some(language) = template_language_at(&snapshot, caret) else {
            return Vec::new();
        };
        if !is_requested && !store.index().covers_language(&language) {
            return Vec::new();
        }
        let mut templates = store
            .index()
            .with_first_character(&language, first_character);
        let lowercase_abbreviation = abbreviation.to_lowercase();
        templates.retain(|template| {
            if requires_strong_match {
                template
                    .abbreviation
                    .to_lowercase()
                    .starts_with(&lowercase_abbreviation)
            } else {
                is_subsequence(&abbreviation, &template.abbreviation)
            }
        });
        if templates.is_empty() {
            return Vec::new();
        }
        let start = caret.saturating_sub_usize(abbreviation.len());
        if !is_requested
            && editable_buffer_at(&snapshot, caret).is_some_and(|(buffer, caret)| {
                let start = caret.saturating_sub(abbreviation.len());
                is_in_comment_or_string(buffer, start, caret)
            })
        {
            return Vec::new();
        }
        retain_applicable(&mut templates, &snapshot, &language, start, caret);

        let anchors = snapshot
            .anchor_to_buffer_anchor(snapshot.anchor_before(start))
            .zip(snapshot.anchor_to_buffer_anchor(snapshot.anchor_before(caret)));
        let Some(((start, _), (end, _))) = anchors else {
            return Vec::new();
        };
        templates
            .iter()
            .map(|template| LiveTemplateCompletion {
                completion: live_template_completion(template, start..end),
                is_customized: store.is_customized(&template.id),
            })
            .collect()
    }

    /// Filters the open template menu by the text before the caret. Returns false after closing the
    /// menu, when that text cannot be an abbreviation of a listed template.
    pub(super) fn update_live_template_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let head = self.selections.newest_anchor().head().to_offset(&snapshot);
        let caret = snapshot
            .anchor_to_buffer_anchor(snapshot.anchor_before(head))
            .map(|(anchor, _)| anchor);
        let is_updated = match (self.context_menu.borrow_mut().as_mut(), caret) {
            (Some(CodeContextMenu::Completions(menu)), Some(caret)) => {
                let buffer = menu.buffer.clone();
                let buffer_snapshot = buffer.read(cx).snapshot();
                let query = {
                    let completions = menu.completions.borrow();
                    completions
                        .first()
                        .and_then(|completion| completion.match_start)
                        .filter(|start| {
                            start.buffer_id == caret.buffer_id
                                && start.cmp(&caret, &buffer_snapshot).is_le()
                        })
                        .map(|start| {
                            buffer_snapshot
                                .text_for_range(start..caret)
                                .collect::<String>()
                        })
                        .filter(|query| {
                            query.chars().all(is_abbreviation_character)
                                && completions.iter().any(|completion| {
                                    is_subsequence(query, completion.label.filter_text())
                                })
                        })
                };
                match query {
                    Some(query) => {
                        menu.filter(Arc::new(query), caret, &buffer, None, window, cx);
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        };
        if !is_updated {
            self.hide_context_menu(window, cx);
        }
        is_updated
    }

    /// Expands a template chosen from a menu, replacing the text that was used to find it.
    pub(super) fn confirm_live_template(
        &mut self,
        template_id: &str,
        match_start: Option<text::Anchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let template = LiveTemplateStore::try_global(cx)
            .and_then(|store| store.read(cx).template(template_id).cloned())
            .with_context(|| format!("no live template {template_id:?}"))?;
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let newest_selection = self.selections.newest_anchor().range().to_offset(&snapshot);
        let query = match_start
            .and_then(|start| snapshot.anchor_in_buffer(start))
            .map(|start| start.to_offset(&snapshot))
            .filter(|start| newest_selection.is_empty() && *start < newest_selection.end)
            .map(|start| {
                snapshot
                    .text_for_range(start..newest_selection.end)
                    .collect::<String>()
            })
            .unwrap_or_default();
        let ranges = self
            .selections
            .disjoint_anchors_arc()
            .iter()
            .map(|selection| {
                let range = selection.range().to_offset(&snapshot);
                let start = range.start.saturating_sub_usize(query.len());
                if range.is_empty() && snapshot.contains_str_at(start, &query) {
                    start..range.end
                } else {
                    range
                }
            })
            .collect();
        self.expand_live_template(&template, ranges, None, None, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use ::live_templates::TemplateVariable;
    use gpui::{ClipboardItem, TestAppContext};
    use language::rust_lang;
    use project::FakeFs;

    use super::*;
    use crate::{
        editor_tests::init_test,
        test::{
            editor_lsp_test_context::EditorLspTestContext, editor_test_context::EditorTestContext,
        },
    };

    async fn template_test_context(cx: &mut TestAppContext) -> EditorTestContext {
        init_test(cx, |_| {});
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| ::live_templates::init(fs, cx));
        cx.run_until_parked();
        let mut cx = EditorTestContext::new(cx).await;
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(rust_lang()), cx));
        cx
    }

    fn rust_template(id: &str, abbreviation: &str, body: &str) -> LiveTemplate {
        LiveTemplate {
            id: id.into(),
            abbreviation: abbreviation.into(),
            description: format!("{id} description"),
            body: body.into(),
            contexts: vec!["rust".into()],
            ..LiveTemplate::default()
        }
    }

    async fn save_template(template: LiveTemplate, cx: &mut EditorTestContext) {
        cx.update(|_, cx| {
            let store = LiveTemplateStore::try_global(cx).unwrap();
            store.update(cx, |store, cx| store.save_template(template, cx))
        })
        .await
        .unwrap();
        cx.run_until_parked();
    }

    fn tab(cx: &mut EditorTestContext) {
        cx.update_editor(|editor, window, cx| editor.tab(&Tab, window, cx));
        cx.run_until_parked();
    }

    fn menu_labels(cx: &mut EditorTestContext) -> Option<Vec<String>> {
        cx.update_editor(|editor, _, _| {
            let menu = editor.context_menu.borrow();
            let Some(CodeContextMenu::Completions(menu)) = menu.as_ref() else {
                return None;
            };
            let entries = menu.entries.borrow();
            let completions = menu.completions.borrow();
            Some(
                entries
                    .iter()
                    .filter_map(|entry| entry.as_match())
                    .map(|entry| completions[entry.candidate_id].label.text.clone())
                    .collect(),
            )
        })
    }

    #[gpui::test]
    async fn test_tab_expands_a_template(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        cx.set_state(indoc::indoc! {"
            mod a {
                fnrˇ
            }
        "});
        tab(&mut cx);
        cx.assert_editor_state(indoc::indoc! {"
            mod a {
                fn ˇ() ->  {
                    
                }
            }
        "});
        cx.simulate_input("run");
        tab(&mut cx);
        cx.simulate_input("x: u8");
        tab(&mut cx);
        cx.simulate_input("u8");
        tab(&mut cx);
        cx.assert_editor_state(indoc::indoc! {"
            mod a {
                fn run(x: u8) -> u8 {
                    ˇ
                }
            }
        "});
    }

    #[gpui::test]
    async fn test_expansion_is_one_undo_step(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        cx.set_state("ˇ");
        cx.simulate_input("loop");
        tab(&mut cx);
        cx.assert_editor_state("loop {\n    ˇ\n}");
        cx.update_editor(|editor, window, cx| editor.undo(&Undo, window, cx));
        cx.assert_editor_state("loopˇ");
    }

    #[gpui::test]
    async fn test_tab_expands_at_several_carets(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        cx.set_state("letˇ\nmod a {\n    letˇ\n}\n");
        tab(&mut cx);
        cx.assert_editor_state("let ˇ = ;\nmod a {\n    let ˇ = ;\n}\n");
        cx.simulate_input("x");
        tab(&mut cx);
        cx.assert_editor_state("let x = ˇ;\nmod a {\n    let x = ˇ;\n}\n");
        cx.update_editor(|editor, window, cx| {
            editor.undo(&Undo, window, cx);
            editor.undo(&Undo, window, cx);
        });
        cx.assert_editor_state("letˇ\nmod a {\n    letˇ\n}\n");

        // Different abbreviations.
        cx.set_state("letˇ\nloopˇ\n");
        tab(&mut cx);
        cx.assert_editor_state("let ˇ\nloop    ˇ\n");
    }

    #[gpui::test]
    async fn test_carets_with_different_values(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        save_template(
            LiveTemplate {
                variables: vec![TemplateVariable {
                    name: "NAME".into(),
                    expression: "className()".into(),
                    skip_if_defined: true,
                    ..TemplateVariable::default()
                }],
                ..rust_template("name", "nm", "$NAME$;")
            },
            &mut cx,
        )
        .await;
        cx.set_state("impl Foo {\n    nmˇ\n}\nnmˇ\n");
        tab(&mut cx);
        cx.assert_editor_state("impl Foo {\n    «Fooˇ»;\n}\nˇ;\n");
    }

    #[gpui::test]
    async fn test_tab_without_a_template(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        for (before, after) in [
            ("ˇ", "    ˇ"),
            ("unknownˇ", "unknown ˇ"),
            ("x.letˇ", "x.let   ˇ"),
            ("loˇop", "lo  ˇop"),
            ("«loopˇ»", "    «loopˇ»"),
            ("// loopˇ", "// loop ˇ"),
            ("let a = \"loopˇ\";", "let a = \"loop   ˇ\";"),
        ] {
            cx.set_state(before);
            tab(&mut cx);
            cx.assert_editor_state(after);
        }

        cx.set_state("loopˇ");
        cx.update_editor(|editor, _, _| editor.set_read_only(true));
        tab(&mut cx);
        cx.assert_editor_state("loopˇ");
        cx.update_editor(|editor, _, _| editor.set_read_only(false));

        cx.update(|_, cx| {
            let store = LiveTemplateStore::try_global(cx).unwrap();
            store.update(cx, |store, cx| {
                store.set_expansion_key(ExpansionKey::None, cx)
            })
        })
        .await
        .unwrap();
        tab(&mut cx);
        cx.assert_editor_state("loop    ˇ");
    }

    #[gpui::test]
    async fn test_templates_for_comments(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        for (before, after) in [
            ("todoˇ", "// TODO: ˇ"),
            ("// todoˇ", "// TODO: ˇ"),
            ("/* todoˇ */", "/* TODO: ˇ */"),
            ("/* a */ todoˇ", "/* a */ // TODO: ˇ"),
        ] {
            cx.set_state(before);
            tab(&mut cx);
            cx.assert_editor_state(after);
        }
    }

    #[gpui::test]
    async fn test_several_templates_with_one_abbreviation(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        save_template(rust_template("one", "xy", "one($END$)"), &mut cx).await;
        save_template(rust_template("two", "xy", "two($END$)"), &mut cx).await;
        cx.set_state("xyˇ");
        tab(&mut cx);
        cx.assert_editor_state("xyˇ");
        assert_eq!(
            menu_labels(&mut cx),
            Some(vec![
                "xy one description".into(),
                "xy two description".into()
            ])
        );
        cx.update_editor(|editor, window, cx| {
            editor.context_menu_next(&Default::default(), window, cx);
            editor
                .confirm_completion(&ConfirmCompletion::default(), window, cx)
                .unwrap()
                .detach();
        });
        cx.assert_editor_state("two(ˇ)");
        assert_eq!(menu_labels(&mut cx), None);
    }

    #[gpui::test]
    async fn test_insert_live_template(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        let open = |cx: &mut EditorTestContext| {
            cx.update_editor(|editor, window, cx| {
                editor.insert_live_template(&InsertLiveTemplate, window, cx)
            });
            cx.run_until_parked();
        };
        let confirm = |cx: &mut EditorTestContext| {
            cx.update_editor(|editor, window, cx| {
                editor
                    .confirm_completion(&ConfirmCompletion::default(), window, cx)
                    .unwrap()
                    .detach();
            });
        };

        cx.set_state("fn a() {\n    ˇ\n}\n");
        open(&mut cx);
        assert!(menu_labels(&mut cx).unwrap().len() > 20);
        cx.simulate_input("whi");
        cx.run_until_parked();
        assert_eq!(
            menu_labels(&mut cx),
            Some(vec!["whilel while let".to_string()])
        );
        cx.update_editor(|editor, window, cx| {
            for _ in 0..3 {
                editor.backspace(&Backspace, window, cx);
            }
        });
        cx.run_until_parked();
        assert!(menu_labels(&mut cx).unwrap().len() > 20);
        cx.simulate_input("lo");
        cx.run_until_parked();
        confirm(&mut cx);
        cx.assert_editor_state("fn a() {\n    loop {\n        ˇ\n    }\n}\n");

        // The text before the caret filters the list, unless it matches nothing.
        cx.set_state("letmˇ");
        open(&mut cx);
        assert_eq!(
            menu_labels(&mut cx),
            Some(vec!["letm let mut binding".to_string()])
        );
        cx.simulate_input(" ");
        cx.run_until_parked();
        assert_eq!(menu_labels(&mut cx), None);
        cx.set_state("qqqˇ");
        open(&mut cx);
        assert!(menu_labels(&mut cx).unwrap().len() > 20);

        // A selection is replaced.
        cx.set_state("a(«b\nˇ»);");
        open(&mut cx);
        cx.update_editor(|editor, window, cx| {
            editor.context_menu_last(&Default::default(), window, cx)
        });
        confirm(&mut cx);
        assert!(!cx.buffer_text().contains('b'), "{}", cx.buffer_text());

        cx.set_state("// ˇ");
        open(&mut cx);
        assert_eq!(menu_labels(&mut cx).map(|labels| labels.len()), Some(4));
    }

    #[gpui::test]
    async fn test_functions(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        cx.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("a}$b\\".into()));
        });
        for (function, expected) in [
            ("className()", "Foo"),
            ("methodName()", "run"),
            ("fileName()", "file"),
            ("clipboard()", "a}$b\\"),
            ("lineCommentStart()", "//"),
            ("groovyScript(\"x\")", "default"),
        ] {
            save_template(
                LiveTemplate {
                    variables: vec![TemplateVariable {
                        name: "V".into(),
                        expression: function.into(),
                        default_value: "\"default\"".into(),
                        skip_if_defined: true,
                        ..TemplateVariable::default()
                    }],
                    ..rust_template("value", "vv", "$V$$END$")
                },
                &mut cx,
            )
            .await;
            cx.set_state(
                "struct Bar;\nimpl<T> Trait for Foo<T> {\n    fn run() {\n        vvˇ\n    }\n}\n",
            );
            tab(&mut cx);
            cx.assert_editor_state(&format!(
                "struct Bar;\nimpl<T> Trait for Foo<T> {{\n    fn run() {{\n        {expected}ˇ\n    }}\n}}\n",
            ));
        }
    }

    #[gpui::test]
    async fn test_bundled_languages(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        save_template(
            LiveTemplate {
                contexts: vec!["any".into()],
                variables: ["className", "methodName"]
                    .into_iter()
                    .map(|function| TemplateVariable {
                        name: function.into(),
                        expression: format!("{function}()"),
                        default_value: "none".into(),
                        skip_if_defined: true,
                        ..TemplateVariable::default()
                    })
                    .collect(),
                ..rust_template("names", "nm", "$className$ $methodName$")
            },
            &mut cx,
        )
        .await;

        let typescript = tree_sitter_typescript::LANGUAGE_TYPESCRIPT;
        for (name, grammar, before, after) in [
            (
                "typescript",
                typescript,
                "class A extends B {\n\trun(): void {\n\t\tnmˇ\n\t}\n}",
                "class A extends B {\n\trun(): void {\n\t\tA runˇ\n\t}\n}",
            ),
            (
                "typescript",
                typescript,
                "let a = `x ${logˇ}`;",
                "let a = `x ${console.log(ˇ);}`;",
            ),
            (
                "typescript",
                typescript,
                "let a = `x logˇ`;",
                "let a = `x log  ˇ`;",
            ),
            (
                "go",
                tree_sitter_go::LANGUAGE,
                "func (s *S) Run() {\n\tnmˇ\n}",
                "func (s *S) Run() {\n\tnone Runˇ\n}",
            ),
            (
                "c",
                tree_sitter_c::LANGUAGE,
                "static char *run(int a) {\n\tnmˇ;\n}",
                "static char *run(int a) {\n\tnone runˇ;\n}",
            ),
            ("bash", tree_sitter_bash::LANGUAGE, "todoˇ", "# TODO: ˇ"),
            ("yaml", tree_sitter_yaml::LANGUAGE, "todoˇ", "# TODO: ˇ"),
        ] {
            let language = languages::language(name, grammar.into());
            cx.update_buffer(|buffer, cx| buffer.set_language(Some(language), cx));
            cx.set_state(before);
            cx.run_until_parked();
            tab(&mut cx);
            cx.assert_editor_state(after);
        }
    }

    #[gpui::test]
    async fn test_completing_fields_open_the_menu(cx: &mut TestAppContext) {
        let mut cx = template_test_context(cx).await;
        save_template(
            LiveTemplate {
                variables: vec![TemplateVariable {
                    name: "KIND".into(),
                    expression: "enum(\"a\", \"b\")".into(),
                    ..TemplateVariable::default()
                }],
                ..rust_template("kind", "kd", "$KIND$;")
            },
            &mut cx,
        )
        .await;
        cx.set_state("kdˇ");
        tab(&mut cx);
        cx.assert_editor_state("«aˇ»;");
        assert_eq!(menu_labels(&mut cx), Some(vec!["a".into(), "b".into()]));
    }

    async fn completion_test_context(
        items: &'static [(&'static str, CompletionItemKind)],
        cx: &mut TestAppContext,
    ) -> EditorLspTestContext {
        init_test(cx, |settings| {
            settings.defaults.completions = Some(settings::CompletionSettingsContent {
                words: Some(WordsCompletionMode::Disabled),
                ..Default::default()
            });
        });
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| ::live_templates::init(fs, cx));
        let cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                completion_provider: Some(lsp::CompletionOptions::default()),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        cx.set_request_handler::<lsp::request::Completion, _, _>(move |_, _, _| async move {
            Ok(Some(lsp::CompletionResponse::Array(
                items
                    .iter()
                    .map(|(label, kind)| lsp::CompletionItem {
                        label: label.to_string(),
                        kind: Some(*kind),
                        ..lsp::CompletionItem::default()
                    })
                    .collect(),
            )))
        });
        cx
    }

    fn type_text(text: &str, cx: &mut EditorLspTestContext) -> Option<Vec<String>> {
        cx.simulate_input(text);
        cx.run_until_parked();
        menu_labels(cx)
    }

    #[gpui::test]
    async fn test_templates_in_the_completion_list(cx: &mut TestAppContext) {
        let mut cx = completion_test_context(
            &[
                ("fnord", CompletionItemKind::VARIABLE),
                ("fn", CompletionItemKind::FUNCTION),
                ("fnr", CompletionItemKind::SNIPPET),
            ],
            cx,
        )
        .await;

        // Below the server's items until the whole abbreviation is typed.
        cx.set_state("ˇ");
        let labels = type_text("f", &mut cx).unwrap();
        let first_template = labels.iter().position(|label| label.contains(' ')).unwrap();
        assert_eq!(first_template, 2, "{labels:?}");
        assert_eq!(
            labels
                .iter()
                .filter(|label| label.starts_with("fnr"))
                .collect::<Vec<_>>(),
            ["fnr Function with return type"]
        );

        let labels = type_text("n", &mut cx).unwrap();
        assert_eq!(labels[..2], ["fn Function".to_string(), "fn".to_string()]);
        cx.update_editor(|editor, window, cx| {
            editor
                .confirm_completion_replace(&ConfirmCompletionReplace, window, cx)
                .unwrap()
                .detach();
        });
        cx.assert_editor_state("fn ˇ() {\n    \n}");

        // Not where words are meant as such, unless completions are requested.
        cx.set_state("// ˇ");
        let labels = type_text("todo", &mut cx);
        assert_eq!(labels, None);
        cx.update_editor(|editor, window, cx| {
            editor.show_completions(&ShowCompletions, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            menu_labels(&mut cx),
            Some(vec!["todo TODO comment".to_string()])
        );

        cx.update(|_, cx| {
            let store = LiveTemplateStore::try_global(cx).unwrap();
            store.update(cx, |store, cx| store.set_show_in_completion(false, cx))
        })
        .await
        .unwrap();
        cx.set_state("ˇ");
        let labels = type_text("fn", &mut cx).unwrap();
        assert!(
            labels.iter().all(|label| !label.contains(' ')),
            "{labels:?}"
        );
    }

    #[gpui::test]
    async fn test_templates_and_snippets_with_one_label(cx: &mut TestAppContext) {
        let mut cx = completion_test_context(&[], cx).await;
        cx.update_editor(|editor, _, cx| {
            let snippets = editor.project().unwrap().read(cx).snippets().clone();
            snippets.update(cx, |snippets, _| {
                snippets.add_snippet_for_test(
                    None,
                    "snippets.json".into(),
                    ["loop", "mine"]
                        .into_iter()
                        .map(|prefix| {
                            Arc::new(project::snippet_provider::Snippet {
                                prefix: vec![prefix.to_string()],
                                body: "snippet".to_string(),
                                description: None,
                                name: prefix.to_string(),
                            })
                        })
                        .collect(),
                );
            });
        });

        cx.set_state("ˇ");
        assert_eq!(type_text("loop", &mut cx), Some(vec!["loop".to_string()]));

        save_template(rust_template("mine", "mine", "template"), &mut cx).await;
        cx.set_state("ˇ");
        assert_eq!(
            type_text("mine", &mut cx),
            Some(vec!["mine mine description".to_string()])
        );
    }
}
