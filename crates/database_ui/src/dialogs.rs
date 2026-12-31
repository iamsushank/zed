//! What the dialogs share.

use gpui::{App, Entity, Focusable as _};
use ui::FloatingSurface as _;
use ui::prelude::*;
use ui_input::InputField;

pub(crate) fn frame(title: impl Into<SharedString>, cx: &App) -> gpui::Div {
    v_flex()
        .dialog_surface(cx)
        .w(px(560.))
        .px(ui::spec_rems(16.))
        .pb(ui::spec_rems(16.))
        .gap_3()
        .child(ui::dialog_title_bar(title))
}

pub(crate) fn hint(text: impl Into<SharedString>) -> Label {
    Label::new(text.into())
        .size(LabelSize::Small)
        .color(Color::Muted)
}

pub(crate) fn input(
    label: &'static str,
    placeholder: &str,
    text: &str,
    tab_index: isize,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputField> {
    cx.new(|cx| {
        let field = InputField::new(window, cx, placeholder)
            .label(label)
            .min_width(px(0.))
            .tab_index(tab_index);
        field.set_text(text, window, cx);
        field
    })
}

/// Moves the focus to the field after or before the one that has it, around the ends.
pub(crate) fn focus_neighbor(
    fields: &[&Entity<InputField>],
    is_forward: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let current = fields
        .iter()
        .position(|field| field.focus_handle(cx).contains_focused(window, cx));
    let next = if is_forward {
        current
            .and_then(|index| fields.get(index + 1))
            .or_else(|| fields.first())
    } else {
        current
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| fields.get(index))
            .or_else(|| fields.last())
    };
    if let Some(field) = next {
        field.focus_handle(cx).focus(window, cx);
    }
}
