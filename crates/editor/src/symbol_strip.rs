//! The symbols around the caret, in a strip under the text of an editor in a pane.

use language::OutlineItem;
use multi_buffer::Anchor;
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{Tooltip, prelude::*};

use crate::{Editor, SelectionEffects, scroll::Autoscroll};

impl Editor {
    /// The symbols to list: those at the caret of a full editor of one file.
    fn strip_symbols(&self, cx: &App) -> Option<&[OutlineItem<Anchor>]> {
        if !self.symbol_strip_enabled || !self.mode.is_full() {
            return None;
        }
        let buffer = self.buffer.read(cx).as_singleton()?;
        let buffer = buffer.read(cx);
        buffer.file()?;
        let (buffer_id, symbols) = self.outline_symbols_at_cursor.as_ref()?;
        (*buffer_id == buffer.remote_id() && !symbols.is_empty()).then_some(symbols)
    }

    pub(super) fn render_symbol_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let symbols = self.strip_symbols(cx)?;
        let theme_settings = ThemeSettings::get_global(cx);
        let font = theme_settings.buffer_font.clone();
        let font_size = theme_settings.buffer_font_size(cx);
        let colors = cx.theme().colors();
        let rem_size = theme_settings.ui_font_size(cx);
        let spec_pixels = |pixels: f32| rems(pixels / 15.).to_pixels(rem_size);
        let height = spec_pixels(24.).max(font_size + spec_pixels(8.));
        let crumb_height = spec_pixels(20.).max(font_size + spec_pixels(4.));

        let last = symbols.len().saturating_sub(1);
        let crumbs = symbols.iter().enumerate().map(|(index, symbol)| {
            let target = symbol.selection_range.start;
            let is_current = index == last;
            h_flex()
                .id(("symbol", index))
                .debug_selector(|| format!("SYMBOL-{index}"))
                .flex_none()
                .h(crumb_height)
                .max_w(rems(240. / 15.))
                .px(rems(4. / 15.))
                .rounded(px(4.))
                .cursor_pointer()
                .when(is_current, |this| {
                    this.bg(colors.element_hover).text_color(colors.text)
                })
                .when(!is_current, |this| {
                    this.hover(|style| style.bg(colors.ghost_element_hover))
                })
                .child(div().min_w_0().truncate().child(symbol_name(symbol)))
                .tooltip(Tooltip::text(symbol.text.clone()))
                .on_click(cx.listener(move |editor, _, window, cx| {
                    editor.focus_handle.focus(window, cx);
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::center()),
                        window,
                        cx,
                        |selections| selections.select_anchor_ranges([target..target]),
                    );
                }))
        });

        Some(
            h_flex()
                .id("symbol-strip")
                .debug_selector(|| "SYMBOL-STRIP".into())
                .flex_none()
                .w_full()
                .h(height)
                .px(rems(8. / 15.))
                .gap(rems(2. / 15.))
                .overflow_x_scroll()
                .bg(colors.editor_background)
                .border_t_1()
                .border_color(colors.border_variant)
                .font(font)
                .text_size(font_size)
                .text_color(colors.text_muted)
                .children(crumbs)
                .into_any_element(),
        )
    }
}

/// The name alone, without the keywords which the outline writes before it.
fn symbol_name(symbol: &OutlineItem<Anchor>) -> SharedString {
    let name = symbol
        .name_ranges
        .iter()
        .filter_map(|range| symbol.text.get(range.clone()))
        .collect::<String>();
    if name.trim().is_empty() {
        symbol.text.clone()
    } else {
        name.trim().to_string().into()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use multi_buffer::{MultiBufferOffset, ToOffset as _};

    use super::*;
    use crate::inspection_widget::tests::{open, settle};

    const SOURCE: &str = "\nstruct Shape {\n    sides: u32,\n}\n\nfn run() {}\n";

    fn move_caret(editor: &Entity<Editor>, before: &str, cx: &mut VisualTestContext) {
        let offset = MultiBufferOffset(SOURCE.find(before).expect("text of the source"));
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                selections.select_ranges([offset..offset])
            });
        });
        settle(cx);
    }

    fn names(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<SharedString> {
        editor.read_with(cx, |editor, cx| {
            editor
                .strip_symbols(cx)
                .unwrap_or_default()
                .iter()
                .map(symbol_name)
                .collect()
        })
    }

    #[gpui::test]
    async fn test_strip_follows_the_caret_and_moves_it(cx: &mut TestAppContext) {
        let (editor, _, mut cx) = open(cx, SOURCE).await;
        assert!(names(&editor, &mut cx).is_empty());
        assert!(cx.debug_bounds("SYMBOL-STRIP").is_none());

        move_caret(&editor, "sides", &mut cx);
        assert_eq!(names(&editor, &mut cx), ["Shape", "sides"]);
        let strip = cx.debug_bounds("SYMBOL-STRIP").expect("the strip is drawn");
        let text_bounds = editor.read_with(&cx, |editor, _| {
            *editor.last_bounds().expect("the editor is drawn")
        });
        assert_eq!(strip.top(), text_bounds.bottom());

        let outer = cx.debug_bounds("SYMBOL-0").expect("the outer symbol");
        cx.simulate_click(outer.center(), Modifiers::none());
        settle(&mut cx);
        editor.update_in(&mut cx, |editor, _, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let head = editor
                .selections
                .newest_anchor()
                .head()
                .to_offset(&snapshot);
            assert_eq!(head.0, SOURCE.find("Shape").expect("the name"));
        });
        assert_eq!(names(&editor, &mut cx), ["Shape"]);

        move_caret(&editor, "\nfn", &mut cx);
        assert!(names(&editor, &mut cx).is_empty());
        assert!(cx.debug_bounds("SYMBOL-STRIP").is_none());
    }

    #[gpui::test]
    async fn test_strip_only_under_editors_of_a_pane(cx: &mut TestAppContext) {
        let (editor, project, mut cx) = open(cx, SOURCE).await;
        move_caret(&editor, "sides", &mut cx);

        // The same file in an editor which some other view embeds.
        let (buffer, symbols) = editor.read_with(&cx, |editor, cx| {
            (
                editor.buffer().read(cx).as_singleton().expect("one buffer"),
                editor.outline_symbols_at_cursor.clone(),
            )
        });
        let others = cx.update(|window, cx| {
            [
                cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx)),
                cx.new(|cx| Editor::single_line(window, cx)),
                cx.new(|cx| Editor::auto_height(1, 4, window, cx)),
                cx.new(|cx| Editor::multi_line(window, cx)),
            ]
        });
        for other in others {
            other.update(&mut cx, |other, _| {
                other.outline_symbols_at_cursor = symbols.clone();
            });
            assert!(names(&other, &mut cx).is_empty());
        }
    }
}
