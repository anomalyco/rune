//! How Rune draws [`El::help`](crate::El::help) tooltips: the system look by default, or an
//! app's own ([`Cx::help_look`](crate::Cx::help_look)), as a web page styles its tooltips.
use crate::el::Shadow;
use crate::{Color, TextStyle};

/// The most box shadows a tooltip draws.
const SHADOWS: usize = 4;

/// A tooltip's surface, type, placement and timing. [`HelpLook::system`] is Rune's own look;
/// each builder overrides one thing, e.g. a design system's compact tooltip:
/// `HelpLook::system(dark).fill(layer).ink(text).radius(4.0).padding(6.0, 5.0).font(small).gap(4.0).delay(0.4)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HelpLook {
    #[doc(hidden)] pub fill: Color,
    pub ink: Color,
    #[doc(hidden)] pub ring: Option<(f32, Color)>,
    pub radius: f32,
    #[doc(hidden)] pub padding: [f32; 2],
    pub font: TextStyle,
    #[doc(hidden)] pub max_w: Option<f32>,
    /// Points between the element and a tooltip under it, and over it.
    #[doc(hidden)] pub gap: [f32; 2],
    /// The tooltip keeps this far inside the window.
    #[doc(hidden)] pub margin: f32,
    /// `None`: the runtime's `help_delay`.
    #[doc(hidden)] pub delay: Option<f64>,
    pub skip: f64,
    /// The keyboard focusing a help element shows its tooltip at once (`HelpLook::on_focus`).
    #[doc(hidden)] pub on_focus: bool,
    /// Seconds the tooltip fades in and out (`HelpLook::fade`); 0 shows or hides at once.
    #[doc(hidden)] pub fade: [f64; 2],
    /// The scale it fades in from and out to.
    #[doc(hidden)] pub fade_scale: f32,
    pub shadows: [Option<Shadow>; SHADOWS],
    /// [`El::help_keys`](crate::El::help_keys)' keycaps.
    #[doc(hidden)] pub key: KeyCap,
    /// Points between two rows ([`El::help_row`](crate::El::help_row)).
    #[doc(hidden)] pub row_gap: f32,
    /// The line of text the tooltip sits on (`HelpLook::sit_on_line`).
    #[doc(hidden)] pub line: Option<TextStyle>,
    /// Default side of the element the tooltip opens on (`HelpLook::side`).
    #[doc(hidden)] pub side: crate::Side,
    /// Height in points of the pointer triangle facing the element (`HelpLook::arrow`); 0 draws none.
    #[doc(hidden)] pub arrow: f32,
}

/// Function mapping a keycap label to an icon (`HelpLook::keycap_icon`), wrapped so
/// `HelpLook` keeps `Copy`, `Debug`, and `PartialEq`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct KeyIconFn(#[doc(hidden)] pub fn(&str) -> Option<&'static crate::Icon>);

impl KeyIconFn {
    #[inline]
    #[doc(hidden)] pub fn call(self, label: &str) -> Option<&'static crate::Icon> { (self.0)(label) }
}

impl std::fmt::Debug for KeyIconFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyIconFn({:#x})", self.0 as usize)
    }
}

impl PartialEq for KeyIconFn {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.0, other.0)
    }
}

/// How a tooltip draws its keycaps.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct KeyCap {
    pub fill: Color,
    #[doc(hidden)] pub ink: Color,
    pub font: TextStyle,
    #[doc(hidden)] pub height: f32,
    pub pad_x: f32,
    #[doc(hidden)] pub radius: f32,
    /// Points between two keycaps.
    #[doc(hidden)] pub gap: f32,
    /// Points between the text and the first keycap.
    #[doc(hidden)] pub lead: f32,
    pub upper: bool,
    #[doc(hidden)] pub icon: Option<KeyIconFn>,
    pub icon_size: Option<f32>,
}

