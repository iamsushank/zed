use crate::prelude::*;
use crate::utils::WithRemSize;

use gpui::{prelude::FluentBuilder, *};
use smallvec::SmallVec;
use theme::ActiveTheme;
use theme::Appearance;

/// A length of the design spec, which is drawn for a UI font size of 15.
pub fn spec_rems(pixels: f32) -> Rems {
    rems(pixels / 15.)
}

fn shadow_layer(offset: f32, blur: f32, opacity: f32) -> BoxShadow {
    BoxShadow::new(px(0.), px(offset), hsla(0., 0., 0., opacity)).blur_radius(px(blur))
}

/// The frames of the things that float over the window.
pub trait FloatingSurface: Styled + Sized {
    fn dialog_surface(self, cx: &App) -> Self {
        let colors = cx.theme().colors();
        let is_light = cx.theme().appearance() == Appearance::Light;
        let background = if is_light {
            colors.surface_background
        } else {
            colors.editor_background
        };
        let shadow = if is_light {
            vec![
                shadow_layer(0., 0., 0.1).spread_radius(px(0.5)),
                shadow_layer(10., 24., 0.1),
                shadow_layer(24., 72., 0.2),
            ]
        } else {
            vec![
                shadow_layer(0., 0., 0.6).spread_radius(px(0.5)),
                shadow_layer(10., 24., 0.35),
                shadow_layer(24., 72., 0.45),
            ]
        };
        self.bg(background)
            .rounded(px(10.))
            .border_1()
            .border_color(colors.border)
            .shadow(shadow)
            .text_size(spec_rems(13.))
            .text_color(colors.text)
    }

    fn popup_surface(self, cx: &App) -> Self {
        let colors = cx.theme().colors();
        let is_light = cx.theme().appearance() == Appearance::Light;
        self.bg(colors.elevated_surface_background)
            .rounded(px(10.))
            .border_1()
            .border_color(colors.border)
            .shadow(vec![shadow_layer(
                6.,
                20.,
                if is_light { 0.12 } else { 0.45 },
            )])
    }

    fn balloon_surface(self, cx: &App) -> Self {
        let is_light = cx.theme().appearance() == Appearance::Light;
        self.popup_surface(cx).shadow(vec![shadow_layer(
            8.,
            24.,
            if is_light { 0.14 } else { 0.45 },
        )])
    }
}

impl<E: Styled> FloatingSurface for E {}

/// The query field of a search popup: 38px high with 15px text.
///
/// The field has the text size of an editor in the interface, 0.875rem, so it is drawn with a
/// larger rem.
pub fn large_search_field(field: impl IntoElement, cx: &App) -> Div {
    let ui_font_size = theme::theme_settings(cx).ui_font_size(cx);
    h_flex()
        .w_full()
        .flex_none()
        .h(spec_rems(38.))
        .px(spec_rems(12.))
        .overflow_hidden()
        .child(
            div().flex_1().min_w_0().child(
                WithRemSize::new(ui_font_size * (15. / 13.125))
                    .w_full()
                    .child(field),
            ),
        )
}

/// The title of a popup, above its content.
pub fn popup_header() -> Div {
    h_flex()
        .w_full()
        .h(spec_rems(32.))
        .flex_none()
        .px(spec_rems(14.))
        .gap(spec_rems(8.))
        .overflow_hidden()
}

/// The line under the list of a popup, for hints about what is selected.
pub fn popup_footer(cx: &App) -> Div {
    h_flex()
        .w_full()
        .min_h(spec_rems(30.))
        .flex_none()
        .px(spec_rems(12.))
        .gap(spec_rems(14.))
        .border_t_1()
        .border_color(cx.theme().colors().border)
        .text_color(cx.theme().colors().text_muted)
}

/// The title bar of a dialog.
pub fn dialog_title_bar(title: impl Into<SharedString>) -> Div {
    h_flex()
        .w_full()
        .h(spec_rems(32.))
        .flex_none()
        .justify_center()
        .px(spec_rems(14.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(spec_rems(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
}

/// The content of a dialog, between its title bar and its footer.
pub fn dialog_body() -> Div {
    v_flex()
        .w_full()
        .px(spec_rems(16.))
        .py(spec_rems(12.))
        .gap(spec_rems(8.))
}

/// The buttons of a dialog. As on macOS, Cancel comes first and the default button last.
pub fn dialog_footer() -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .flex_wrap()
        .justify_end()
        .gap(spec_rems(12.))
        .px(spec_rems(16.))
        .pt(spec_rems(12.))
        .pb(spec_rems(16.))
}

/// The frame of a text field in a dialog.
pub fn dialog_field(cx: &App) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_1()
        .min_w_0()
        .min_h(spec_rems(28.))
        .px(spec_rems(8.))
        .py(spec_rems(3.))
        .rounded(px(4.))
        .border_1()
        .border_color(colors.border)
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct DialogButton {
    id: SharedString,
    label: SharedString,
    is_default: bool,
    is_disabled: bool,
    on_click: Option<ClickHandler>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>>,
}

impl DialogButton {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            is_default: false,
            is_disabled: false,
            on_click: None,
            tooltip: None,
        }
    }

    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    /// Draws the button as the one that Enter runs.
    pub fn primary(mut self) -> Self {
        self.is_default = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.is_disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(on_click));
        self
    }
}

