use settings::{Settings, SettingsStore};

use gpui::{
    AnyWindowHandle, Context, InteractiveElement, MouseButton, ParentElement, ScrollHandle, Styled,
    SystemWindowTab, SystemWindowTabController, Window, WindowId, actions, canvas, div,
};

use theme_settings::ThemeSettings;
use ui::{
    Color, ContextMenu, ContextMenuEntry, IconButton, IconButtonShape, IconName, IconSize, Label,
    h_flex, prelude::*, right_click_menu,
};
use util::ResultExt as _;
use workspace::{CloseWindow, ItemSettings, Workspace, WorkspaceSettings, item::ShowCloseButton};

actions!(
    window,
    [
        ShowNextWindowTab,
        ShowPreviousWindowTab,
        MergeAllWindows,
        MoveTabToNewWindow
    ]
);

const WINDOW_TABBING_IDENTIFIER: &str = "zed";

const TAB_HEIGHT: Rems = spec_rems(30.);
const TAB_RADIUS: Pixels = px(10.);
const BAR_SIDE_PADDING: Rems = spec_rems(40.);
const BAR_BOTTOM_PADDING: Pixels = px(6.);
const TAB_GROUP: &str = "window-tab";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge {
    Left,
    Right,
}

/// The edge of the tab at `index` where the tab dragged from `dragged_index` would end up.
fn drop_edge(index: usize, dragged_index: usize) -> Option<Edge> {
    match index.cmp(&dragged_index) {
        std::cmp::Ordering::Less => Some(Edge::Left),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(Edge::Right),
    }
}

