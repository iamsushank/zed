use crate::{popup_border_color, prelude::*};

#[derive(IntoElement)]
pub struct ListSeparator;

impl RenderOnce for ListSeparator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .w_full()
            .px(px(14.))
            .py(px(4.))
            .child(div().h_px().w_full().bg(popup_border_color(cx)))
    }
}
