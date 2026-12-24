//! Completes the names of tables and columns that the tree has read.

use crate::{
    connection::Connection,
    store::{DatabaseStore, SourceKey},
};
use anyhow::Result;
use database::completion::{CandidateKind, complete};
use editor::{CompletionContext, CompletionProvider, Editor};
use gpui::{AppContext as _, Context, Entity, Task, WeakEntity, Window};
use language::{Buffer, CodeLabel, ToOffset as _};
use project::{Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource};
use ui::IconName;

/// Longer scripts are not completed: the whole text is read at every key.
const MAX_BYTES: usize = 1 << 20;

pub(crate) struct SqlCompletions {
    pub store: WeakEntity<DatabaseStore>,
    pub source: SourceKey,
    pub connection: WeakEntity<Connection>,
}

impl CompletionProvider for SqlCompletions {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: text::Anchor,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Vec<CompletionResponse>>> {
        let snapshot = buffer.read(cx).text_snapshot();
        let (Some(store), Some(connection)) = (self.store.upgrade(), self.connection.upgrade())
        else {
            return Task::ready(Ok(Vec::new()));
        };
        let store = store.read(cx);
        let Some(driver) = store
            .driver(&self.source)
            .filter(|_| snapshot.len() <= MAX_BYTES)
        else {
            return Task::ready(Ok(Vec::new()));
        };
        let names = store.known_names(&self.source, connection.read(cx).schema());
        cx.background_spawn(async move {
            let offset = buffer_position.to_offset(&snapshot);
            let text = snapshot.text();
            let found = complete(&text, offset, driver, &names);
            let range = snapshot.anchor_before(found.replace.start)
                ..snapshot.anchor_after(found.replace.end);
            let completions = found
                .candidates
                .into_iter()
                .map(|candidate| {
                    let label = if candidate.detail.is_empty() {
                        candidate.label.clone()
                    } else {
                        format!("{} {}", candidate.label, candidate.detail)
                    };
                    let icon = match candidate.kind {
                        CandidateKind::Column => Some(IconName::Dash),
                        CandidateKind::Alias | CandidateKind::Table => Some(IconName::Table),
                        CandidateKind::Schema => Some(IconName::Folder),
                        CandidateKind::Keyword => None,
                    };
                    Completion {
                        replace_range: range.clone(),
                        new_text: candidate.insert,
                        label: CodeLabel::plain(label, Some(&candidate.label)),
                        documentation: None,
                        source: CompletionSource::Custom,
                        icon_path: icon.map(|icon| icon.path().into()),
                        icon_color: None,
                        match_start: Some(range.start),
                        snippet_deduplication_key: None,
                        insert_text_mode: None,
                        confirm: None,
                        group: None,
                    }
                })
                .collect();
            Ok(vec![CompletionResponse {
                completions,
                display_options: CompletionDisplayOptions::default(),
                is_incomplete: true,
            }])
        })
    }

    fn is_completion_trigger(
        &self,
        _: &Entity<Buffer>,
        _: language::Anchor,
        text: &str,
        trigger_in_words: bool,
        _: &mut Context<Editor>,
    ) -> bool {
        text == "."
            || (trigger_in_words
                && text
                    .chars()
                    .all(|character| character.is_alphanumeric() || character == '_'))
    }

    fn show_snippets(&self) -> bool {
        false
    }
}