/// Whether the tab at `index` draws the divider between itself and the next one.
fn has_divider(
    index: usize,
    count: usize,
    selected: Option<usize>,
    hovered: Option<usize>,
) -> bool {
    let highlighted = |index| selected == Some(index) || hovered == Some(index);
    index + 1 < count && !highlighted(index) && !highlighted(index + 1)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TabsToClose {
    One,
    Others,
    Left,
    Right,
}

impl TabsToClose {
    fn contains(self, index: usize, clicked: usize) -> bool {
        match self {
            Self::One => index == clicked,
            Self::Others => index != clicked,
            Self::Left => index < clicked,
            Self::Right => index > clicked,
        }
    }
}

#[derive(Clone)]
pub struct DraggedWindowTab {
    pub id: WindowId,
    pub ix: usize,
    pub handle: AnyWindowHandle,
    pub title: String,
    pub width: Pixels,
    pub is_active: bool,
}

pub struct SystemWindowTabs {
    tab_bar_scroll_handle: ScrollHandle,
    measured_tab_width: Pixels,
    last_dragged_tab: Option<DraggedWindowTab>,
    hovered_tab: Option<usize>,
}

impl SystemWindowTabs {
    pub fn new() -> Self {
        Self {
            tab_bar_scroll_handle: ScrollHandle::new(),
            measured_tab_width: px(0.),
            last_dragged_tab: None,
            hovered_tab: None,
        }
    }

    pub fn init(cx: &mut App) {
        let mut was_use_system_window_tabs =
            WorkspaceSettings::get_global(cx).use_system_window_tabs;

        cx.observe_global::<SettingsStore>(move |cx| {
            let use_system_window_tabs = WorkspaceSettings::get_global(cx).use_system_window_tabs;
            if use_system_window_tabs == was_use_system_window_tabs {
                return;
            }
            was_use_system_window_tabs = use_system_window_tabs;

            let tabbing_identifier = if use_system_window_tabs {
                Some(String::from(WINDOW_TABBING_IDENTIFIER))
            } else {
                None
            };

            if use_system_window_tabs {
                SystemWindowTabController::init(cx);
            }

            cx.windows().iter().for_each(|handle| {
                let _ = handle.update(cx, |_, window, cx| {
                    window.set_tabbing_identifier(tabbing_identifier.clone());
                    if use_system_window_tabs {
                        let tabs = if let Some(tabs) = window.tabbed_windows() {
                            tabs
                        } else {
                            vec![SystemWindowTab::new(
                                SharedString::from(window.window_title()),
                                window.window_handle(),
                            )]
                        };

                        SystemWindowTabController::add_tab(cx, handle.window_id(), tabs);
                    }
                });
            });
        })
        .detach();

        cx.observe_new(|workspace: &mut Workspace, window, cx| {
            if let Some(window) = window {
                // Opening a window without a tabbing identifier, such as the settings window,
                // turns window tabbing off for the whole app on macOS, which also removes
                // "Merge All Windows" from the Window menu.
                cx.observe_window_activation(window, |_, window, cx| {
                    if window.is_window_active()
                        && WorkspaceSettings::get_global(cx).use_system_window_tabs
                    {
                        window
                            .set_tabbing_identifier(Some(String::from(WINDOW_TABBING_IDENTIFIER)));
                    }
                })
                .detach();
            }

            workspace.register_action_renderer(|div, _, window, cx| {
                let window_id = window.window_handle().window_id();
                let controller = cx.global::<SystemWindowTabController>();

                let tab_groups = controller.tab_groups();
                let tabs = controller.tabs(window_id);
                let Some(tabs) = tabs else {
                    return div;
                };

                div.when(tabs.len() > 1, |div| {
                    div.on_action(move |_: &ShowNextWindowTab, window, cx| {
                        SystemWindowTabController::select_next_tab(
                            cx,
                            window.window_handle().window_id(),
                        );
                    })
                    .on_action(move |_: &ShowPreviousWindowTab, window, cx| {
                        SystemWindowTabController::select_previous_tab(
                            cx,
                            window.window_handle().window_id(),
                        );
                    })
                    .on_action(move |_: &MoveTabToNewWindow, window, cx| {
                        SystemWindowTabController::move_tab_to_new_window(
                            cx,
                            window.window_handle().window_id(),
                        );
                        window.move_tab_to_new_window();
                    })
                })
                .when(tab_groups.len() > 1, |div| {
                    div.on_action(move |_: &MergeAllWindows, window, cx| {
                        SystemWindowTabController::merge_all_windows(
                            cx,
                            window.window_handle().window_id(),
                        );
                        window.merge_all_windows();
                    })
                })
            });
        })
        .detach();
    }

    fn render_tab(
        &self,
        ix: usize,
        item: SystemWindowTab,
        tabs: Vec<SystemWindowTab>,
        selected_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let entity = cx.entity();
        let show_close_button = ItemSettings::get_global(cx).show_close_button;

        let width = self.measured_tab_width.max(window.rem_size() * 10);
        let is_active = window.window_handle().window_id() == item.id;
        let title = item.title.to_string();
        let count = tabs.len();

        let dragged_index = self
            .last_dragged_tab
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .map(|tab| tab.ix);
        let is_dragged = dragged_index == Some(ix);
        let drop_edge = dragged_index.and_then(|dragged_index| drop_edge(ix, dragged_index));
        let divider = has_divider(ix, count, selected_index, self.hovered_tab);

        let colors = cx.theme().colors();
        let island_background = colors.editor_background;
        let hover_background = colors.element_hover;
        let divider_color = colors.border;
        let drop_mark_color = colors.drop_target_border;

        let close_button = IconButton::new("close", IconName::Close)
            .shape(IconButtonShape::Square)
            .size(ButtonSize::Default)
            .icon_size(IconSize::Small)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                Self::close_window_of(item.handle, window, cx);
            });
        let detach_tabs = tabs.clone();
        let detach_button = IconButton::new("detach", IconName::ArrowUpRight)
            .shape(IconButtonShape::Square)
            .size(ButtonSize::Default)
            .icon_size(IconSize::Small)
            .visible_on_hover(TAB_GROUP)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                Self::move_to_new_window(cx, window, &detach_tabs, item.id);
            });
        let button_slot = || h_flex().absolute().top_0().bottom_0().justify_center();

        let tab = h_flex()
            .id(ix)
            .group(TAB_GROUP)
            .relative()
            .w_full()
            .h(TAB_HEIGHT)
            .px(spec_rems(28.))
            .justify_center()
            .rounded(TAB_RADIUS)
            .when(is_active, |this| this.bg(island_background))
            .when(!is_active, |this| {
                this.hover(|style| style.bg(hover_background))
            })
            .when(is_dragged, |this| this.opacity(0.4))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered_tab = Some(ix);
                } else if this.hovered_tab == Some(ix) {
                    this.hovered_tab = None;
                }
                cx.notify();
            }))
            .on_drag(
                DraggedWindowTab {
                    id: item.id,
                    ix,
                    handle: item.handle,
                    title: item.title.to_string(),
                    width,
                    is_active,
                },
                move |tab, _, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.last_dragged_tab = Some(tab.clone());
                        cx.notify();
                    });
                    cx.new(|_| tab.clone())
                },
            )
            .on_drop({
                let tab_ix = ix;
                cx.listener(move |this, dragged_tab: &DraggedWindowTab, _window, cx| {
                    this.last_dragged_tab = None;
                    Self::handle_tab_drop(dragged_tab, tab_ix, cx);
                })
            })
            .on_click(move |_, _, cx| {
                item.handle
                    .update(cx, |_, window, _| {
                        window.activate_window();
                    })
                    .log_err();
            })
            .on_mouse_up(MouseButton::Middle, move |_, window, cx| {
                Self::close_window_of(item.handle, window, cx);
            })
            .child(Label::new(title).truncate().color(if is_active {
                Color::Default
            } else {
                Color::Placeholder
            }))
            .when(dragged_index.is_none(), |this| {
                this.when(show_close_button != ShowCloseButton::Hidden, |this| {
                    this.child(button_slot().left(spec_rems(6.)).child(
                        close_button.when(show_close_button == ShowCloseButton::Hover, |button| {
                            button.visible_on_hover(TAB_GROUP)
                        }),
                    ))
                })
                .child(button_slot().right(spec_rems(6.)).child(detach_button))
            })
            .when_some(drop_edge, |this, edge| {
                let mark = div()
                    .absolute()
                    .top(spec_rems(4.))
                    .bottom(spec_rems(4.))
                    .w(px(2.))
                    .rounded(px(1.))
                    .bg(drop_mark_color)
                    .invisible()
                    .group_drag_over::<DraggedWindowTab>(TAB_GROUP, |style| style.visible());
                this.child(match edge {
                    Edge::Left => mark.left(px(if ix == 0 { 0. } else { -2. })),
                    Edge::Right => mark.right(px(if ix + 1 == count { 0. } else { -2. })),
                })
            })
            .into_any();

        let menu = right_click_menu(ix)
            .trigger(|_, _, _| tab)
            .menu(move |window, cx| {
                let focus_handle = cx.focus_handle();
                let tabs = tabs.clone();

                ContextMenu::build(window, cx, move |mut menu, _window_, _cx| {
                    let close_entry = |label: &'static str, which: TabsToClose| {
                        let tabs = tabs.clone();
                        ContextMenuEntry::new(label).handler(move |window, cx| {
                            Self::close_tabs(cx, window, &tabs, ix, which);
                        })
                    };

                    let move_tabs = tabs.clone();
                    menu = menu.entry("Move Tab to New Window", None, move |window, cx| {
                        Self::move_to_new_window(cx, window, &move_tabs, item.id);
                    });
                    menu = menu
                        .separator()
                        .item(close_entry("Close Tab", TabsToClose::One))
                        .item(close_entry("Close Other Tabs", TabsToClose::Others))
                        .item(
                            close_entry("Close Tabs to the Left", TabsToClose::Left)
                                .disabled(ix == 0),
                        )
                        .item(
                            close_entry("Close Tabs to the Right", TabsToClose::Right)
                                .disabled(ix + 1 >= tabs.len()),
                        );

                    let overview_tabs = tabs.clone();
                    menu = menu.entry("Show All Tabs", None, move |window, cx| {
                        Self::handle_right_click_action(
                            cx,
                            window,
                            &overview_tabs,
                            |tab| tab.id == item.id,
                            |window, _cx| {
                                window.toggle_window_tab_overview();
                            },
                        );
                    });

                    menu.context(focus_handle)
                })
            });

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .mx(px(1.))
            .child(menu)
            .when(divider, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(spec_rems(5.))
                        .bottom(spec_rems(5.))
                        .right(px(-1.))
                        .w(px(1.))
                        .bg(divider_color),
                )
            })
    }

    fn close_window_of(handle: AnyWindowHandle, window: &mut Window, cx: &mut App) {
        if handle.window_id() == window.window_handle().window_id() {
            window.dispatch_action(Box::new(CloseWindow), cx);
        } else {
            handle
                .update(cx, |_, window, cx| {
                    window.dispatch_action(Box::new(CloseWindow), cx);
                })
                .log_err();
        }
    }

    fn move_to_new_window(
        cx: &mut App,
        window: &mut Window,
        tabs: &Vec<SystemWindowTab>,
        id: WindowId,
    ) {
        Self::handle_right_click_action(
            cx,
            window,
            tabs,
            |tab| tab.id == id,
            |window, cx| {
                SystemWindowTabController::move_tab_to_new_window(
                    cx,
                    window.window_handle().window_id(),
                );
                window.move_tab_to_new_window();
            },
        );
    }

    fn close_tabs(
        cx: &mut App,
        window: &mut Window,
        tabs: &[SystemWindowTab],
        clicked: usize,
        which: TabsToClose,
    ) {
        let closing = tabs
            .iter()
            .enumerate()
            .filter(|(index, _)| which.contains(*index, clicked))
            .map(|(_, tab)| tab.handle)
            .collect::<Vec<_>>();
        for handle in closing {
            Self::close_window_of(handle, window, cx);
        }
    }

    fn handle_tab_drop(dragged_tab: &DraggedWindowTab, ix: usize, cx: &mut Context<Self>) {
        SystemWindowTabController::update_tab_position(cx, dragged_tab.id, ix);
    }

    fn handle_right_click_action<F, P>(
        cx: &mut App,
        window: &mut Window,
        tabs: &Vec<SystemWindowTab>,
        predicate: P,
        mut action: F,
    ) where
        P: Fn(&SystemWindowTab) -> bool,
        F: FnMut(&mut Window, &mut App),
    {
        for tab in tabs {
            if predicate(tab) {
                if tab.id == window.window_handle().window_id() {
                    action(window, cx);
                } else {
                    tab.handle
                        .update(cx, |_view, window, cx| {
                            action(window, cx);
                        })
                        .log_err();
                }
            }
        }
    }
}

