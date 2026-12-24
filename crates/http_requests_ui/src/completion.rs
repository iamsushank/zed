//! Completes the names and values of headers, and the names of variables.

use crate::{RequestFile, references};
use anyhow::Result;
use editor::{CompletionContext, CompletionProvider, Editor};
use gpui::{App, Context, Entity, Task, WeakEntity, Window};
use language::{Buffer, CodeLabel, ToOffset as _};
use project::{Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource};
use std::{cell::RefCell, ops::Range, rc::Rc};

/// How far above the caret the request line is looked for.
const MAX_BYTES_ABOVE: usize = 64 << 10;

pub struct RequestCompletions {
    pub inner: Option<Rc<dyn CompletionProvider>>,
    pub file: WeakEntity<RequestFile>,
}

struct Proposals {
    prefix_length: usize,
    /// The label, and the text to insert.
    items: Vec<(String, String)>,
}

impl RequestCompletions {
    fn proposals(&self, buffer: &Buffer, offset: usize, cx: &App) -> Option<Proposals> {
        let snapshot = buffer.text_snapshot();
        let start = snapshot.clip_offset(offset.saturating_sub(MAX_BYTES_ABOVE), text::Bias::Right);
        let before: String = snapshot.text_for_range(start..offset).collect();
        let line = before.rsplit('\n').next().unwrap_or_default();
        if let Some(open) = line.rfind("{{")
            && let Some(prefix) = line.get(open + 2..)
            && !prefix.contains('}')
        {
            let prefix = prefix.trim_start();
            let names = self.file.upgrade()?.read(cx).variable_names();
            let rest: String = snapshot
                .chars_at(offset)
                .take_while(|character| !matches!(character, '\n' | '{'))
                .collect();
            let is_closed = rest.contains("}}");
            return Some(Proposals {
                prefix_length: prefix.len(),
                items: names
                    .into_iter()
                    .map(|name| {
                        let text = if is_closed {
                            name.clone()
                        } else {
                            format!("{name}}}}}")
                        };
                        (name, text)
                    })
                    .collect(),
            });
        }
        let found = references::header_completion(&before)?;
        let has_colon = snapshot
            .chars_at(offset)
            .take_while(|character| *character != '\n')
            .any(|character| character == ':');
        // The space after `Accept:`, when it was not typed.
        let space = if !found.is_name && line.ends_with(':') {
            " "
        } else {
            ""
        };
        Some(Proposals {
            prefix_length: found.prefix_length,
            items: found
                .items
                .iter()
                .map(|item| {
                    let text = if found.is_name && !has_colon {
                        format!("{item}: ")
                    } else {
                        format!("{space}{item}")
                    };
                    (item.to_string(), text)
                })
                .collect(),
        })
    }
}

impl CompletionProvider for RequestCompletions {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: text::Anchor,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Vec<CompletionResponse>>> {
        let snapshot = buffer.read(cx).text_snapshot();
        let offset = buffer_position.to_offset(&snapshot);
        let Some(proposals) = self.proposals(buffer.read(cx), offset, cx) else {
            return match &self.inner {
                Some(inner) => inner.completions(buffer, buffer_position, trigger, window, cx),
                None => Task::ready(Ok(Vec::new())),
            };
        };
        let start = snapshot.anchor_before(offset.saturating_sub(proposals.prefix_length));
        let completions = proposals
            .items
            .into_iter()
            .map(|(label, new_text)| Completion {
                replace_range: start..buffer_position,
                new_text,
                label: CodeLabel::plain(label, None),
                documentation: None,
                source: CompletionSource::Custom,
                icon_path: None,
                icon_color: None,
                match_start: Some(start),
                snippet_deduplication_key: None,
                insert_text_mode: None,
                confirm: None,
                group: None,
            })
            .collect();
        Task::ready(Ok(vec![CompletionResponse {
            completions,
            display_options: CompletionDisplayOptions::default(),
            is_incomplete: false,
        }]))
    }

    fn resolve_completions(
        &self,
        buffer: Entity<Buffer>,
        completion_indices: Vec<usize>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        cx: &mut Context<Editor>,
    ) -> Task<Result<bool>> {
        match &self.inner {
            Some(inner) => inner.resolve_completions(buffer, completion_indices, completions, cx),
            None => Task::ready(Ok(false)),
        }
    }

    fn apply_additional_edits_for_completion(
        &self,
        buffer: Entity<Buffer>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        completion_index: usize,
        push_to_history: bool,
        all_commit_ranges: Vec<Range<language::Anchor>>,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Option<language::Transaction>>> {
        match &self.inner {
            Some(inner) => inner.apply_additional_edits_for_completion(
                buffer,
                completions,
                completion_index,
                push_to_history,
                all_commit_ranges,
                cx,
            ),
            None => Task::ready(Ok(None)),
        }
    }

    fn is_completion_trigger(
        &self,
        buffer: &Entity<Buffer>,
        position: language::Anchor,
        text: &str,
        trigger_in_words: bool,
        cx: &mut Context<Editor>,
    ) -> bool {
        let offset = position.to_offset(&buffer.read(cx).text_snapshot());
        if matches!(text, "{" | ":" | " " | "/" | "-" | "$")
            && self.proposals(buffer.read(cx), offset, cx).is_some()
        {
            return true;
        }
        self.inner.as_ref().is_some_and(|inner| {
            inner.is_completion_trigger(buffer, position, text, trigger_in_words, cx)
        })
    }

    fn show_snippets(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.show_snippets())
    }
}
