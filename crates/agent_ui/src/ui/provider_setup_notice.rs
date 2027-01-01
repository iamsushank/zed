use gpui::{Action, IntoElement, ParentElement, RenderOnce};
use ui::prelude::*;

/// Shown while no model provider is configured.
#[derive(IntoElement)]
pub struct ProviderSetupNotice;

impl RenderOnce for ProviderSetupNotice {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        v_flex()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                Label::new("Add your own keys to use AI, or choose an external agent.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("configure-providers", "Configure Providers")
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Outlined)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(
                                    zed_actions::agent::OpenSettings.boxed_clone(),
                                    cx,
                                );
                            }),
                    )
                    .child(
                        Button::new("choose-external-agent", "Choose External Agent")
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Outlined)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(zed_actions::AcpRegistry.boxed_clone(), cx);
                            }),
                    ),
            )
    }
}
