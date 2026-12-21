use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Pixels,
    ScrollHandle, Subscription, Task, WeakEntity, Window, actions, px,
};
use ui::{Button, ButtonCommon, IconButton, Label, LabelCommon, prelude::*};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    session_notifications::{SessionNotificationEvent, SessionNotificationLog},
};

actions!(
    notifications,
    [
        /// Toggles focus on the Notifications tool window.
        ToggleFocus,
    ]
);

pub struct NotificationsPanel {
    focus_handle: FocusHandle,
    log: Entity<SessionNotificationLog>,
    width: Pixels,
    scroll_handle: ScrollHandle,
    _subscription: Subscription,
}

impl NotificationsPanel {
    pub fn load(
        workspace: WeakEntity<Workspace>,
        cx: AsyncWindowContext,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        cx.spawn(async move |cx| {
            workspace.update_in(cx, |workspace, window, cx| {
                let log = workspace.session_notifications().clone();
                cx.new(|cx| Self::new(log, window, cx))
            })
        })
    }

    pub fn new(
        log: Entity<SessionNotificationLog>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&log, |_, _, _: &SessionNotificationEvent, cx| {
            cx.notify();
        });
        Self {
            focus_handle: cx.focus_handle(),
            log,
            width: px(360.),
            scroll_handle: ScrollHandle::new(),
            _subscription: subscription,
        }
    }
}

impl EventEmitter<PanelEvent> for NotificationsPanel {}

impl Focusable for NotificationsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NotificationsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.log.read(cx).entries().to_vec();
        v_flex()
            .id("notifications-panel")
            .key_context("NotificationsPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(
                h_flex()
                    .h_8()
                    .px_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        Label::new("Timeline")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Button::new("clear-all-notifications", "Clear All")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.log.update(cx, |log, cx| log.clear(cx));
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("notifications-panel-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .when(entries.is_empty(), |this| {
                        this.child(
                            div().px_3().py_2().child(
                                Label::new("No notifications")
                                    .color(Color::Muted)
                                    .size(LabelSize::Small),
                            ),
                        )
                    })
                    .children(entries.into_iter().map(|entry| {
                        let id = entry.id;
                        let time = entry.time.format("%H:%M").to_string();
                        v_flex()
                            .id(("session-notification", id))
                            .px_2()
                            .py_1p5()
                            .gap_1()
                            .border_b_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        Label::new(entry.title.clone())
                                            .truncate()
                                            .into_any_element(),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                Label::new(time)
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            )
                                            .child(
                                                IconButton::new(
                                                    ("dismiss-notification", id),
                                                    IconName::Close,
                                                )
                                                .icon_size(IconSize::XSmall)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.log.update(cx, |log, cx| {
                                                        log.dismiss(id, cx);
                                                    });
                                                })),
                                            ),
                                    ),
                            )
                            .when_some(entry.message.clone(), |this, message| {
                                this.child(
                                    Label::new(message)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            })
                            .children(entry.actions.into_iter().enumerate().map(
                                |(index, action)| {
                                    Button::new(
                                        ("notification-action", id as usize * 10 + index),
                                        action.label.clone(),
                                    )
                                    .style(ButtonStyle::Subtle)
                                    .on_click(
                                        move |_, window, cx| {
                                            (action.run)(window, cx);
                                        },
                                    )
                                },
                            ))
                    })),
            )
    }
}

impl Panel for NotificationsPanel {
    fn persistent_name() -> &'static str {
        "NotificationsPanel"
    }

    fn panel_key() -> &'static str {
        "notifications_panel"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Right
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Right
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        self.width
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if active {
            self.log.update(cx, |log, cx| log.mark_all_read(cx));
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Bell)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Notifications")
    }

    fn icon_label(&self, _: &Window, cx: &App) -> Option<String> {
        let unread = self.log.read(cx).unread_count();
        (unread > 0).then(|| unread.to_string())
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, _: &App) -> bool {
        false
    }

    fn activation_priority(&self) -> u32 {
        20
    }
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<NotificationsPanel>(window, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use workspace::MultiWorkspace;

    #[gpui::test]
    async fn opening_the_panel_marks_notifications_read(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let state = workspace::AppState::test(cx);
            workspace::AppState::set_global(state, cx);
            theme::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        let project = project::Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update(cx, |workspace, cx| {
            workspace.record_session_notification("Saved", None, Vec::new(), cx);
            assert_eq!(workspace.session_notifications().read(cx).unread_count(), 1);
        });
        let log = workspace.read_with(cx, |workspace, _| workspace.session_notifications().clone());
        let panel = workspace.update_in(cx, |_, window, cx| {
            cx.new(|cx| NotificationsPanel::new(log, window, cx))
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
        });
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.session_notifications().read(cx).unread_count(), 0);
        });
    }
}
