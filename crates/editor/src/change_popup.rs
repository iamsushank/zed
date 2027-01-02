//! The popup of a change mark in the gutter: a small toolbar over the text the
//! block had before.

use std::ops::Range;

use buffer_diff::DiffHunkStatusKind;
use gpui::{
    ClipboardItem, Context, FocusHandle, Focusable, HighlightStyle, MouseButton, StyledText,
    Subscription, WeakEntity, Window,
};
use language::LanguageAwareStyling;
use multi_buffer::{Anchor, MultiBufferDiffHunk, MultiBufferRow, ToPoint as _};
use settings::Settings as _;
use text::{Point, ToPoint as _};
use theme_settings::ThemeSettings;
use ui::{ButtonSize, IconButtonShape, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    Editor, SelectionEffects,
    actions::{GoToHunk, GoToPreviousHunk, Newline, ShowChangeDiff},
    scroll::Autoscroll,
};

const MAXIMUM_HIGHLIGHTED_BYTES: usize = 100_000;
const MAXIMUM_TEXT_HEIGHT: Rems = spec_rems(280.);

pub(crate) struct ChangePopup {
    editor: WeakEntity<Editor>,
    focus_handle: FocusHandle,
    /// The line the popup hangs under.
    pub(crate) line: Anchor,
    pub(crate) deletion_only: bool,
    hunk_row: Anchor,
    kind: DiffHunkStatusKind,
    position: Option<(usize, usize)>,
    original_text: SharedString,
    shown_text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    can_rollback: bool,
    copied: bool,
    pub(crate) max_width: Pixels,
    _subscription: Subscription,
}

impl ChangePopup {
    pub(crate) fn estimated_height(&self, line_height: Pixels, rem_size: Pixels) -> Pixels {
        let toolbar = spec_rems(30.).to_pixels(rem_size);
        if self.original_text.is_empty() {
            return toolbar;
        }
        let lines = self.shown_text.split('\n').count();
        toolbar
            + (line_height * lines as f32 + px(10.)).min(MAXIMUM_TEXT_HEIGHT.to_pixels(rem_size))
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus_handle.contains_focused(window, cx);
        self.editor
            .update(cx, |editor, cx| {
                editor.change_popup = None;
                if focused {
                    window.focus(&editor.focus_handle(cx), cx);
                }
                cx.notify();
            })
            .log_err();
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let hunk_row = self.hunk_row;
        self.editor
            .update(cx, |editor, cx| {
                editor.step_change_popup(hunk_row, forward, window, cx)
            })
            .log_err();
    }

    fn rollback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_rollback {
            return;
        }
        let hunk_row = self.hunk_row;
        self.close(window, cx);
        self.editor
            .update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let row = hunk_row.to_point(&snapshot).row;
                if let Some(hunk) = snapshot
                    .diff_hunks_in_range(Point::zero()..snapshot.max_point())
                    .find(|hunk| hunk.row_range.start.0 == row)
                {
                    editor.apply_restore(vec![hunk], window, cx);
                }
            })
            .log_err();
    }

    fn show_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hunk_row = self.hunk_row;
        self.close(window, cx);
        self.editor
            .update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let row = hunk_row.to_point(&snapshot).row;
                let Some(hunk) = snapshot
                    .diff_hunks_in_range(Point::zero()..snapshot.max_point())
                    .find(|hunk| hunk.row_range.start.0 == row)
                else {
                    return;
                };
                let Some(buffer) = editor.buffer().read(cx).buffer(hunk.buffer_id) else {
                    return;
                };
                let action = ShowChangeDiff {
                    buffer_id: hunk.buffer_id.into(),
                    row: hunk
                        .buffer_range
                        .start
                        .to_point(&buffer.read(cx).snapshot())
                        .row,
                };
                editor.focus_handle(cx).dispatch_action(&action, window, cx);
            })
            .log_err();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.original_text.to_string()));
        self.copied = true;
        cx.notify();
    }

    fn button(&self, id: &'static str, icon: IconName) -> IconButton {
        IconButton::new(id, icon)
            .shape(IconButtonShape::Square)
            .size(ButtonSize::Compact)
            .icon_size(IconSize::Medium)
    }
}

