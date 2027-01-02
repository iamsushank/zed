use editor::Editor;
use gpui::{Action as _, Anchor, App, Entity, Subscription, WeakEntity};
use language::{Capability, language_settings::LanguageSettings};
use settings::{Settings as _, SettingsStore};
use ui::{ButtonLike, ContextMenu, IconPosition, PopoverMenu, Tooltip, prelude::*};
use vim_mode_setting::{HelixModeSetting, VimModeSetting};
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
                    .color(Color::Placeholder)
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

/// The lock at the end of the status bar: it makes the file of the editor read-only and back.
#[derive(Default)]
pub struct ReadOnlyIndicator {
    editor: Option<WeakEntity<Editor>>,
}

impl ReadOnlyIndicator {
    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref().and_then(|editor| editor.upgrade()) else {
            return;
        };
        ItemHandle::toggle_read_only(&editor, window, cx);
        cx.notify();
    }
}

impl Render for ReadOnlyIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let capability = self
            .editor
            .as_ref()
            .and_then(|editor| editor.upgrade())
            .and_then(|editor| editor.read(cx).active_buffer(cx))
            .map(|buffer| buffer.read(cx).capability());
        div().when_some(capability, |element, capability| {
            let (icon, tooltip) = match capability {
                Capability::ReadWrite => (IconName::LockOff, "Make File Read-Only"),
                Capability::Read => (IconName::Lock, "Make File Writable"),
                Capability::ReadOnly => (IconName::Lock, "File is read-only"),
            };
            element.px(spec_rems(4.)).child(
                IconButton::new("read-only-indicator", icon)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Placeholder)
                    .tab_index(0isize)
                    .aria_label(tooltip)
                    .tooltip(Tooltip::text(tooltip))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
            )
        })
    }
}

impl StatusItemView for ReadOnlyIndicator {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor = active_pane_item
            .and_then(|item| item.downcast::<Editor>())
            .map(|editor| editor.downgrade());
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

/// "Vim", greyed while Vim mode is off and showing the mode while it is on, with the menu to
/// switch it.
pub struct VimStatus {
    mode_indicator: Entity<vim::ModeIndicator>,
    _subscriptions: [Subscription; 2],
}

impl VimStatus {
    pub fn new(mode_indicator: Entity<vim::ModeIndicator>, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
            cx.observe(&mode_indicator, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        Self {
            mode_indicator,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for VimStatus {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = VimModeSetting::get_global(cx).0 || HelixModeSetting::get_global(cx).0;
        let shows_mode = enabled && self.mode_indicator.read(cx).is_active();
        let tooltip = if enabled {
            "Vim mode"
        } else {
            "Vim (disabled)"
        };
        let trigger =
            ButtonLike::new("vim-status")
                .tab_index(0isize)
                .child(div().px(spec_rems(4.)).map(|this| {
                    if shows_mode {
                        this.child(self.mode_indicator.clone())
                    } else {
                        this.child(Label::new("Vim").color(if enabled {
                            Color::Placeholder
                        } else {
                            Color::Disabled
                        }))
                    }
                }));

        div().child(
            PopoverMenu::new("vim-status-menu")
                .trigger_with_tooltip(trigger, Tooltip::text(tooltip))
                .anchor(Anchor::BottomRight)
                .attach(Anchor::TopRight)
                .menu(move |window, cx| {
                    Some(ContextMenu::build(window, cx, move |menu, _, _| {
                        menu.toggleable_entry(
                            "Enabled",
                            enabled,
                            IconPosition::Start,
                            Some(vim::ToggleVimMode.boxed_clone()),
                            |window, cx| {
                                window.dispatch_action(vim::ToggleVimMode.boxed_clone(), cx)
                            },
                        )
                        .separator()
                        .action(
                            "Action List…",
                            zed_actions::command_palette::Toggle.boxed_clone(),
                        )
                        .action("Settings…", zed_actions::OpenSettings.boxed_clone())
                    }))
                }),
        )
    }
}

impl StatusItemView for VimStatus {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use language::Buffer;

    #[gpui::test]
    fn test_lock_makes_the_file_read_only_and_back(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let buffer = cx.new(|cx| Buffer::local("one\n", cx));
        let (editor, cx) =
            cx.add_window_view(|window, cx| Editor::for_buffer(buffer.clone(), None, window, cx));
        let indicator = cx.new(|_| ReadOnlyIndicator::default());
        indicator.update_in(cx, |indicator, window, cx| {
            indicator.set_active_pane_item(Some(&editor), window, cx);
            indicator.toggle(window, cx);
        });
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.capability(), Capability::Read);
        });
        indicator.update_in(cx, |indicator, window, cx| indicator.toggle(window, cx));
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.capability(), Capability::ReadWrite);
        });
    }
}