impl RenderOnce for DialogButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let accent = colors.border_focused;
        let border = colors.border;
        let text = colors.text;
        let disabled_text = colors.text_disabled;
        let hover = colors.ghost_element_hover;
        let debug_id = self.id.clone();
        h_flex()
            .id(ElementId::Name(self.id))
            .debug_selector(move || format!("dialog-button-{debug_id}"))
            .flex_none()
            .justify_center()
            .h(spec_rems(28.))
            .min_w(spec_rems(72.))
            .px(spec_rems(16.))
            .rounded(px(4.))
            .border_1()
            .text_size(spec_rems(13.))
            .whitespace_nowrap()
            .map(|this| {
                if self.is_disabled {
                    this.border_color(border.opacity(0.6))
                        .text_color(disabled_text)
                } else if self.is_default {
                    this.bg(accent)
                        .border_color(accent)
                        .text_color(white())
                        .hover(|style| style.bg(accent.opacity(0.9)))
                } else {
                    this.border_color(border)
                        .text_color(text)
                        .hover(|style| style.bg(hover))
                }
            })
            .when_some(
                self.on_click.filter(|_| !self.is_disabled),
                |this, on_click| this.cursor_pointer().on_click(on_click),
            )
            .when_some(self.tooltip, |this, tooltip| this.tooltip(tooltip))
            .child(self.label)
    }
}

#[derive(IntoElement)]
pub struct Modal {
    id: ElementId,
    header: ModalHeader,
    children: SmallVec<[AnyElement; 2]>,
    footer: Option<ModalFooter>,
    container_id: ElementId,
    container_scroll_handler: Option<ScrollHandle>,
}

impl Modal {
    pub fn new(id: impl Into<SharedString>, scroll_handle: Option<ScrollHandle>) -> Self {
        let id = id.into();

        let container_id = ElementId::Name(format!("{}_container", id).into());
        Self {
            id: ElementId::Name(id),
            header: ModalHeader::new(),
            children: SmallVec::new(),
            footer: None,
            container_id,
            container_scroll_handler: scroll_handle,
        }
    }

    pub fn header(mut self, header: ModalHeader) -> Self {
        self.header = header;
        self
    }

    pub fn section(mut self, section: Section) -> Self {
        self.children.push(section.into_any_element());
        self
    }

    pub fn footer(mut self, footer: ModalFooter) -> Self {
        self.footer = Some(footer);
        self
    }

    pub fn show_dismiss(mut self, show: bool) -> Self {
        self.header.show_dismiss_button = show;
        self
    }
}

impl ParentElement for Modal {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Modal {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        v_flex()
            .id(self.id.clone())
            .size_full()
            .flex_1()
            .overflow_hidden()
            .child(self.header)
            .child(
                v_flex()
                    .id(self.container_id.clone())
                    .w_full()
                    .flex_1()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .when_some(
                        self.container_scroll_handler,
                        |this, container_scroll_handle| {
                            this.overflow_y_scroll()
                                .track_scroll(&container_scroll_handle)
                        },
                    )
                    .children(self.children),
            )
            .children(self.footer)
    }
}

#[derive(IntoElement)]
pub struct ModalHeader {
    icon: Option<Icon>,
    headline: Option<SharedString>,
    description: Option<SharedString>,
    children: SmallVec<[AnyElement; 2]>,
    show_dismiss_button: bool,
}