impl Focusable for ChangePopup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ChangePopup {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let title = match self.kind {
            DiffHunkStatusKind::Added => "Added lines",
            DiffHunkStatusKind::Modified => "Modified lines",
            DiffHunkStatusKind::Deleted => "Deleted lines",
        };
        let has_text = !self.original_text.is_empty();
        let theme_settings = ThemeSettings::get_global(cx);
        let font = theme_settings.buffer_font.clone();
        let font_size = theme_settings.buffer_font_size(cx);
        let line_height = font_size * theme_settings.line_height();
        let focus_handle = self.editor.upgrade().map(|editor| editor.focus_handle(cx));
        let step_tooltip = |label: &'static str, forward: bool| {
            let focus_handle = focus_handle.clone();
            move |_: &mut Window, cx: &mut App| match &focus_handle {
                Some(focus_handle) if forward => {
                    Tooltip::for_action_in(label, &GoToHunk, focus_handle, cx)
                }
                Some(focus_handle) => {
                    Tooltip::for_action_in(label, &GoToPreviousHunk, focus_handle, cx)
                }
                None => Tooltip::simple(label, cx),
            }
        };

        let toolbar = h_flex()
            .max_w(self.max_width)
            .flex_wrap()
            .gap(spec_rems(4.))
            .px(spec_rems(8.))
            .py(spec_rems(4.))
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .map(|this| {
                if has_text {
                    this.border_b_0().rounded_t(px(4.))
                } else {
                    this.rounded(px(4.))
                }
            })
            .child(
                self.button("previous-change", IconName::ArrowUp)
                    .tooltip(step_tooltip("Previous Change", false))
                    .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx))),
            )
            .child(
                self.button("next-change", IconName::ArrowDown)
                    .tooltip(step_tooltip("Next Change", true))
                    .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx))),
            )
            .child(
                self.button("rollback-change", IconName::Undo)
                    .disabled(!self.can_rollback)
                    .tooltip(Tooltip::text("Rollback"))
                    .on_click(cx.listener(|this, _, window, cx| this.rollback(window, cx))),
            )
            .child(
                self.button("show-change-diff", IconName::Diff)
                    .tooltip(Tooltip::text("Show Diff"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_diff(window, cx))),
            )
            .child(
                self.button(
                    "copy-original-text",
                    if self.copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    },
                )
                .disabled(!has_text)
                .tooltip(Tooltip::text("Copy Original Text"))
                .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            )
            .child(
                h_flex()
                    .gap(spec_rems(8.))
                    .px(spec_rems(4.))
                    .text_size(spec_rems(12.))
                    .text_color(colors.text_muted)
                    .child(title)
                    .when_some(
                        self.position.filter(|(_, count)| *count > 1),
                        |this, (index, count)| {
                            this.child(
                                div()
                                    .text_color(colors.text_placeholder)
                                    .child(format!("{} of {count}", index + 1)),
                            )
                        },
                    ),
            )
            .child(
                self.button("close-change-popup", IconName::Close)
                    .tooltip(Tooltip::text("Close"))
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            );

        let text = has_text.then(|| {
            div()
                .id("change-popup-original-text")
                .max_w(self.max_width)
                .max_h(MAXIMUM_TEXT_HEIGHT)
                .overflow_scroll()
                .pt(spec_rems(4.))
                .pb(spec_rems(4.))
                .pr(spec_rems(8.))
                .bg(colors
                    .editor_background
                    .blend(colors.version_control_deleted.opacity(0.12)))
                .border_1()
                .border_color(colors.border)
                .rounded_b(px(4.))
                .rounded_tr(px(4.))
                .font(font)
                .text_size(font_size)
                .line_height(line_height)
                .text_color(colors.editor_foreground)
                .whitespace_nowrap()
                .child(
                    StyledText::new(self.shown_text.clone())
                        .with_highlights(self.highlights.iter().cloned()),
                )
        });

        v_flex()
            .id("change-popup")
            .track_focus(&self.focus_handle)
            .key_context("ChangePopup")
            .occlude()
            .items_start()
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.rollback(window, cx)))
            .on_action(cx.listener(|this, _: &Newline, window, cx| this.rollback(window, cx)))
            .on_action(cx.listener(|this, _: &GoToHunk, window, cx| this.step(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &GoToPreviousHunk, window, cx| this.step(false, window, cx)),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .child(toolbar)
            .children(text)
    }
}

