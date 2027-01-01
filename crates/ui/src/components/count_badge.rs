use gpui::rems;

use crate::prelude::*;

/// A small, pill-shaped badge that displays a numeric count.
///
/// The count is capped at 99 and displayed as "99+" beyond that.
#[derive(IntoElement, RegisterComponent)]
pub struct CountBadge {
    count: usize,
}

impl CountBadge {
    pub fn new(count: usize) -> Self {
        Self { count }
    }
}

impl RenderOnce for CountBadge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let label = if self.count > 99 {
            "99+".to_string()
        } else {
            self.count.to_string()
        };

        h_flex()
            .absolute()
            .top_0()
            .right_0()
            .h(rems(14. / 15.))
            .min_w(rems(16. / 15.))
            .px(rems(4. / 15.))
            .rounded_full()
            .justify_center()
            .text_center()
            .bg(cx.theme().colors().border)
            .child(
                Label::new(label)
                    .buffer_font(cx)
                    .size(LabelSize::XSmall)
                    .line_height_style(LineHeightStyle::UiLabel),
            )
    }
}

impl Component for CountBadge {
    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> &'static str {
        "A small, pill-shaped badge that displays a numeric count."
    }

    fn preview(_window: &mut Window, cx: &mut App) -> AnyElement {
        let container = || {
            div()
                .relative()
                .size_8()
                .border_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().background)
        };

        v_flex()
            .gap_6()
            .child(example_group_with_title(
                "Count Badge",
                vec![
                    single_example(
                        "Basic Count",
                        container().child(CountBadge::new(3)).into_any_element(),
                    ),
                    single_example(
                        "Capped Count",
                        container().child(CountBadge::new(150)).into_any_element(),
                    ),
                ],
            ))
            .into_any_element()
    }
}
