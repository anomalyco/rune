//! Shared visual rendering for segmented spinbutton slots and separators in
//! [`TimeField`](super::TimeField) and [`DateTimeField`](super::DateTimeField).

use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Color, El, Icon, TextStyle, el, icon, row, text};

use crate::{Kit, State};

static NEXT_FIELD_ID: AtomicU64 = AtomicU64::new(1);

/// Allocates a unique per-instance ID so multiple fields in the same window keep distinct
/// segment keys for [`Tx::focus`](rune::Tx::focus) navigation.
pub(crate) fn next_field_id() -> u64 {
    NEXT_FIELD_ID.fetch_add(1, Ordering::Relaxed)
}

/// Builds the segment key for a field prefix and segment suffix.
pub(crate) fn seg_key(prefix: &str, suffix: &str) -> String {
    format!("{prefix}-{suffix}")
}

/// Formatted display text and assistive-technology range/value metadata for one segment.
pub(crate) struct FormattedSegment {
    pub display: String,
    pub placeholder: bool,
    pub range: Option<(f64, f64, f64, f64)>,
    pub a11y_value: String,
}

/// Presentation parameters for a single editable segment pill.
pub(crate) struct SegmentProps {
    pub key: String,
    pub label: &'static str,
    pub display: String,
    pub placeholder: bool,
    pub active: bool,
    pub invalid: bool,
    pub read_only: bool,
    pub disabled: bool,
    pub min_width: f32,
    pub range: Option<(f64, f64, f64, f64)>, // (value, min, max, step)
    pub a11y_value: String,
    pub style: TextStyle,
    pub ink: Color,
    pub hint: Color,
}

/// Builds a focusable `role="spinbutton"` segment styled with `Kit` tokens.
pub(crate) fn build_segment(k: &Kit, props: SegmentProps) -> El {
    let c = &k.c;
    let mut fg = if props.placeholder { props.hint } else { props.ink };
    let mut seg = row()
        .key(props.key)
        .role("spinbutton")
        .label(props.label)
        .a11y_value(props.a11y_value)
        .min_w(props.min_width)
        .px(3.0)
        .py(1.0)
        .center()
        .radius(k.radius.xs)
        .invalid(props.invalid)
        .read_only(props.read_only)
        .disabled(props.disabled);

    if let Some((val, min, max, step)) = props.range {
        seg = seg.range_value(val, min, max).range_step(step);
    }

    if !props.disabled {
        seg = seg.focusable(true).no_focus_ring().hit();
        if props.active {
            if let Some(highlight) = k.forced {
                seg = seg.fill(highlight);
                fg = c.bg_base;
            } else {
                seg = seg.fill(k.selection());
            }
        } else {
            seg = seg.hover(c.hover);
        }
    }

    seg.child(text(props.display).font(props.style).color(fg).unselectable().a11y_hidden())
}

/// Builds a muted non-interactive separator (`:`, `-`, `/`) between segments.
pub(crate) fn separator(k: &Kit, glyph: &'static str, style: TextStyle, disabled: bool) -> El {
    let color = if disabled { k.c.text_faint } else { k.c.text_muted };
    text(glyph).font(style).color(color).unselectable().a11y_hidden()
}

/// Builds a subtle vertical divider between the date and time sections of `DateTimeField`.
pub(crate) fn section_divider(k: &Kit) -> El {
    el().key("divider").w(1.0).h(14.0).mx(4.0).fill(k.c.border_muted).self_center().a11y_hidden()
}

/// Builds a decorative leading icon inside the field box.
pub(crate) fn leading_icon(k: &Kit, glyph: &'static Icon, size: f32) -> El {
    el().key("leading").center().child(icon(glyph, size).color(k.c.icon_muted)).a11y_hidden()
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
    let hint = if red { c.danger.fg } else { c.text_faint };
    let style = style.unwrap_or(k.ty.ui_compact);
    let m = k.field_metrics();
    let base = if large { m.large_height } else { m.height };
    let h = height.map_or_else(|| base.max(style.line_px() + 12.0), |h| h.max(style.line_px()));
    (style, h, ink, hint)
}