impl HelpLook {
    /// Rune's own tooltip for a light or dark window: a pale or dark grey card with a hairline
    /// edge, 12 pt text, under its element 6 pt clear (over it 4 pt clear), after the
    /// runtime's `help_delay`.
    pub fn system(dark: bool) -> HelpLook {
        let grey = |v: f32| {
            let c = crate::color::srgb_decode(v);
            Color { r: c, g: c, b: c, a: 1.0 }
        };
        let (fill, ink, edge) = if dark {
            (grey(0.17), grey(0.93), Color::WHITE.alpha(0.14))
        } else {
            (grey(0.98), grey(0.11), Color::BLACK.alpha(0.16))
        };
        HelpLook {
            fill,
            ink,
            ring: Some((1.0, edge)),
            radius: 5.0,
            padding: [7.0, 4.0],
            font: TextStyle::new(12.0, 400.0).lh(16.0),
            max_w: Some(300.0),
            gap: [6.0, 4.0],
            margin: 4.0,
            delay: None,
            skip: 0.0,
            on_focus: false,
            fade: [0.0; 2],
            fade_scale: 1.0,
            shadows: [None; SHADOWS],
            key: KeyCap {
                fill: ink.alpha(0.08),
                ink: ink.alpha(0.7),
                font: TextStyle::new(11.0, 500.0).lh(11.0),
                height: 16.0,
                pad_x: 4.0,
                radius: 3.0,
                gap: 2.0,
                lead: 6.0,
                upper: false,
                icon: None,
                icon_size: None,
            },
            row_gap: 4.0,
            line: None,
            side: crate::Side::Bottom,
            arrow: 0.0,
        }
    }
    /// The tooltip sits on a line of `strut` text, as a web tooltip that is `display:
    /// inline-flex` inside its positioner's block does: under its element it drops until its
    /// first row's baseline meets the line's, never rising; over its element its bottom stays
    /// where it was. `@opencode/ui`'s tooltip (`tooltip.css`) on a 13/24 line drops 2 pt with
    /// text alone and 1 pt beside 14 pt keycaps.
    pub fn sit_on_line(mut self, strut: TextStyle) -> Self {
        self.line = Some(strut);
        self
    }
    /// Points between two rows of a tooltip with [`El::help_row`](crate::El::help_row)s.
    pub fn row_gap(mut self, gap: f32) -> Self {
        self.row_gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };
        self
    }
    /// Keycaps ([`El::help_keys`](crate::El::help_keys)) on `fill`, their labels in `font` and
    /// `ink`, uppercased when `upper`.
    pub fn keycaps(mut self, fill: Color, ink: Color, font: TextStyle, upper: bool) -> Self {
        self.key = KeyCap { fill, ink, font, upper, ..self.key };
        self
    }
    /// A keycap's height, inner padding either side (its least width is its height) and corner
    /// radius, `gap` points between two and `lead` points after the text.
    pub fn keycap_shape(mut self, height: f32, pad_x: f32, radius: f32, gap: f32, lead: f32) -> Self {
        self.key = KeyCap { height: height.max(0.0), pad_x: pad_x.max(0.0), radius: radius.max(0.0), gap: gap.max(0.0), lead: lead.max(0.0), ..self.key };
        self
    }
    /// Maps a keycap's authored label (before `upper` uppercasing) to an [`Icon`](crate::Icon)
    /// drawn inside that keycap in place of text. Per-key icons set via
    /// [`HelpKey::icon`](crate::HelpKey::icon) take precedence over this resolver. Pass
    /// [`HelpKey::modifier_icon`](crate::HelpKey::modifier_icon) to draw `⌘`, `⇧`, `⌥`, and `⌃`
    /// with Rune's built-in vector icons.
    pub fn keycap_icon(mut self, f: fn(&str) -> Option<&'static crate::Icon>) -> Self {
        crate::el::used::mark_icon();
        self.key.icon = Some(KeyIconFn(f));
        self
    }
    /// Default icon side in points for icon keycaps in this tooltip look; `0.0` resets to the
    /// default (`font.size.min(height)`). Overridden per key by
    /// [`HelpKey::size`](crate::HelpKey::size).
    pub fn keycap_icon_size(mut self, size: f32) -> Self {
        self.key.icon_size = (size.is_finite() && size > 0.0).then_some(size);
        self
    }
    pub fn fill(mut self, c: Color) -> Self {
        self.fill = c;
        self
    }
    /// The text colour.
    pub fn ink(mut self, c: Color) -> Self {
        self.ink = c;
        self
    }
    /// A border `width` points wide inside the edge; 0 removes it.
    pub fn ring(mut self, width: f32, c: Color) -> Self {
        self.ring = (width > 0.0 && width.is_finite()).then_some((width, c));
        self
    }
    pub fn radius(mut self, r: f32) -> Self {
        self.radius = r.max(0.0);
        self
    }
    /// Horizontal and vertical padding around the text.
    pub fn padding(mut self, x: f32, y: f32) -> Self {
        self.padding = [x.max(0.0), y.max(0.0)];
        self
    }
    pub fn font(mut self, f: TextStyle) -> Self {
        self.font = f;
        self
    }
    /// The widest the tooltip grows before its text wraps; `None` for the window's width.
    pub fn max_width(mut self, w: Option<f32>) -> Self {
        self.max_w = w.filter(|w| *w > 0.0);
        self
    }
    /// Points between the element and its tooltip, under it or over it (Kobalte's `gutter`).
    pub fn gap(mut self, g: f32) -> Self {
        let g = if g.is_finite() { g } else { 0.0 };
        self.gap = [g, g];
        self
    }
    /// How far the tooltip keeps inside the window's edges (a popper's overflow padding).
    pub fn margin(mut self, m: f32) -> Self {
        self.margin = if m.is_finite() { m.max(0.0) } else { 0.0 };
        self
    }
    /// Seconds the pointer rests on an element before its tooltip shows, in place of the
    /// runtime's `help_delay`. Per-element [`El::help_delay`](crate::El::help_delay) overrides
    /// this. Negative or non-finite values clamp to `0.0`.
    pub fn delay(mut self, secs: f64) -> Self {
        self.delay = Some(if secs.is_finite() && secs > 0.0 { secs } else { 0.0 });
        self
    }
    /// For this long (seconds) after a tooltip hides, the next element's shows at once, as
    /// a web tooltip's `skipDelayDuration` does when the pointer moves along a toolbar.
    pub fn skip_delay(mut self, secs: f64) -> Self {
        self.skip = secs.max(0.0);
        self
    }
    /// The keyboard moving focus onto a help element (a Tab, an arrow) shows its tooltip at once,
    /// with no delay, as a web tooltip opens on `focus`; a press that focuses it doesn't. The
    /// pointer resting on another help element shows that one instead. Off by default.
    pub fn on_focus(mut self, on: bool) -> Self {
        self.on_focus = on;
        self
    }
    /// The tooltip fades in over `enter` seconds (ease-out) and out over `exit` (ease-in),
    /// growing from `scale` and shrinking back to it about the middle of the edge that faces
    /// its element, as a web tooltip's open and close keyframes do. One closing as the next
    /// opens (within the skip delay) fades out under it. 0 shows or hides at once, the
    /// default; reduced motion never fades.
    pub fn fade(mut self, enter: f64, exit: f64, scale: f32) -> Self {
        self.fade = [enter.max(0.0), exit.max(0.0)];
        self.fade_scale = if scale.is_finite() { scale.clamp(0.0, 1.0) } else { 1.0 };
        self
    }
    /// Box-shadow layers, painted in order (the first four); empty for none. Inset shadows
    /// are skipped.
    pub fn shadows(mut self, layers: impl IntoIterator<Item = Shadow>) -> Self {
        self.shadows = [None; SHADOWS];
        for (slot, s) in self.shadows.iter_mut().zip(layers.into_iter().filter(|s| !s.inset)) {
            *slot = Some(s);
        }
        self
    }
    /// Default side of the element the tooltip opens on, flipping to the opposite side when there
    /// is no room (and mirroring `Left` / `Right` in right-to-left layout). Per-element
    /// [`El::help_side`](crate::El::help_side) and [`El::help_above`](crate::El::help_above)
    /// override this. Defaults to [`Side::Bottom`](crate::Side::Bottom).
    ///
    /// ```
    /// use rune::{HelpLook, Side};
    /// let look = HelpLook::system(true).side(Side::Top);
    /// ```
    pub fn side(mut self, side: crate::Side) -> Self {
        self.side = side;
        self
    }
    /// Height in points of the pointer triangle drawn on the tooltip edge facing its element
    /// (base width `2 * size`, clamped inside the flat span between corner radii, offsetting the
    /// tooltip box by `size` so the tip keeps [`HelpLook::gap`] clear of the element). `0.0`
    /// (the default) draws no pointer; negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// use rune::{HelpLook, Side};
    /// let look = HelpLook::system(true).side(Side::Top).arrow(5.0);
    /// ```
    pub fn arrow(mut self, size: f32) -> Self {
        self.arrow = if size.is_finite() { size.max(0.0) } else { 0.0 };
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::srgb_decode;

    fn assert_linear_grey(color: Color, srgb: f32, expected: f32) {
        let decoded = srgb_decode(srgb);
        assert_eq!(color, Color { r: decoded, g: decoded, b: decoded, a: 1.0 });
        assert!(
            (color.r - expected).abs() < 1e-4,
            "sRGB {srgb} decoded to {}, expected ~{expected}",
            color.r
        );
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (la, lb) = (a.luminance(), b.luminance());
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn system_decodes_srgb_greys_to_linear_with_wcag_contrast() {
        let dark = HelpLook::system(true);
        assert_linear_grey(dark.fill, 0.17, 0.0245);
        assert_linear_grey(dark.ink, 0.93, 0.8481);
        assert_eq!(dark.key.fill, dark.ink.alpha(0.08));
        assert_eq!(dark.key.ink, dark.ink.alpha(0.7));
        let dark_ratio = contrast(dark.ink, dark.fill);
        assert!(dark_ratio > 12.0, "expected dark contrast > 12.0, got {dark_ratio:.2}");

        let light = HelpLook::system(false);
        assert_linear_grey(light.fill, 0.98, 0.9551);
        assert_linear_grey(light.ink, 0.11, 0.0116);
        assert_eq!(light.key.fill, light.ink.alpha(0.08));
        assert_eq!(light.key.ink, light.ink.alpha(0.7));
        let light_ratio = contrast(light.ink, light.fill);
        assert!(light_ratio > 16.0, "expected light contrast > 16.0, got {light_ratio:.2}");
    }
}

#[cfg(test)]
mod nan_guard_tests {
    use super::HelpLook;

    #[test]
    fn gap_and_margin_sanitize_non_finite_values() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let look = HelpLook::system(true).gap(bad).margin(bad);
            assert_eq!(look.gap, [0.0, 0.0]);
            assert_eq!(look.margin, 0.0);
        }
        let ok = HelpLook::system(true).gap(-2.0).margin(6.0);
        assert_eq!(ok.gap, [-2.0, -2.0]);
        assert_eq!(ok.margin, 6.0);
    }
}