impl Render for SystemWindowTabs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let use_system_window_tabs = WorkspaceSettings::get_global(cx).use_system_window_tabs;
        let entity = cx.entity();

        let controller = cx.global::<SystemWindowTabController>();
        let visible = controller.is_visible();
        let current_window_tab = vec![SystemWindowTab::new(
            SharedString::from(window.window_title()),
            window.window_handle(),
        )];
        let tabs = controller
            .tabs(window.window_handle().window_id())
            .unwrap_or(&current_window_tab)
            .clone();

        let window_id = window.window_handle().window_id();
        let selected_index = tabs.iter().position(|tab| tab.id == window_id);
        let tab_items = tabs
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                self.render_tab(ix, item.clone(), tabs.clone(), selected_index, window, cx)
            })
            .collect::<Vec<_>>();

        let number_of_tabs = tab_items.len().max(1);
        if (!window.tab_bar_visible() && !visible)
            || (!use_system_window_tabs && number_of_tabs == 1)
        {
            return h_flex().into_any_element();
        }

        h_flex()
            .debug_selector(|| "system-window-tabs".into())
            .w_full()
            .px(BAR_SIDE_PADDING)
            .pb(BAR_BOTTOM_PADDING)
            .bg(cx.theme().colors().background)
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    if let Some(tab) = this.last_dragged_tab.take() {
                        SystemWindowTabController::move_tab_to_new_window(cx, tab.id);
                        if tab.id == window.window_handle().window_id() {
                            window.move_tab_to_new_window();
                        } else {
                            tab.handle
                                .update(cx, |_, window, _cx| {
                                    window.move_tab_to_new_window();
                                })
                                .log_err();
                        }
                    }
                }),
            )
            .child(
                h_flex()
                    .id("window tabs")
                    .w_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_bar_scroll_handle)
                    .children(tab_items)
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, _, cx| {
                                let entity = entity.clone();
                                entity.update(cx, |this, cx| {
                                    let width = bounds.size.width / number_of_tabs as f32;
                                    if width != this.measured_tab_width {
                                        this.measured_tab_width = width;
                                        cx.notify();
                                    }
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    ),
            )
            .into_any_element()
    }
}

