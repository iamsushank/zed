use gpui::{DismissEvent, KeyDownEvent, ScrollHandle};
use ui::{ListItem, ListSubHeader, prelude::*};
use workspace::ModalView;

use super::*;

pub(super) struct ChooserEntry {
    pub(super) label: SharedString,
    pub(super) description: Option<SharedString>,
    pub(super) key: Option<char>,
}

/// A titled list to choose one entry from.
pub(super) struct TemplateChooser {
    title: &'static str,
    /// Shown when there are no entries.
    empty_message: &'static str,
    pub(super) entries: Vec<ChooserEntry>,
    /// The number of entries before a header, and its text.
    header: Option<(usize, &'static str)>,
    selected_index: usize,
    choose: Box<dyn Fn(usize, &mut Window, &mut App)>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

impl TemplateChooser {
    pub(super) fn new(
        title: &'static str,
        empty_message: &'static str,
        entries: Vec<ChooserEntry>,
        header: Option<(usize, &'static str)>,
        choose: impl Fn(usize, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title,
            empty_message,
            entries,
            header,
            selected_index: 0,
            choose: Box::new(choose),
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(super) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose(self.selected_index, window, cx);
    }

    pub(super) fn select_next(
        &mut self,
        _: &menu::SelectNext,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = self.selected_index + 1;
        self.select(if next < self.entries.len() { next } else { 0 }, cx);
    }

    pub(super) fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self
            .selected_index
            .checked_sub(1)
            .unwrap_or_else(|| self.entries.len().saturating_sub(1));
        self.select(previous, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_index = index;
        let has_header = self.header.is_some_and(|(position, _)| index >= position);
        self.scroll_handle
            .scroll_to_item(index + usize::from(has_header));
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let mut characters = event.keystroke.key.chars();
        let (Some(key), None) = (characters.next(), characters.next()) else {
            return;
        };
        let key = key.to_ascii_uppercase();
        if let Some(index) = self.entries.iter().position(|entry| entry.key == Some(key)) {
            cx.stop_propagation();
            self.choose(index, window, cx);
        }
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        if index < self.entries.len() {
            (self.choose)(index, window, cx);
        }
    }

    fn render_entry(
        &self,
        index: usize,
        entry: &ChooserEntry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_selected = index == self.selected_index;
        ListItem::new(index)
            .inset(true)
            .toggle_state(is_selected)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div().w(px(14.)).flex_none().child(
                            Label::new(entry.key.map(String::from).unwrap_or_default())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .child(
                        Label::new(entry.label.clone())
                            .flex_none()
                            .color(if is_selected {
                                Color::Accent
                            } else {
                                Color::Default
                            }),
                    )
                    .when_some(entry.description.clone(), |this, description| {
                        this.child(
                            h_flex().flex_1().min_w_0().justify_end().child(
                                Label::new(description)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.choose(index, window, cx);
            }))
    }
}

impl EventEmitter<DismissEvent> for TemplateChooser {}
impl ModalView for TemplateChooser {}

impl Focusable for TemplateChooser {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TemplateChooser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border_variant;
        let mut rows = Vec::with_capacity(self.entries.len() + 1);
        for (index, entry) in self.entries.iter().enumerate() {
            if let Some((position, header)) = self.header
                && index == position
            {
                rows.push(ListSubHeader::new(header).inset(true).into_any_element());
            }
            rows.push(self.render_entry(index, entry, cx).into_any_element());
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .px_3()
                    .py_1()
                    .child(Label::new(self.empty_message).color(Color::Muted))
                    .into_any_element(),
            );
        }

        v_flex()
            .key_context("TemplateChooser")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_key_down(cx.listener(Self::on_key_down))
            .elevation_2(cx)
            .w(rems(26.))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(30.))
                    .px_3()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        Label::new(self.title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(
                v_flex()
                    .id("template-chooser-entries")
                    .max_h(rems(24.))
                    .py_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows),
            )
    }
}
