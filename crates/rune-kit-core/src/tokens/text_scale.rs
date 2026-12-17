//! Text-size scaling for [`Kit`]: [`Kit::with_text_scale`], [`Kit::text_scale`], [`Kit::text`],
//! [`Kit::text_size`], [`Kit::caption`], and [`TEXT_SCALES`].

use rune::TextStyle;

use super::kit::{Kit, Type};
use super::metrics::{
    BadgeMetrics, ButtonMetrics, BySize, DialogMetrics, FieldMetrics, IconButtonMetrics, KeybindMetrics, Metrics,
    PopoverMetrics, PopupRowMetrics, SegmentedMetrics, SelectMetrics, TextAreaMetrics, non_neg,
};
use crate::ControlSize;

/// The smallest and largest scale factors [`Kit::with_text_scale`] applies (`0.5` to `3.0`).
pub const TEXT_SCALES: (f32, f32) = (0.5, 3.0);

/// Sanitizes a text scale factor: finite positive values clamp to [`TEXT_SCALES`]; non-finite
/// (`NaN`, `±inf`), zero, and negative values fall back to `1.0`.
#[inline]
pub(crate) fn clamp_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(TEXT_SCALES.0, TEXT_SCALES.1)
    } else {
        1.0
    }
}

/// Sanitizes a raw environment text scale without clamping to [`TEXT_SCALES`] (used by
/// [`crate::KitEnv`] so `PartialEq` cache keys never see `NaN` or non-positive values).
#[inline]
pub(crate) fn sanitize_env_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

#[inline]
fn scale_by(v: f32, from: f32, to: f32) -> f32 {
    if v == 0.0 {
        return v;
    }
    ((v as f64) * (to as f64) / (from as f64)) as f32
}

fn scale_style(t: TextStyle, from: f32, to: f32) -> TextStyle {
    TextStyle {
        size: scale_by(t.size, from, to),
        line_height: scale_by(t.line_height, from, to),
        tracking: scale_by(t.tracking, from, to),
        ..t
    }
}

fn by_size<T: Copy>(b: BySize<T>, f: impl Fn(T) -> T) -> BySize<T> {
    BySize {
        mini: f(b.mini),
        small: f(b.small),
        regular: f(b.regular),
        large: f(b.large),
        extra_large: f(b.extra_large),
    }
}

impl Kit {
    /// The active text scale factor for this kit: `1.0` as built by a theme, or the clamped scale
    /// passed to [`Kit::with_text_scale`].
    #[inline]
    pub fn text_scale(&self) -> f32 {
        self.metrics.text_scale.map(clamp_scale).unwrap_or(1.0)
    }

    /// Returns this kit with its type at `scale` times the theme's base size, regardless of any
    /// previous scale applied.
    ///
    /// Positive finite values are clamped to [`TEXT_SCALES`] (`0.5..=3.0`). Non-finite (`NaN`,
    /// `±inf`), zero, and negative values fall back to `1.0`. Passing `1.0` on an unscaled kit
    /// returns an exact clone with zero token or metric changes.
    ///
    /// Scales every [`Type`] style (`size`, `line_height`, `tracking`), the metrics whose size
    /// holds a line of text (buttons, icon buttons, fields, text areas, segmented controls,
    /// disclosure and popup rows, keybinds, dialog title overrides, select chevrons, and popover
    /// widths), and internal single-line kit component heights and text-adjacent glyphs. Padding,
    /// radii, gaps, borders, switch/checkbox/radio indicators, and progress tracks stay unscaled
    /// (except pill radii tied to scaled heights and tree indents aligned with scaled chevrons).
    ///
    /// Overrides already set in [`Kit::metrics`] scale with the rest; configure them before
    /// calling this method.
    ///
    /// Following the system text scale is opt-in — pass
    /// [`Cx::system_text_scale`](rune::Cx::system_text_scale) (or read
    /// [`KitEnv::text_scale`](crate::KitEnv::text_scale) inside [`KitTheme::new`](crate::KitTheme::new)):
    ///
    /// ```
    /// # use rune_kit_core::Kit;
    /// let k = Kit::neutral(true).with_text_scale(1.5);
    /// assert_eq!(k.text_scale(), 1.5);
    /// assert_eq!(k.ty.ui.size, 19.5);
    /// assert_eq!(k.with_text_scale(1.0).ty.ui.size, 13.0);
    /// ```
    pub fn with_text_scale(&self, scale: f32) -> Kit {
        let to = clamp_scale(scale);
        let from = self.text_scale();
        let mut k = self.clone();
        if (to - from).abs() < 1e-6 {
            return k;
        }
        let t = &self.ty;
        k.ty = Type {
            ui: scale_style(t.ui, from, to),
            ui_medium: scale_style(t.ui_medium, from, to),
            ui_compact: scale_style(t.ui_compact, from, to),
            small: scale_style(t.small, from, to),
            small_medium: scale_style(t.small_medium, from, to),
            body: scale_style(t.body, from, to),
            body_medium: scale_style(t.body_medium, from, to),
            text_small: scale_style(t.text_small, from, to),
            text_small_medium: scale_style(t.text_small_medium, from, to),
            text_xsmall: scale_style(t.text_xsmall, from, to),
            text_xsmall_medium: scale_style(t.text_xsmall_medium, from, to),
            mono: scale_style(t.mono, from, to),
        };
        k.metrics = self.scaled_text_metrics(from, to);
        k.metrics.text_scale = if to == 1.0 { None } else { Some(to) };
        k
    }

