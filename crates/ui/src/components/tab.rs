use std::cmp::Ordering;

use gpui::{AnyElement, IntoElement, Stateful};
use smallvec::SmallVec;

use crate::prelude::*;

/// The position of a [`Tab`] within a list of tabs.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabPosition {
    /// The tab is first in the list.
    First,

    /// The tab is in the middle of the list (i.e., it is not the first or last tab).
    ///
    /// The [`Ordering`] is where this tab is positioned with respect to the selected tab.
    Middle(Ordering),

    /// The tab is last in the list.
    Last,
}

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
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    /// Tabs look the same wherever they are in the list, so the position does not change them.
    pub fn position(self, _position: TabPosition) -> Self {
        self
    }

    /// Whether the part of the window holding this tab has the focus. Only then is the
    /// selected tab drawn in the accent colours.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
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
        rems(28. / 15.)
    }

    /// The height of a [`crate::TabBar`], including the line under it.
    pub fn bar_height() -> Rems {
        rems(40. / 15.)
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
            (true, true) => (
                colors.editor_highlighted_line_background,
                colors.border_selected,
            ),
            (true, false) => (colors.background, colors.border),
            (false, _) => (gpui::transparent_black(), gpui::transparent_black()),
        };
        let hover_background = colors.ghost_element_hover;
        let text_color = colors.text;
        let selected = self.selected;

        // The 1px border takes part of each padding. A slot sits closer to its edge than text does.
        let text_padding = rems(7. / 15.);
        let slot_padding = rems(1. / 15.);
        let slot = |element: AnyElement| {
            h_flex()
                .flex_none()
                .size(rems(16. / 15.))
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
            .h(Tab::height())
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
            .children(leading_slot)
            .child(h_flex().gap(rems(6. / 15.)).children(self.children))
            .children(trailing_slot)
    }
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "A tab component that can be used in a tabbed interface, \
        supporting different positions and states."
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
                    single_example(
                        "First",
                        Tab::new("first")
                            .position(TabPosition::First)
                            .child("First Tab")
                            .into_any_element(),
                    ),
                    single_example(
                        "Middle",
                        Tab::new("middle")
                            .position(TabPosition::Middle(Ordering::Equal))
                            .child("Middle Tab")
                            .into_any_element(),
                    ),
                    single_example(
                        "Last",
                        Tab::new("last")
                            .position(TabPosition::Last)
                            .child("Last Tab")
                            .into_any_element(),
                    ),
                ],
            )])
            .into_any_element()
    }
}