impl Render for DraggedWindowTab {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let ui_font = ThemeSettings::get_global(cx).ui_font.clone();
        let label = Label::new(self.title.clone())
            .truncate()
            .color(if self.is_active {
                Color::Default
            } else {
                Color::Placeholder
            });

        h_flex()
            .h(TAB_HEIGHT)
            .w(self.width)
            .px(spec_rems(28.))
            .justify_center()
            .rounded(TAB_RADIUS)
            .bg(if self.is_active {
                cx.theme().colors().editor_background
            } else {
                cx.theme().colors().element_hover
            })
            .font(ui_font)
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closed(which: TabsToClose) -> Vec<usize> {
        (0..4).filter(|index| which.contains(*index, 1)).collect()
    }

    #[test]
    fn test_tabs_closed_by_each_menu_entry() {
        assert_eq!(closed(TabsToClose::One), [1]);
        assert_eq!(closed(TabsToClose::Others), [0, 2, 3]);
        assert_eq!(closed(TabsToClose::Left), [0]);
        assert_eq!(closed(TabsToClose::Right), [2, 3]);
    }

    #[test]
    fn test_drop_mark_is_on_the_side_the_tab_would_move_to() {
        assert_eq!(drop_edge(0, 2), Some(Edge::Left));
        assert_eq!(drop_edge(2, 2), None);
        assert_eq!(drop_edge(3, 2), Some(Edge::Right));
    }

    #[test]
    fn test_no_divider_next_to_a_selected_or_hovered_tab() {
        let dividers = |selected, hovered| {
            (0..4)
                .filter(|index| has_divider(*index, 4, selected, hovered))
                .collect::<Vec<_>>()
        };
        assert_eq!(dividers(None, None), [0, 1, 2]);
        assert_eq!(dividers(Some(1), None), [2]);
        assert_eq!(dividers(Some(0), Some(3)), [1]);
    }
}
