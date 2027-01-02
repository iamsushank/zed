use gpui::{AnyElement, IntoElement, Stateful};
use smallvec::SmallVec;

use crate::prelude::*;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabCloseSide {
    Start,
    End,
}

#[derive(IntoElement, RegisterComponent)]
pub struct Tab {
    div: Stateful<Div>,
    selected: bool,
    focused: bool,
    tool_window: bool,
    close_side: TabCloseSide,
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Tab {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            div: div()
                .id(id.clone())
                .debug_selector(|| format!("TAB-{}", id)),
            selected: false,
            focused: true,
            tool_window: false,
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    /// Whether the part of the window holding this tab has the focus. Only then is the
    /// selected tab drawn in the accent colours.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// The wider spacing of a tab in the header of a tool window.
    pub fn in_tool_window(mut self) -> Self {
        self.tool_window = true;
        self
    }

    pub fn close_side(mut self, close_side: TabCloseSide) -> Self {
        self.close_side = close_side;
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.start_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.end_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn height() -> Rems {
        spec_rems(28.)
    }

    /// The height of a tab in the header of a tool window.
    pub fn tool_window_height() -> Rems {
        spec_rems(22.)
    }

    /// The height of a [`crate::TabBar`], including the line under it.
    pub fn bar_height() -> Rems {
        spec_rems(40.)
    }

    pub fn content_height(cx: &App) -> Pixels {
        DynamicSpacing::Base32.px(cx) - px(1.)
    }

    pub fn container_height(cx: &App) -> Pixels {
        DynamicSpacing::Base32.px(cx)
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for Tab {}

impl Toggleable for Tab {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Tab {
    #[allow(refining_impl_trait)]
    fn render(self, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let colors = cx.theme().colors();
        let (background, border) = match (self.selected, self.focused) {
            (true, true) => (colors.tab_active_background, colors.border_selected),
            (true, false) => (colors.background, colors.border),
            (false, _) => (gpui::transparent_black(), gpui::transparent_black()),
        };
        let hover_background = colors.ghost_element_hover;
        let text_color = colors.text;
        let selected = self.selected;

        // The 1px border takes part of each padding. A slot sits closer to its edge than text does.
        let (text_padding, slot_padding, slot_gap) = if self.tool_window {
            (spec_rems(9.), spec_rems(5.), spec_rems(3.))
        } else {
            (spec_rems(7.), spec_rems(1.), spec_rems(0.))
        };
        let slot = |element: AnyElement| {
            h_flex()
                .flex_none()
                .size(spec_rems(16.))
                .justify_center()
                .child(element)
        };
        let start_slot = self.start_slot.map(slot);
        let end_slot = self.end_slot.map(slot);
        let (leading_slot, trailing_slot) = match self.close_side {
            TabCloseSide::End => (start_slot, end_slot),
            TabCloseSide::Start => (end_slot, start_slot),
        };
        let has_leading_slot = leading_slot.is_some();
        let has_trailing_slot = trailing_slot.is_some();

        self.div
            .group("")
            .flex()
            .flex_none()
            .items_center()
            .h(if self.tool_window {
                Tab::tool_window_height()
            } else {
                Tab::height()
            })
            .rounded(px(6.))
            .border_1()
            .border_color(border)
            .bg(background)
            .when(!selected, |this| {
                this.hover(|style| style.bg(hover_background))
            })
            .pl(if has_leading_slot {
                slot_padding
            } else {
                text_padding
            })
            .pr(if has_trailing_slot {
                slot_padding
            } else {
                text_padding
            })
            .text_color(text_color)
            .cursor_pointer()
            .gap(slot_gap)
            .children(leading_slot)
            .child(h_flex().gap(spec_rems(6.)).children(self.children))
            .children(trailing_slot)
    }
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "A tab component that can be used in a tabbed interface, \
        supporting different states."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![example_group_with_title(
                "Variations",
                vec![
                    single_example(
                        "Default",
                        Tab::new("default").child("Default Tab").into_any_element(),
                    ),
                    single_example(
                        "Selected",
                        Tab::new("selected")
                            .toggle_state(true)
                            .child("Selected Tab")
                            .into_any_element(),
                    ),
                ],
            )])
            .into_any_element()
    }
}