    fn scaled_text_metrics(&self, from: f32, to: f32) -> Metrics {
        let mut m = self.metrics;
        let b = m.button.unwrap_or_else(|| ButtonMetrics::kit(self));
        m.button = Some(by_size(b, |b| ButtonMetrics {
            height: scale_by(b.height, from, to),
            icon: scale_by(b.icon, from, to),
            ..b
        }));
        let ib = m.icon_button.unwrap_or_else(|| IconButtonMetrics::kit(self));
        m.icon_button = Some(by_size(ib, |b| {
            let old_icon = non_neg(b.icon);
            let old_size = non_neg(b.size);
            let new_icon = scale_by(old_icon, from, to);
            let new_size = ((old_size as f64) + ((new_icon as f64) - (old_icon as f64))) as f32;
            IconButtonMetrics { size: non_neg(new_size), icon: new_icon, ..b }
        }));
        let f = self.raw_field_metrics();
        m.field = Some(FieldMetrics {
            height: scale_by(f.height, from, to),
            large_height: scale_by(f.large_height, from, to),
            ..f
        });
        let a = self.text_area_metrics();
        m.text_area = Some(TextAreaMetrics { style: scale_style(a.style, from, to), ..a });
        m.text_area_min_height = Some(scale_by(self.text_area_min_height(), from, to));
        let g = self.segmented_metrics();
        m.segmented = Some(SegmentedMetrics { height: scale_by(g.height, from, to), ..g });
        m.disclosure_header_height = Some(scale_by(self.disclosure_header_height(), from, to));
        let kb = self.keybind_metrics();
        m.keybind = Some(KeybindMetrics {
            height: scale_by(kb.height, from, to),
            label: scale_style(kb.label, from, to),
            ..kb
        });
        let d = self.dialog_metrics();
        m.dialog = Some(DialogMetrics { title: d.title.map(|t| scale_style(t, from, to)), ..d });
        let r = self.raw_popup_row_metrics();
        m.popup_row = Some(PopupRowMetrics { height: scale_by(r.height, from, to), ..r });
        let sel = self.select_metrics();
        m.select = Some(SelectMetrics {
            chevron: scale_by(sel.chevron, from, to),
            chevron_box: scale_by(sel.chevron_box, from, to),
        });
        let p = self.popover_metrics();
        m.popover = Some(PopoverMetrics {
            min_width: scale_by(p.min_width, from, to),
            max_width: scale_by(p.max_width, from, to),
            ..p
        });
        let bd = self.badge_metrics();
        m.badge = Some(BadgeMetrics { height: scale_by(bd.height, from, to), ..bd });
        m
    }

    /// [`Type::caption`] on a line at this kit's [`Kit::text_scale`]: `small` on a 16-point line
    /// at the theme's base size.
    #[inline]
    pub fn caption(&self) -> TextStyle {
        self.ty.small.lh(self.text_size(16.0))
    }

    /// Grows an icon slot `points` wide by the same delta that the `size` icon button's glyph grew
    /// under [`Kit::with_text_scale`], leaving scale `1.0` untouched even for custom icon-button
    /// tables.
    pub(crate) fn icon_slot(&self, size: ControlSize, points: f32) -> f32 {
        let s = self.text_scale();
        if s == 1.0 {
            return points;
        }
        let icon = self.icon_button_metrics(size).icon as f64;
        ((points as f64) + icon * (1.0 - 1.0 / (s as f64))) as f32
    }

    /// Scales an unscaled `style` (`size`, `line_height`, `tracking`) by this kit's
    /// [`Kit::text_scale`]. Do not pass styles already read from [`Kit::ty`], which are already
    /// scaled.
    #[inline]
    pub fn text(&self, style: TextStyle) -> TextStyle {
        let s = self.text_scale();
        if s == 1.0 { style } else { scale_style(style, 1.0, s) }
    }

    /// Scales an unscaled point dimension that holds or accompanies text (a single-line row
    /// height, a glyph beside a label) by this kit's [`Kit::text_scale`].
    #[inline]
    pub fn text_size(&self, points: f32) -> f32 {
        let s = self.text_scale();
        if s == 1.0 { points } else { points * s }
    }
}

#[cfg(test)]
#[path = "text_scale_tests.rs"]
mod tests;
