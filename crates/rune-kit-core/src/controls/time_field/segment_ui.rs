//! Shared `Kit`-styled visual rendering for segmented spinbutton slots, separators, and decorative
//! icons in [`TimeField`](super::TimeField), [`DateTimeField`](super::DateTimeField), and
//! [`DateField`](crate::DateField).

use rune::{Color, El, Icon, TextStyle, el, icon, row, text};
use rune_headless::{SegmentState, TimeSeparator};

use crate::{Kit, State};

/// Captured `Kit` tokens used by headless `render_segment` callbacks without cloning a full `Kit`.
#[derive(Clone)]
pub(crate) struct SegmentLook {
    pub radius_xs: f32,
    pub forced: Option<Color>,
    pub bg_base: Color,
    pub selection: Color,
    pub hover: Color,
    pub style: TextStyle,
    pub ink: Color,
    pub hint: Color,
    pub text_scale: f32,
}

impl SegmentLook {
    pub(crate) fn new(k: &Kit, style: TextStyle, ink: Color, hint: Color) -> Self {
        Self {
            radius_xs: k.radius.xs,
            forced: k.forced,
            bg_base: k.c.bg_base,
            selection: k.selection(),
            hover: k.c.hover,
            style,
            ink,
            hint,
            text_scale: k.text_scale(),
        }
    }

    /// Styles one editable `role="spinbutton"` segment pill (ARIA & handlers are applied by
    /// `rune_headless`).
    pub(crate) fn render<Seg: Copy + Eq>(&self, state: SegmentState<'_, Seg>, min_width: f32) -> El {
        let mut fg = if state.placeholder { self.hint } else { self.ink };
        let mw = if self.text_scale == 1.0 { min_width } else { min_width * self.text_scale };
        let mut seg = row().min_w(mw).px(3.0).py(1.0).center().radius(self.radius_xs);
        if !state.disabled {
            seg = seg.no_focus_ring();
            if state.active {
                if let Some(highlight) = self.forced {
                    seg = seg.fill(highlight);
                    fg = self.bg_base;
                } else {
                    seg = seg.fill(self.selection);
                }
            } else {
                seg = seg.hover(self.hover);
            }
        }
        seg.child(
            text(state.display.to_owned())
                .font(self.style)
                .color(fg)
                .unselectable()
                .a11y_hidden(),
        )
    }
}

/// Builds a muted non-interactive separator (`:`, `-`, `/`, `.`, `". "`, etc.) between segments.
pub(crate) fn separator_el(glyph: &str, style: TextStyle, color: Color) -> El {
    text(glyph.to_owned()).font(style).color(color).unselectable().a11y_hidden()
}

/// Builds a time separator slot (`:` or spacing gap before AM/PM).
pub(crate) fn time_separator_el(kind: TimeSeparator, style: TextStyle, color: Color) -> El {
    match kind {
        TimeSeparator::Colon => separator_el(":", style, color),
        TimeSeparator::Space => el().w(4.0).a11y_hidden(),
    }
}

/// Builds a subtle vertical divider between the date and time sections of `DateTimeField`.
pub(crate) fn section_divider(k: &Kit) -> El {
    el().key("divider").w(1.0).h(k.text_size(14.0)).mx(4.0).fill(k.c.border_muted).self_center().a11y_hidden()
}

/// Builds a decorative leading icon inside the field box.
pub(crate) fn leading_icon(k: &Kit, glyph: &'static Icon, size: f32) -> El {
    el().key("leading").center().child(icon(glyph, k.text_size(size)).color(k.c.icon_muted)).a11y_hidden()
}

/// Computes resolved field height and text ink/hint colors matching `TextInput` and `NumberField`.
pub(crate) fn field_colors_and_height(
    k: &Kit,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    plain: bool,
    visual_state: State,
    show_invalid: bool,
) -> (TextStyle, f32, Color, Color) {
    let c = &k.c;
    let disabled = visual_state == State::Disabled;
    let red = show_invalid && !disabled && (k.invalid_text || plain);
    let ink = if red { c.danger.fg } else { c.text_base };
    let hint = if red { c.danger.fg } else { k.field_placeholder_color() };
    let style = style.unwrap_or(k.ty.ui_compact);
    let m = k.field_metrics();
    let base = if large { m.large_height } else { m.height };
    let h = height.map_or_else(|| base.max(style.line_px() + 12.0), |h| h.max(style.line_px()));
    (style, h, ink, hint)
}