/// `text` with its tabs widened to the editor's tab stops, as the editor draws it,
/// and the highlight ranges moved along.
fn expand_tabs<'a>(
    chunks: impl Iterator<Item = (&'a str, Option<HighlightStyle>)>,
    tab_size: usize,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let mut text = String::new();
    let mut highlights = Vec::new();
    let mut column = 0;
    for (chunk, style) in chunks {
        let start = text.len();
        for character in chunk.chars() {
            match character {
                '\t' => {
                    let width = tab_size - column % tab_size.max(1);
                    text.extend(std::iter::repeat_n(' ', width));
                    column += width;
                }
                '\n' => {
                    text.push(character);
                    column = 0;
                }
                _ => {
                    text.push(character);
                    column += 1;
                }
            }
        }
        if let Some(style) = style {
            highlights.push((start..text.len(), style));
        }
    }
    (text, highlights)
}

impl Editor {
    /// Opens the popup for the change which starts at `hunk_start`, under `clicked_row`
    /// if that row belongs to it.
    pub(crate) fn open_change_popup(
        &mut self,
        hunk_start: Anchor,
        clicked_row: Option<MultiBufferRow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_popup = None;
        let snapshot = self.buffer().read(cx).snapshot(cx);
        let row = hunk_start.to_point(&snapshot).row;
        let hunks = snapshot
            .diff_hunks_in_range(Point::zero()..snapshot.max_point())
            .collect::<Vec<MultiBufferDiffHunk>>();
        let Some((index, hunk)) = hunks
            .iter()
            .enumerate()
            .find(|(_, hunk)| hunk.row_range.start.0 == row)
        else {
            return;
        };
        let Some(diff) = self.buffer().read(cx).diff_for(hunk.buffer_id) else {
            return;
        };
        let can_rollback = !self.read_only(cx)
            && diff
                .read(cx)
                .operations()
                .is_some_and(|operations| operations.supports_restore());

        let diff_snapshot = diff.read(cx).snapshot(cx);
        let base_text = diff_snapshot.base_text();
        let range = hunk.diff_base_byte_range.start.0..hunk.diff_base_byte_range.end.0;
        let original_text = base_text.text_for_range(range.clone()).collect::<String>();
        let tab_size = base_text.settings_at(range.start, cx).tab_size.get() as usize;
        let syntax_theme = cx.theme().syntax().clone();
        let styled = original_text.len() <= MAXIMUM_HIGHLIGHTED_BYTES;
        let (mut shown_text, highlights) = expand_tabs(
            base_text
                .chunks(
                    range,
                    LanguageAwareStyling {
                        tree_sitter: styled,
                        diagnostics: false,
                    },
                )
                .map(|chunk| {
                    (
                        chunk.text,
                        chunk
                            .syntax_highlight_id
                            .and_then(|id| syntax_theme.get(id))
                            .copied(),
                    )
                }),
            tab_size,
        );
        if shown_text.ends_with('\n') {
            shown_text.pop();
        }

        let last_row = hunk.row_range.end.0.saturating_sub(1).max(row);
        let line_row = clicked_row
            .map(|clicked| clicked.0.clamp(row, last_row))
            .unwrap_or(row);
        let line = snapshot.anchor_before(Point::new(line_row, 0));
        let kind = hunk.status().kind;
        let deletion_only = hunk.row_range.is_empty();
        let count = hunks.len();

        let editor = cx.weak_entity();
        let subscription = cx.subscribe(self.buffer(), |editor, _, event, cx| {
            if matches!(event, multi_buffer::Event::Edited { .. })
                && editor.change_popup.take().is_some()
            {
                cx.notify();
            }
        });
        let popup = cx.new(|cx| ChangePopup {
            editor,
            focus_handle: cx.focus_handle(),
            line,
            deletion_only,
            hunk_row: hunk_start,
            kind,
            position: Some((index, count)),
            original_text: original_text.into(),
            shown_text: shown_text.into(),
            highlights,
            can_rollback,
            copied: false,
            max_width: spec_rems(720.).to_pixels(window.rem_size()),
            _subscription: subscription,
        });

        window.focus(&popup.focus_handle(cx), cx);
        self.change_popup = Some(popup);
        cx.notify();
    }

