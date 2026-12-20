use editor::Editor;
use gpui::{App, Subscription};
use language::language_settings::LanguageSettings;
use ui::{Tooltip, prelude::*};
use workspace::{HideStatusItem, StatusItemView, item::ItemHandle};

#[derive(Default)]
pub struct IndentationIndicator {
    label: Option<SharedString>,
    _observe_active_editor: Option<Subscription>,
}

impl IndentationIndicator {
    fn update(&mut self, editor: gpui::Entity<Editor>, _: &mut Window, cx: &mut Context<Self>) {
        self.label = editor.read(cx).active_buffer(cx).map(|buffer| {
            let settings = LanguageSettings::for_buffer(buffer.read(cx), cx);
            if settings.hard_tabs {
                SharedString::from(format!("Tab ({})", settings.tab_size))
            } else {
                SharedString::from(format!("{} spaces", settings.tab_size))
            }
        });
        cx.notify();
    }
}

impl Render for IndentationIndicator {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().when_some(self.label.clone(), |element, label| {
            element.child(
                Button::new("indentation-indicator", label)
                    .label_size(LabelSize::Small)
                    .color(Color::Muted)
                    .tab_index(0isize)
                    .tooltip(Tooltip::text("Indentation")),
            )
        })
    }
}

impl StatusItemView for IndentationIndicator {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = active_pane_item.and_then(|item| item.downcast::<Editor>()) {
            self._observe_active_editor = Some(cx.observe_in(&editor, window, Self::update));
            self.update(editor, window, cx);
        } else {
            self.label = None;
            self._observe_active_editor = None;
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

#[derive(Default)]
pub struct ReadOnlyIndicator {
    read_only: bool,
    _observe_active_editor: Option<Subscription>,
}

impl ReadOnlyIndicator {
    fn update(&mut self, editor: gpui::Entity<Editor>, _: &mut Window, cx: &mut Context<Self>) {
        self.read_only = editor
            .read(cx)
            .active_buffer(cx)
            .is_some_and(|buffer| buffer.read(cx).read_only());
        cx.notify();
    }
}

impl Render for ReadOnlyIndicator {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().when(self.read_only, |element| {
            element.child(
                div()
                    .id("read-only-indicator")
                    .px_1p5()
                    .child(
                        Icon::new(IconName::Lock)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .tooltip(Tooltip::text("File is read-only")),
            )
        })
    }
}

impl StatusItemView for ReadOnlyIndicator {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = active_pane_item.and_then(|item| item.downcast::<Editor>()) {
            self._observe_active_editor = Some(cx.observe_in(&editor, window, Self::update));
            self.update(editor, window, cx);
        } else {
            self.read_only = false;
            self._observe_active_editor = None;
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}
