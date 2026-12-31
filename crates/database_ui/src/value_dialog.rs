//! The whole value of a cell, which may have many lines.

use crate::{
    dialogs::frame,
    grid::{Cell, Grid},
};
use editor::Editor;
use gpui::{App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, WeakEntity};
use language::language_settings::SoftWrap;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::ModalView;

/// Longer values are cut here, and can only be copied.
const MAX_SHOWN_BYTES: usize = 1 << 20;

pub(crate) struct ValueDialog {
    title: String,
    editor: Entity<Editor>,
    /// The grid that takes the changed value; `None` when it cannot be changed.
    grid: Option<WeakEntity<Grid>>,
    cell: Cell,
    is_cut: bool,
}

impl ValueDialog {
    pub fn new(
        title: String,
        text: String,
        grid: Option<WeakEntity<Grid>>,
        cell: Cell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_cut = text.len() > MAX_SHOWN_BYTES;
        let shown = if is_cut {
            text.get(..text.floor_char_boundary(MAX_SHOWN_BYTES))
                .unwrap_or_default()
                .to_owned()
        } else {
            text
        };
        let grid = grid.filter(|_| !is_cut);
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_show_edit_predictions(Some(false), window, cx);
            editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
            editor.set_text(shown, window, cx);
            editor.set_read_only(grid.is_none());
            editor
        });
        Self {
            title,
            editor,
            grid,
            cell,
            is_cut,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx);
        if let Some(grid) = &self.grid {
            grid.update(cx, |grid, cx| grid.set_value(self.cell, Some(text), cx))
                .log_err();
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for ValueDialog {}
impl ModalView for ValueDialog {}

impl Focusable for ValueDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for ValueDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_edit = self.grid.is_some();
        frame(self.title.clone(), cx)
            .key_context("DatabaseDialog")
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                div()
                    .h(px(320.))
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .rounded_md()
                    .overflow_hidden()
                    .child(self.editor.clone()),
            )
            .when(self.is_cut, |this| {
                this.child(
                    Label::new(
                        "Only the start of the value is shown. Copy the cell for all of it.",
                    )
                    .size(LabelSize::Small)
                    .color(Color::Warning),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::DialogButton::new("cancel", if can_edit { "Cancel" } else { "Close" })
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .when(can_edit, |this| {
                        this.child(
                            ui::DialogButton::new("save", "Set Value")
                                .primary()
                                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                        )
                    }),
            )
    }
}
