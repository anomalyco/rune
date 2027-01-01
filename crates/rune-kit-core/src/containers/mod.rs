//! Disclosure, data-display and container components.

use rune::{Color, TextStyle};

use crate::{Kit, ScrollBarStyle};

#[cfg(feature = "extra-widgets")]
pub(crate) mod accordion;
pub(crate) mod badge;
pub(crate) mod callout;
pub(crate) mod card;
pub(crate) mod collapsible;
#[cfg(feature = "extra-widgets")]
pub(crate) mod description_list;
#[cfg(feature = "table")]
pub(crate) mod editable_grid;
pub(crate) mod keybind;
pub(crate) mod list;
pub(crate) mod list_row;
pub(crate) mod rolling_text;
#[cfg(feature = "table")]
pub(crate) mod table;

/// Per-view scroll bar configuration shared by container and shell viewports (`Table`, `Tree`, `TabStrip`, `Sidebar`).
// `Copy` per-view builder value; boxing would heap-allocate on every view build.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Default)]
pub(crate) enum ViewportScrollBar {
    #[default]
    None,
    Kit,
    Styled(ScrollBarStyle),
}

impl ViewportScrollBar {
    pub(crate) fn resolve(self, k: &Kit) -> Option<ScrollBarStyle> {
        match self {
            Self::None => None,
            Self::Kit => Some(ScrollBarStyle::from_kit(k)),
            Self::Styled(s) => Some(s),
        }
    }
}

/// Generates `scroll_bar` and `scroll_bar_styled` setters forwarding to a [`ViewportScrollBar`] field.
macro_rules! scroll_bar_setters {
    ($($path:ident).+) => {
        /// Draws a kit scroll bar on the viewport using [`crate::ScrollBarStyle::from_kit`] when
        /// `on` is true, following [`rune::system_scroll_bars`]. Off by default.
        pub fn scroll_bar(mut self, on: bool) -> Self {
            self.$($path).+ = if on {
                crate::containers::ViewportScrollBar::Kit
            } else {
                crate::containers::ViewportScrollBar::None
            };
            self
        }
        /// Draws a scroll bar on the viewport in `style`, following [`rune::system_scroll_bars`].
        pub fn scroll_bar_styled(mut self, style: crate::ScrollBarStyle) -> Self {
            self.$($path).+ = crate::containers::ViewportScrollBar::Styled(style);
            self
        }
    };
}
pub(crate) use scroll_bar_setters;

/// A table's metrics and colours. [`TableStyle::from_kit`] takes them from the theme;
/// `MarkdownStyle::table_like` draws Markdown tables with the same font, padding and rules.
#[derive(Clone, Copy, Debug)]
pub struct TableStyle {
    pub row_height: f32,
    pub header_height: f32,
    /// Space either side of a cell's content.
    pub cell_pad: f32,
    pub font: TextStyle,
    pub mono: TextStyle,
    pub header_font: TextStyle,
    pub text: Color,
    pub muted: Color,
    pub header_text: Color,
    /// The rule under the header and between header cells.
    pub rule: Color,
    pub selected: Color,
    /// Every other row's fill, when striped (`Table::zebra`).
    pub stripe: Color,
}

impl TableStyle {
    pub fn from_kit(k: &Kit) -> TableStyle {
        let c = &k.c;
        TableStyle {
            row_height: k.text_size(28.0),
            header_height: k.text_size(30.0),
            cell_pad: 10.0,
            font: k.ty.text_small,
            mono: k.ty.mono.features("'tnum' 1"),
            header_font: k.ty.text_small_medium,
            text: c.text_base,
            muted: c.text_muted,
            header_text: c.text_muted,
            rule: c.border_weak,
            selected: k.alpha(c.text_accent, if k.dark { 0.24 } else { 0.2 }),
            stripe: k.alpha(c.text_base, if k.dark { 0.035 } else { 0.03 }),
        }
    }
}
