//! The statements that were run before, to filter and to use again.

use crate::{
    confirm,
    console::Console,
    store::{DatabaseStore, SourceKey},
};
use chrono::{DateTime, Local};
use database::history::HistoryEntry;
use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollStrategy,
    Subscription, UniformListScrollHandle, WeakEntity, uniform_list,
};
use ui::FloatingSurface as _;
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::ModalView;

pub(crate) struct HistoryPicker {
    store: Entity<DatabaseStore>,
    source: SourceKey,
    console: WeakEntity<Console>,
    query: Entity<Editor>,
    entries: Vec<HistoryEntry>,
    /// The entries that match.
    shown: Vec<usize>,
    selected: usize,
    error: Option<String>,
    is_loaded: bool,
    scroll_handle: UniformListScrollHandle,
    _subscription: Subscription,
}

impl HistoryPicker {
    pub fn new(
        store: Entity<DatabaseStore>,
        source: SourceKey,
        console: WeakEntity<Console>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Type to filter", window, cx);
            editor
        });
        let subscription = cx.subscribe(&query, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.filter(cx);
            }
        });
        let reading = store.update(cx, |store, cx| store.read_history(&source, cx));
        cx.spawn(async move |this, cx| {
            let entries = reading.await;
            this.update(cx, |this, cx| {
                this.is_loaded = true;
                match entries {
                    Ok(entries) => this.entries = entries,
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                this.filter(cx);
            })
            .ok();
        })
        .detach();
        Self {
            store,
            source,
            console,
            query,
            entries: Vec::new(),
            shown: Vec::new(),
            selected: 0,
            error: None,
            is_loaded: false,
            scroll_handle: UniformListScrollHandle::new(),
            _subscription: subscription,
        }
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).text(cx).to_lowercase();
        self.shown = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.text.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect();
        self.selected = 0;
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.shown.len() {
            self.selected = index;
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self
            .shown
            .get(self.selected)
            .and_then(|index| self.entries.get(*index));
        let Some(text) = entry.map(|entry| entry.text.clone()) else {
            return;
        };
        cx.emit(DismissEvent);
        let console = self.console.clone();
        // Closing the window gives the focus back first.
        window.defer(cx, move |window, cx| {
            console
                .update(cx, |console, cx| {
                    console.insert_statement(&text, window, cx)
                })
                .log_err();
        });
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let source = self.source.clone();
        cx.spawn_in(window, async move |this, cx| {
            let is_confirmed = confirm(
                "Clear the history of this data source?",
                "The statements that were run before are forgotten. Nothing changes in the database.",
                "Clear",
                cx,
            )
            .await;
            if !is_confirmed {
                return;
            }
            let result = store
                .update(cx, |store, cx| store.clear_history(&source, cx))
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.entries.clear(),
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                this.filter(cx);
            })
            .ok();
        })
        .detach();
    }

    fn render_entries(
        &mut self,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        range
            .filter_map(|index| {
                let entry = self.entries.get(*self.shown.get(index)?)?;
                let time = DateTime::from_timestamp_millis(entry.time)
                    .map(|time| {
                        time.with_timezone(&Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default();
                let text: String = entry
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(200)
                    .collect();
                Some(
                    ListItem::new(("database-history", index))
                        .inset(true)
                        .spacing(ListItemSpacing::Dense)
                        .toggle_state(index == self.selected)
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_2()
                                .child(
                                    Label::new(time)
                                        .size(LabelSize::Small)
                                        .single_line()
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(text)
                                        .size(LabelSize::Small)
                                        .single_line()
                                        .buffer_font(cx)
                                        .truncate(),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select(index, cx);
                            this.confirm(&menu::Confirm, window, cx);
                        }))
                        .into_any_element(),
                )
            })
            .collect()
    }

    #[cfg(test)]
    pub fn shown_for_test(&self) -> Vec<&str> {
        self.shown
            .iter()
            .map(|index| self.entries[*index].text.as_str())
            .collect()
    }
}

impl EventEmitter<DismissEvent> for HistoryPicker {}
impl ModalView for HistoryPicker {}

impl Focusable for HistoryPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query.focus_handle(cx)
    }
}

impl Render for HistoryPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = match &self.error {
            Some(error) => Some((error.clone(), Color::Error)),
            None if self.is_loaded && self.shown.is_empty() => {
                Some(("No statements".to_owned(), Color::Muted))
            }
            None => None,
        };
        v_flex()
            .popup_surface(cx)
            .w(px(720.))
            .h(px(420.))
            .key_context("DatabaseHistory")
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(this.selected + 1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.select(this.selected.saturating_sub(1), cx)
            }))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(div().flex_1().child(self.query.clone()))
                    .child(
                        Button::new("database-clear-history", "Clear…")
                            .label_size(LabelSize::Small)
                            .disabled(self.entries.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx))),
                    ),
            )
            .children(message.map(|(text, color)| div().p_2().child(Label::new(text).color(color))))
            .child(
                uniform_list(
                    "database-history-entries",
                    self.shown.len(),
                    cx.processor(Self::render_entries),
                )
                .track_scroll(&self.scroll_handle)
                .flex_1(),
            )
    }
}