    fn step_change_popup(
        &mut self,
        from: Anchor,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.buffer().read(cx).snapshot(cx);
        let row = from.to_point(&snapshot).row;
        let rows = snapshot
            .diff_hunks_in_range(Point::zero()..snapshot.max_point())
            .map(|hunk| hunk.row_range.start.0)
            .collect::<Vec<_>>();
        let target = if forward {
            rows.iter().find(|start| **start > row).or(rows.first())
        } else {
            rows.iter()
                .rev()
                .find(|start| **start < row)
                .or(rows.last())
        };
        let Some(&target) = target else {
            self.change_popup = None;
            cx.notify();
            return;
        };
        let destination = Point::new(target, 0);
        self.unfold_ranges(&[destination..destination], false, false, cx);
        self.change_selections(
            SelectionEffects::scroll(Autoscroll::center()),
            window,
            cx,
            |selections| selections.select_ranges([destination..destination]),
        );
        window.focus(&self.focus_handle(cx), cx);
        let anchor = self
            .buffer()
            .read(cx)
            .snapshot(cx)
            .anchor_before(destination);
        self.open_change_popup(anchor, None, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor_tests::init_test, test::editor_test_context::EditorTestContext};
    use gpui::{Modifiers, TestAppContext, point};
    use indoc::indoc;

    const HEAD_TEXT: &str = indoc! {"
        one
        two
        three
        four
        five
        six
    "};

    const WORKING_TEXT: &str = indoc! {"
        ˇone
        TWO
        three
        four
        five
        six
        seven
    "};

    async fn changed_editor(cx: &mut TestAppContext) -> EditorTestContext {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_head_text(HEAD_TEXT);
        cx.set_state(WORKING_TEXT);
        cx.run_until_parked();
        cx
    }

    fn open_popup_at_row(row: u32, cx: &mut EditorTestContext) {
        cx.update_editor(|editor, window, cx| {
            let anchor = editor
                .buffer()
                .read(cx)
                .snapshot(cx)
                .anchor_before(Point::new(row, 0));
            editor.open_change_popup(anchor, None, window, cx);
        });
        cx.run_until_parked();
    }

    fn shown(cx: &mut EditorTestContext) -> Option<(String, Option<(usize, usize)>)> {
        cx.update_editor(|editor, _, cx| {
            editor.change_popup.as_ref().map(|popup| {
                let popup = popup.read(cx);
                (popup.original_text.to_string(), popup.position)
            })
        })
    }

    #[gpui::test]
    async fn steps_between_changes_and_copies_the_original_text(cx: &mut TestAppContext) {
        let mut cx = changed_editor(cx).await;
        open_popup_at_row(1, &mut cx);
        assert_eq!(shown(&mut cx), Some(("two\n".into(), Some((0, 2)))));

        let popup = cx.update_editor(|editor, _, _| editor.change_popup.clone());
        let popup = popup.expect("the popup is open");
        cx.update(|_, cx| popup.update(cx, |popup, cx| popup.copy(cx)));
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("two\n".into())
        );

        cx.update(|window, cx| popup.update(cx, |popup, cx| popup.step(true, window, cx)));
        cx.run_until_parked();
        assert_eq!(shown(&mut cx), Some((String::new(), Some((1, 2)))));

        cx.dispatch_action(crate::actions::Cancel);
        assert_eq!(shown(&mut cx), None);
    }

    #[gpui::test]
    async fn rollback_restores_only_its_block_and_is_one_undo(cx: &mut TestAppContext) {
        let mut cx = changed_editor(cx).await;
        open_popup_at_row(1, &mut cx);
        let popup = cx.update_editor(|editor, _, _| editor.change_popup.clone());
        let popup = popup.expect("the popup is open");
        cx.update(|window, cx| popup.update(cx, |popup, cx| popup.rollback(window, cx)));
        cx.run_until_parked();
        assert_eq!(shown(&mut cx), None);
        assert_eq!(
            cx.buffer_text(),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n"
        );

        cx.update_editor(|editor, window, cx| editor.undo(&crate::actions::Undo, window, cx));
        assert_eq!(
            cx.buffer_text(),
            "one\nTWO\nthree\nfour\nfive\nsix\nseven\n"
        );
    }

    #[gpui::test]
    async fn escape_and_edits_close_the_popup(cx: &mut TestAppContext) {
        let mut cx = changed_editor(cx).await;
        open_popup_at_row(1, &mut cx);
        cx.update_editor(|editor, window, cx| editor.cancel(&crate::actions::Cancel, window, cx));
        assert_eq!(shown(&mut cx), None);

        open_popup_at_row(1, &mut cx);
        cx.update_editor(|editor, window, cx| editor.insert("x", window, cx));
        cx.run_until_parked();
        assert_eq!(shown(&mut cx), None);
    }

    fn click_change_mark_at_row(row: u32, cx: &mut EditorTestContext) {
        let position = cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let line_height = editor
                .style(cx)
                .text
                .line_height_in_pixels(window.rem_size());
            let bounds = editor.last_bounds.expect("the editor is laid out");
            let top = snapshot
                .display_snapshot
                .point_to_display_point(Point::new(row, 0), text::Bias::Left)
                .row()
                .0 as f32;
            point(
                bounds.left() + editor.gutter_dimensions.change_lane_start() + px(1.),
                bounds.top() + line_height * (top + 0.5),
            )
        });
        cx.simulate_mouse_move(position, None, Modifiers::none());
        cx.simulate_click(position, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn click_on_a_change_mark_opens_the_popup(cx: &mut TestAppContext) {
        let mut cx = changed_editor(cx).await;
        click_change_mark_at_row(1, &mut cx);
        assert_eq!(shown(&mut cx), Some(("two\n".into(), Some((0, 2)))));
        cx.update_editor(|editor, _, cx| {
            assert!(!editor.has_any_expanded_diff_hunks(cx));
        });
    }

    fn bind_default_keys(cx: &mut EditorTestContext) {
        cx.update(|_, cx| {
            let key_bindings = settings::KeymapFile::load_asset_allow_partial_failure(
                settings::DEFAULT_KEYMAP_PATH,
                cx,
            );
            match key_bindings {
                Ok(key_bindings) => cx.bind_keys(key_bindings),
                Err(error) => panic!("the default key map does not load: {error:#}"),
            }
        });
    }

    fn popup_has_focus(cx: &mut EditorTestContext) -> bool {
        cx.update_editor(|editor, window, cx| {
            editor
                .change_popup
                .as_ref()
                .is_some_and(|popup| popup.focus_handle(cx).is_focused(window))
        })
    }

    fn editor_has_focus(cx: &mut EditorTestContext) -> bool {
        cx.update_editor(|editor, window, cx| editor.focus_handle(cx).is_focused(window))
    }

    #[gpui::test]
    async fn the_popup_takes_the_keyboard(cx: &mut TestAppContext) {
        let mut cx = changed_editor(cx).await;
        bind_default_keys(&mut cx);

        click_change_mark_at_row(1, &mut cx);
        assert!(popup_has_focus(&mut cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(shown(&mut cx), None);
        assert!(editor_has_focus(&mut cx));

        click_change_mark_at_row(1, &mut cx);
        assert!(popup_has_focus(&mut cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(shown(&mut cx), None);
        assert!(editor_has_focus(&mut cx));
        assert_eq!(
            cx.buffer_text(),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n"
        );
    }

    #[test]
    fn tabs_widen_to_the_next_stop() {
        let style = HighlightStyle::default();
        let (text, highlights) =
            expand_tabs([("a\tb\n", None), ("\tc", Some(style))].into_iter(), 4);
        assert_eq!(text, "a   b\n    c");
        assert_eq!(highlights, vec![(6..11, style)]);
    }
}
