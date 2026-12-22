use std::{ops::Range, rc::Rc};

use gpui::{
    HighlightStyle, IntoElement, ParentElement, Rems, Role, Styled, StyledText, Toggled, rems,
};
use theme::Appearance;
use ui::prelude::*;

/// Converts a metric of the OpenIDEA settings dialog to rems. That design draws 13px text,
/// which is what `LabelSize::Default` renders at the default 15px UI font size.
pub fn settings_px(pixels: f32) -> Rems {
    rems(pixels / 15.)
}

/// Byte ranges of `text` covered by any whitespace-separated term of `query`.
pub fn match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    // ASCII lowercasing keeps every byte offset valid for the original text.
    let haystack = text.to_ascii_lowercase();
    let mut ranges = query
        .split_whitespace()
        .flat_map(|term| {
            let term = term.to_ascii_lowercase();
            haystack
                .match_indices(&term)
                .map(|(start, matched)| start..start + matched.len())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

pub fn highlighted_text(text: impl Into<SharedString>, query: &str, cx: &App) -> StyledText {
    let text = text.into();
    let style = HighlightStyle {
        background_color: Some(cx.theme().status().warning.opacity(0.28)),
        ..Default::default()
    };
    let highlights = match_ranges(&text, query)
        .into_iter()
        .map(|range| (range, style))
        .collect::<Vec<_>>();
    StyledText::new(text).with_highlights(highlights)
}

/// A titled separator: "Title ─────────".
#[derive(IntoElement)]
pub struct SettingsSectionHeader {
    icon: Option<IconName>,
    label: SharedString,
    no_padding: bool,
    query: SharedString,
}

impl SettingsSectionHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            no_padding: false,
            query: SharedString::default(),
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn no_padding(mut self, no_padding: bool) -> Self {
        self.no_padding = no_padding;
        self
    }

    pub fn query(mut self, query: impl Into<SharedString>) -> Self {
        self.query = query.into();
        self
    }
}

impl RenderOnce for SettingsSectionHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let label = self.label.clone();
        let title = highlighted_text(self.label.clone(), &self.query, cx);

        h_flex()
            .id(label.clone())
            .role(Role::Heading)
            .aria_level(2)
            .aria_label(label)
            .w_full()
            .h(settings_px(22.))
            .mb(settings_px(6.))
            .gap(settings_px(8.))
            .when(!self.no_padding, |this| this.px(settings_px(16.)))
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).color(Color::Muted))
            })
            .child(div().flex_none().text_ui(cx).child(title))
            .child(div().flex_1().h_px().bg(cx.theme().colors().border_variant))
    }
}

/// A 16px checkbox, filled with the accent colour when checked.
#[derive(IntoElement)]
pub struct SettingsCheckbox {
    id: ElementId,
    checked: bool,
    disabled: bool,
    aria_label: Option<SharedString>,
    aria_description: Option<SharedString>,
    on_change: Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>,
}

impl SettingsCheckbox {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            disabled: false,
            aria_label: None,
            aria_description: None,
            on_change: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.aria_description = Some(description.into());
        self
    }

    pub fn on_change(mut self, on_change: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(on_change));
        self
    }
}

impl RenderOnce for SettingsCheckbox {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let checked = self.checked;
        // Themes have no "on accent" colour, so take whichever of these two is near white.
        let check_color = match cx.theme().appearance() {
            Appearance::Light => colors.editor_background,
            Appearance::Dark => colors.text,
        };
        let (background, border) = match (self.disabled, checked) {
            (true, _) => (colors.element_disabled, colors.border_variant),
            (false, true) => (colors.border_focused, colors.border_focused),
            (false, false) => (colors.element_background, colors.border),
        };
        let focus_border = if checked {
            colors.text
        } else {
            colors.border_focused
        };
        let on_change = self.on_change.filter(|_| !self.disabled);

        div()
            .id(self.id)
            .role(Role::CheckBox)
            .when_some(self.aria_label, |this, label| this.aria_label(label))
            .when_some(self.aria_description, |this, description| {
                this.aria_description(description)
            })
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(settings_px(16.))
            .rounded(px(3.))
            .border_1()
            .border_color(border)
            .bg(background)
            .when(checked, |this| {
                this.child(Icon::new(IconName::Check).size(IconSize::XSmall).color(
                    if self.disabled {
                        Color::Disabled
                    } else {
                        Color::Custom(check_color)
                    },
                ))
            })
            .when_some(on_change, |this, on_change| {
                this.tab_index(0_isize)
                    .focus_visible(|style| style.border_color(focus_border))
                    .cursor_pointer()
                    .on_click(move |_, window, cx| on_change(!checked, window, cx))
            })
    }
}