impl Default for ModalHeader {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalHeader {
    pub fn new() -> Self {
        Self {
            icon: None,
            headline: None,
            description: None,
            children: SmallVec::new(),
            show_dismiss_button: false,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Set the headline of the modal.
    ///
    /// This will insert the headline as the first item
    /// of `children` if it is not already present.
    pub fn headline(mut self, headline: impl Into<SharedString>) -> Self {
        self.headline = Some(headline.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn show_dismiss_button(mut self, show: bool) -> Self {
        self.show_dismiss_button = show;
        self
    }
}

impl ParentElement for ModalHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for ModalHeader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut children = self.children;

        if let Some(headline) = self.headline {
            children.insert(
                0,
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(spec_rems(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(headline)
                    .into_any_element(),
            );
        }

        v_flex()
            .min_w_0()
            .flex_none()
            .w_full()
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .min_h(spec_rems(32.))
                    .justify_center()
                    .px(spec_rems(32.))
                    .gap_1()
                    .when_some(self.icon, |this, icon| this.child(icon))
                    .children(children)
                    .when(self.show_dismiss_button, |this| {
                        this.child(
                            div().absolute().right(spec_rems(6.)).child(
                                IconButton::new("dismiss", IconName::Close)
                                    .icon_size(IconSize::Small)
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(menu::Cancel.boxed_clone(), cx);
                                    }),
                            ),
                        )
                    }),
            )
            .when_some(self.description, |this, description| {
                this.child(
                    div()
                        .px(spec_rems(16.))
                        .pb_2()
                        .child(Label::new(description).color(Color::Muted)),
                )
            })
    }
}

#[derive(IntoElement)]
pub struct ModalRow {
    children: SmallVec<[AnyElement; 2]>,
}

impl Default for ModalRow {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalRow {
    pub fn new() -> Self {
        Self {
            children: SmallVec::new(),
        }
    }
}

impl ParentElement for ModalRow {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for ModalRow {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        h_flex().w_full().py_1().children(self.children)
    }
}

#[derive(IntoElement)]
pub struct ModalFooter {
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
}

impl Default for ModalFooter {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalFooter {
    pub fn new() -> Self {
        Self {
            start_slot: None,
            end_slot: None,
        }
    }

    pub fn start_slot<E: IntoElement>(mut self, start_slot: impl Into<Option<E>>) -> Self {
        self.start_slot = start_slot.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, end_slot: impl Into<Option<E>>) -> Self {
        self.end_slot = end_slot.into().map(IntoElement::into_any_element);
        self
    }
}

impl RenderOnce for ModalFooter {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        dialog_footer()
            .justify_between()
            .child(div().when_some(self.start_slot, |this, start_slot| this.child(start_slot)))
            .child(div().when_some(self.end_slot, |this, end_slot| this.child(end_slot)))
    }
}

#[derive(IntoElement)]
pub struct Section {
    padded: bool,
    header: Option<SectionHeader>,
    meta: Option<SharedString>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Default for Section {
    fn default() -> Self {
        Self::new()
    }
}

impl Section {
    pub fn new() -> Self {
        Self {
            padded: true,
            header: None,
            meta: None,
            children: SmallVec::new(),
        }
    }

    pub fn header(mut self, header: SectionHeader) -> Self {
        self.header = Some(header);
        self
    }

    pub fn meta(mut self, meta: impl Into<SharedString>) -> Self {
        self.meta = Some(meta.into());
        self
    }
    pub fn padded(mut self, padded: bool) -> Self {
        self.padded = padded;
        self
    }
}

impl ParentElement for Section {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Section {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let children = v_flex()
            .w_full()
            .flex_1()
            .gap_y(DynamicSpacing::Base04.rems(cx))
            .pb_2()
            .when(self.padded, |this| {
                this.px(DynamicSpacing::Base06.rems(cx) + DynamicSpacing::Base06.rems(cx))
            })
            .children(self.children);

        v_flex()
            .size_full()
            .flex_1()
            .child(
                v_flex()
                    .flex_none()
                    .px(DynamicSpacing::Base12.rems(cx))
                    .children(self.header)
                    .when_some(self.meta, |this, meta| {
                        this.child(Label::new(meta).size(LabelSize::Small).color(Color::Muted))
                    }),
            )
            .child(children)
            // fill any leftover space
            .child(div().flex().flex_1())
    }
}

#[derive(IntoElement)]
pub struct SectionHeader {
    /// The label of the header.
    label: SharedString,
    /// A slot for content that appears after the label, usually on the other side of the header.
    /// This might be a button, a disclosure arrow, a face pile, etc.
    end_slot: Option<AnyElement>,
}

impl SectionHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            end_slot: None,
        }
    }

    pub fn end_slot<E: IntoElement>(mut self, end_slot: impl Into<Option<E>>) -> Self {
        self.end_slot = end_slot.into().map(IntoElement::into_any_element);
        self
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .id(self.label.clone())
            .w_full()
            .px(DynamicSpacing::Base08.rems(cx))
            .child(
                div()
                    .h_7()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .gap(DynamicSpacing::Base04.rems(cx))
                    .child(
                        div().flex_1().child(
                            Label::new(self.label.clone())
                                .size(LabelSize::Small)
                                .into_element(),
                        ),
                    )
                    .child(h_flex().children(self.end_slot)),
            )
    }
}

impl From<SharedString> for SectionHeader {
    fn from(val: SharedString) -> Self {
        SectionHeader::new(val)
    }
}

impl From<&'static str> for SectionHeader {
    fn from(val: &'static str) -> Self {
        let label: SharedString = val.into();
        SectionHeader::new(label)
    }
}
