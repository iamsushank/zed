use crate::{Editor, EditorSnapshot, display_map::ToDisplayPoint as _};
use collections::HashSet;
use gpui::{ClickEvent, Context, Pixels, SharedString, Window};
use language::Point;
use multi_buffer::{Anchor, MultiBufferRow, ToPoint as _};
use std::{ops::Range, rc::Rc};
use ui::{Color, IconButton, IconName, IconSize, Tooltip, prelude::*};

use crate::display_map::DisplayRow;

type GutterActionHandler =
    Rc<dyn Fn(&mut Editor, gpui::Point<Pixels>, &mut Window, &mut Context<Editor>)>;

/// A run button in the gutter for something that is not a task.
#[derive(Clone)]
pub struct GutterAction {
    pub position: Anchor,
    pub tooltip: SharedString,
    /// Receives the position of the click in the window.
    pub on_click: GutterActionHandler,
}

impl Editor {
    pub fn set_gutter_actions(&mut self, actions: Vec<GutterAction>, cx: &mut Context<Self>) {
        self.gutter_actions = actions;
        cx.notify();
    }

    pub fn gutter_actions(&self) -> &[GutterAction] {
        &self.gutter_actions
    }

    pub(crate) fn gutter_action_rows(
        &self,
        range: Range<Point>,
        snapshot: &EditorSnapshot,
    ) -> HashSet<DisplayRow> {
        self.gutter_actions
            .iter()
            .filter_map(|action| {
                let point = action.position.to_point(snapshot.buffer_snapshot());
                let is_visible =
                    range.contains(&point) && !snapshot.is_line_folded(MultiBufferRow(point.row));
                is_visible.then(|| point.to_display_point(snapshot).row())
            })
            .collect()
    }

    pub(crate) fn render_gutter_action(
        &self,
        row: DisplayRow,
        snapshot: &EditorSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<IconButton> {
        let action = self
            .gutter_actions
            .iter()
            .find(|action| action.position.to_display_point(snapshot).row() == row)?;
        let on_click = action.on_click.clone();
        Some(
            IconButton::new(("gutter_action", row.0 as usize), IconName::PlayFilled)
                .shape(ui::IconButtonShape::Square)
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Success)
                .aria_label(action.tooltip.clone())
                .tooltip(Tooltip::text(action.tooltip.clone()))
                .on_click(cx.listener(move |editor, event: &ClickEvent, window, cx| {
                    on_click(editor, event.position(), window, cx);
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor_tests::init_test, test::editor_test_context::EditorTestContext};
    use std::cell::RefCell;

    #[gpui::test]
    async fn test_gutter_actions_follow_their_line(cx: &mut gpui::TestAppContext) {
        init_test(cx, |_| {});
        let mut cx = EditorTestContext::new(cx).await;
        cx.set_state("ˇone\ntwo\nthree\n");
        let clicks = Rc::new(RefCell::new(0));
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let position = snapshot.buffer_snapshot().anchor_before(Point::new(1, 0));
            let on_click = {
                let clicks = clicks.clone();
                Rc::new(
                    move |_: &mut Editor, _, _: &mut Window, _: &mut Context<Editor>| {
                        *clicks.borrow_mut() += 1;
                    },
                )
            };
            editor.set_gutter_actions(
                vec![GutterAction {
                    position,
                    tooltip: "Run".into(),
                    on_click,
                }],
                cx,
            );
        });
        let rows = |cx: &mut EditorTestContext| {
            cx.update_editor(|editor, window, cx| {
                let snapshot = editor.snapshot(window, cx);
                let range = Point::zero()..snapshot.buffer_snapshot().max_point();
                let mut rows: Vec<u32> = editor
                    .gutter_action_rows(range, &snapshot)
                    .into_iter()
                    .map(|row| row.0)
                    .collect();
                rows.sort();
                let has_button = rows.iter().all(|row| {
                    editor
                        .render_gutter_action(DisplayRow(*row), &snapshot, cx)
                        .is_some()
                });
                assert!(has_button);
                assert!(
                    editor
                        .render_gutter_action(DisplayRow(0), &snapshot, cx)
                        .is_none()
                );
                rows
            })
        };
        assert_eq!(rows(&mut cx), [1]);
        cx.update_editor(|editor, window, cx| editor.insert("zero\n", window, cx));
        assert_eq!(rows(&mut cx), [2]);
        // Draws the button.
        cx.run_until_parked();
        cx.update_editor(|editor, window, cx| {
            let on_click = editor.gutter_actions()[0].on_click.clone();
            on_click(editor, gpui::Point::default(), window, cx);
        });
        assert_eq!(*clicks.borrow(), 1);
    }
}
