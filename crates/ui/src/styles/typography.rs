use crate::prelude::*;
use gpui::{
    AnyElement, App, FontWeight, IntoElement, ParentElement, Rems, RenderOnce, SharedString,
    Styled, Window, div, rems,
};
use theme::ActiveTheme;

use crate::{Color, rems_from_px};

/// Extends [`gpui::Styled`] with typography-related styling methods.
pub trait StyledTypography: Styled + Sized {
    /// Sets the font family to the buffer font.
    fn font_buffer(self, cx: &App) -> Self {
        let settings = theme::theme_settings(cx);
        let buffer_font_family = settings.buffer_font(cx).family.clone();

        self.font_family(buffer_font_family)
    }

    /// Sets the font family to the UI font.
    fn font_ui(self, cx: &App) -> Self {
        let settings = theme::theme_settings(cx);
        let ui_font_family = settings.ui_font(cx).family.clone();

        self.font_family(ui_font_family)
    }

    /// Sets the text size using a [`TextSize`].
    fn text_ui_size(self, size: TextSize, cx: &App) -> Self {
        self.text_size(size.rems(cx))
    }

    /// The large size for UI text.
    ///
    /// `15px` at the default UI font size of `15px`, scaling with that setting.
    fn text_ui_lg(self, cx: &App) -> Self {
        self.text_size(TextSize::Large.rems(cx))
    }

    /// The default size for UI text.
    ///
    /// `13px` at the default UI font size of `15px`, scaling with that setting.
    fn text_ui(self, cx: &App) -> Self {
        self.text_size(TextSize::default().rems(cx))
    }

    /// The small size for UI text.
    ///
    /// `12px` at the default UI font size of `15px`, scaling with that setting.
    fn text_ui_sm(self, cx: &App) -> Self {
        self.text_size(TextSize::Small.rems(cx))
    }

    /// The extra small size for UI text.
    ///
    /// `11px` at the default UI font size of `15px`, scaling with that setting.
    fn text_ui_xs(self, cx: &App) -> Self {
        self.text_size(TextSize::XSmall.rems(cx))
    }

    /// The font size for buffer text.
    ///
    /// Retrieves the default font size, or the user's custom font size if set.
    ///
    /// This should only be used for text that is displayed in a buffer,
    /// or other places that text needs to match the user's buffer font size.
    fn text_buffer(self, cx: &App) -> Self {
        let settings = theme::theme_settings(cx);
        self.text_size(settings.buffer_font_size(cx))
    }
}

impl<E: Styled> StyledTypography for E {}

// The sizes of the design are stated in pixels at this UI font size, which is also the rem.
const DESIGN_UI_FONT_SIZE: f32 = 15.;

/// A utility for getting the size of various semantic text sizes.
#[derive(Debug, Default, Clone)]
pub enum TextSize {
    /// The default size for UI text.
    ///
    /// `13px` at the default UI font size of `15px`, scaling with that setting.
    #[default]
    Default,
    /// The large size for UI text.
    ///
    /// `15px` at the default UI font size of `15px`, scaling with that setting.
    Large,

    /// The small size for UI text.
    ///
    /// `12px` at the default UI font size of `15px`, scaling with that setting.
    Small,

    /// The extra small size for UI text.
    ///
    /// `11px` at the default UI font size of `15px`, scaling with that setting.
    XSmall,

    /// The `ui_font_size` set by the user.
    Ui,
    /// The `buffer_font_size` set by the user.
    Editor,
    // TODO: The terminal settings will need to be passed to
    // ThemeSettings before we can enable this.
    //// The `terminal.font_size` set by the user.
    // Terminal,
}

impl TextSize {
    /// Returns the text size in rems.
    pub fn rems(self, cx: &App) -> Rems {
        let settings = theme::theme_settings(cx);

        match self {
            Self::Large | Self::Default | Self::Small | Self::XSmall => {
                rems(self.design_size() / DESIGN_UI_FONT_SIZE)
            }
            Self::Ui => rems_from_px(settings.ui_font_size(cx)),
            Self::Editor => rems_from_px(settings.buffer_font_size(cx)),
        }
    }

    pub fn pixels(self, cx: &App) -> Pixels {
        let settings = theme::theme_settings(cx);

        match self {
            Self::Large | Self::Default | Self::Small | Self::XSmall => {
                settings.ui_font_size(cx) * (self.design_size() / DESIGN_UI_FONT_SIZE)
            }
            Self::Ui => settings.ui_font_size(cx),
            Self::Editor => settings.buffer_font_size(cx),
        }
    }

    fn design_size(&self) -> f32 {
        match self {
            Self::Large => 15.,
            Self::Small => 12.,
            Self::XSmall => 11.,
            Self::Default | Self::Ui | Self::Editor => 13.,
        }
    }
}

/// The size of a [`Headline`] element
///
/// The pixel sizes given are those at the default UI font size of `15px`.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum HeadlineSize {
    /// Dialog and settings page titles: `13px`
    XSmall,
    /// Dialog and settings page titles: `13px`
    Small,
    #[default]
    /// A medium headline: `15px`
    Medium,
    /// A landing page title: `18px`
    Large,
    /// An extra large headline: `20px`
    XLarge,
}

impl HeadlineSize {
    /// Returns the headline size in rems.
    pub fn rems(self) -> Rems {
        rems(self.design_size() / DESIGN_UI_FONT_SIZE)
    }

    /// Returns the line height for the headline size.
    pub fn line_height(self) -> Rems {
        rems(self.design_size() * 1.4 / DESIGN_UI_FONT_SIZE)
    }

    fn design_size(self) -> f32 {
        match self {
            Self::XSmall | Self::Small => 13.,
            Self::Medium => 15.,
            Self::Large => 18.,
            Self::XLarge => 20.,
        }
    }
}

/// A headline element, used to emphasize some text and
/// create a visual hierarchy.
#[derive(IntoElement, RegisterComponent)]
pub struct Headline {
    size: HeadlineSize,
    text: SharedString,
    color: Color,
}

impl RenderOnce for Headline {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ui_font = theme::theme_settings(cx).ui_font(cx).clone();

        div()
            .font(ui_font)
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(self.size.line_height())
            .text_size(self.size.rems())
            .text_color(cx.theme().colors().text)
            .child(self.text)
    }
}

impl Headline {
    /// Create a new headline element.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            size: HeadlineSize::default(),
            text: text.into(),
            color: Color::default(),
        }
    }

    /// Set the size of the headline.
    pub fn size(mut self, size: HeadlineSize) -> Self {
        self.size = size;
        self
    }

    /// Set the color of the headline.
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }
}

impl Component for Headline {
    fn scope() -> ComponentScope {
        ComponentScope::Typography
    }

    fn description() -> &'static str {
        "A headline element used to emphasize text and create visual hierarchy in the UI."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_1()
            .children(vec![
                single_example(
                    "XLarge",
                    Headline::new("XLarge Headline")
                        .size(HeadlineSize::XLarge)
                        .into_any_element(),
                ),
                single_example(
                    "Large",
                    Headline::new("Large Headline")
                        .size(HeadlineSize::Large)
                        .into_any_element(),
                ),
                single_example(
                    "Medium (Default)",
                    Headline::new("Medium Headline").into_any_element(),
                ),
                single_example(
                    "Small",
                    Headline::new("Small Headline")
                        .size(HeadlineSize::Small)
                        .into_any_element(),
                ),
                single_example(
                    "XSmall",
                    Headline::new("XSmall Headline")
                        .size(HeadlineSize::XSmall)
                        .into_any_element(),
                ),
            ])
            .into_any_element()
    }
}
