//! Themeable ANSI colour palette and SGR style-to-[`Span`] resolution.

use std::hash::{Hash, Hasher};

use rune::color::srgb_decode;
use rune::{Color, Span, oklch, oklch_mapped};

use super::AnsiRun;
use crate::tokens::legible::{legible_on_all, opaque_over};
use crate::{Kit, TextRole};

/// Default bold font weight matching [`Span::bold`].
pub(super) const DEFAULT_BOLD_WEIGHT: f32 = 600.0;

/// Clamps an explicit bold weight to `100.0..=900.0`, falling back to [`DEFAULT_BOLD_WEIGHT`] for
/// non-finite values.
#[inline]
pub(super) fn clamp_bold_weight(weight: f32) -> f32 {
    if weight.is_finite() { weight.clamp(100.0, 900.0) } else { DEFAULT_BOLD_WEIGHT }
}

/// Resolves a view's bold weight: honors an explicit finite override directly (clamped to
/// `100.0..=900.0`, including weights below `600.0`), else defaults to `600.0.max(base_weight)`.
#[inline]
pub(super) fn resolve_bold_weight(explicit: Option<f32>, base_weight: f32) -> f32 {
    match explicit {
        Some(w) if w.is_finite() => w.clamp(100.0, 900.0),
        _ => DEFAULT_BOLD_WEIGHT.max(base_weight),
    }
}

/// Default foreground opacity multiplier for dim/faint (`SGR 2`) text.
pub(super) const DEFAULT_DIM_ALPHA: f32 = 0.62;

/// An ANSI SGR colour before palette resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnsiColor {
    /// Standard 16-colour (`0..=15`) or xterm 256-colour (`16..=255`) palette index.
    Indexed(u8),
    /// 24-bit sRGB truecolor (`38;2;r;g;b` / `48;2;r;g;b`).
    Rgb(u8, u8, u8),
}

/// Underline decoration variant produced by SGR `4`, `4:x`, `21`, and `24`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnsiUnderline {
    #[default]
    None,
    /// Single underline (`SGR 4` / `4:1`, plus curly/dotted/dashed fallbacks `4:3..=4:5`).
    Single,
    /// Double underline (`SGR 21` / `4:2`).
    Double,
}

/// Active ANSI SGR attributes tracked across chunks and line breaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AnsiStyle {
    pub fg: Option<AnsiColor>,
    pub bg: Option<AnsiColor>,
    pub underline_color: Option<AnsiColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: AnsiUnderline,
    pub overline: bool,
    pub strikethrough: bool,
    pub inverse: bool,
    pub hidden: bool,
}

impl AnsiStyle {
    /// Returns `true` when no SGR attributes are active (plain unstyled text).
    #[inline]
    pub const fn is_default(&self) -> bool {
        self.fg.is_none()
            && self.bg.is_none()
            && self.underline_color.is_none()
            && !self.bold
            && !self.dim
            && !self.italic
            && matches!(self.underline, AnsiUnderline::None)
            && !self.overline
            && !self.strikethrough
            && !self.inverse
            && !self.hidden
    }
}

/// Resolved Rune [`Span`]s and text decoration ranges for an [`AnsiLine`](super::AnsiLine) or
/// [`AnsiLog`](super::AnsiLog).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnsiResolved {
    /// Styled byte spans ready for [`rune::rich`] or [`rune::El::spans`].
    pub spans: Vec<Span>,
    /// Strikethrough ranges `(start, end, color)` for [`rune::El::strikes`].
    pub strikes: Vec<(usize, usize, Option<Color>)>,
    /// Overline ranges `(start, end, color)` for [`rune::El::overlines`].
    pub overlines: Vec<(usize, usize, Option<Color>)>,
    /// Double-underline ranges `(start, end, color)` for [`rune::El::double_underlines`].
    pub double_underlines: Vec<(usize, usize, Option<Color>)>,
}

impl AnsiResolved {
    /// Returns `true` when there are no spans and no line decorations.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
            && self.strikes.is_empty()
            && self.overlines.is_empty()
            && self.double_underlines.is_empty()
    }

    /// Total number of resolved style and decoration entries across `spans`, `strikes`,
    /// `overlines`, and `double_underlines`.
    #[inline]
    pub fn entry_count(&self) -> usize {
        self.spans.len()
            + self.strikes.len()
            + self.overlines.len()
            + self.double_underlines.len()
    }
}

/// Themeable 16-colour ANSI palette plus defaults used when resolving SGR styles to linear
/// [`Color`]s.
///
/// Indices `0..8` hold the standard colours (black, red, green, yellow, blue, magenta, cyan,
/// white); indices `8..16` hold their bright counterparts. Indices `16..=255` use the standard
/// xterm 6x6x6 colour cube and 24-step greyscale ramp, and 24-bit RGB colours decode from sRGB
/// into Rune's linear sRGB [`Color`] space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnsiPalette {
    /// Standard (`0..8`) and bright (`8..16`) ANSI palette colours.
    pub colors: [Color; 16],
    /// Default foreground ink (used for `SGR 7` inverse swaps, `SGR 2` dim, and default underlines).
    pub default_fg: Color,
    /// Default background surface (used for `SGR 7` inverse swaps).
    pub default_bg: Color,
    /// Opacity multiplier applied to foreground colours under `SGR 2` (dim/faint). Clamped to
    /// `0.0..=1.0` when resolving.
    pub dim_alpha: f32,
}

impl Hash for AnsiPalette {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.colors.hash(state);
        self.default_fg.hash(state);
        self.default_bg.hash(state);
        f32_hash_bits(self.dim_alpha).hash(state);
    }
}

impl AnsiPalette {
    /// Derives a light- or dark-aware ANSI 16-colour palette from `k`'s semantic tokens, holding
    /// chromatic colours to `k`'s text contrast floor across its surfaces.
    pub fn from_kit(k: &Kit) -> Self {
        let c = &k.c;
        let bg = opaque_over(c.bg_base, c.page);
        let default_fg = k.role_color(TextRole::Code);
        let text_l = c.text_base.to_oklab()[0];
        let (l, chroma) = if k.dark {
            ((text_l - 0.14).clamp(0.64, 0.84), 0.13)
        } else {
            ((text_l + 0.28).clamp(0.40, 0.54), 0.14)
        };

        let floor = k.text_floor();
        let surfaces = k.text_surfaces();
        let fix = |col: Color| legible_on_all(opaque_over(col, bg), &surfaces, floor);

        let red = fix(c.danger.fg);
        let green = fix(c.success.fg);
        let yellow = fix(c.warning.fg);
        let blue = fix(c.info.fg);
        let magenta = fix(oklch(l, chroma, 320.0));
        let cyan = fix(oklch(l, chroma, 195.0));

        let brighten = |col: Color| -> Color {
            let [ol, oa, ob, _] = col.to_oklab();
            let ch = (oa * oa + ob * ob).sqrt();
            let hue = ob.atan2(oa).to_degrees();
            let (nl, nc) = if k.dark {
                ((ol + 0.08).clamp(0.68, 0.92), (ch * 1.18).min(0.24))
            } else {
                ((ol - 0.06).clamp(0.30, 0.52), (ch * 1.18).min(0.24))
            };
            fix(oklch_mapped(nl, nc, hue))
        };

        let (black, white, bright_white) = if k.dark {
            (
                opaque_over(c.bg_deep, bg),
                opaque_over(c.text_base, bg),
                opaque_over(c.text_strong, bg).mix(c.white, 0.35),
            )
        } else {
            (opaque_over(c.text_strong, bg), opaque_over(c.layer_03, bg), c.white)
        };
        let bright_black = opaque_over(c.text_muted, bg);

        let colors = [
            black,
            red,
            green,
            yellow,
            blue,
            magenta,
            cyan,
            white,
            bright_black,
            brighten(red),
            brighten(green),
            brighten(yellow),
            brighten(blue),
            brighten(magenta),
            brighten(cyan),
            bright_white,
        ];

        Self { colors, default_fg, default_bg: bg, dim_alpha: DEFAULT_DIM_ALPHA }
    }

    /// Convenience palette built from [`Kit::neutral`].
    pub fn neutral(dark: bool) -> Self {
        Self::from_kit(&Kit::neutral(dark))
    }

    /// Overrides one standard or bright ANSI colour slot (`0..16`). Out-of-range indices are ignored.
    pub fn with_color(mut self, index: u8, color: Color) -> Self {
        if let Some(slot) = self.colors.get_mut(usize::from(index)) {
            *slot = color;
        }
        self
    }

    /// Replaces all 16 standard/bright palette slots.
    pub fn with_colors(mut self, colors: [Color; 16]) -> Self {
        self.colors = colors;
        self
    }

    /// Overrides the default foreground ink used for inverse video, dim text, and underlines.
    pub fn with_default_fg(mut self, color: Color) -> Self {
        self.default_fg = color;
        self
    }

    /// Overrides the default background surface used for inverse video swaps.
    pub fn with_default_bg(mut self, color: Color) -> Self {
        self.default_bg = color;
        self
    }

    /// Overrides the `SGR 2` dim/faint foreground opacity multiplier (clamped to `0.0..=1.0`;
    /// non-finite values keep the current multiplier).
    pub fn with_dim_alpha(mut self, alpha: f32) -> Self {
        if alpha.is_finite() {
            self.dim_alpha = alpha.clamp(0.0, 1.0);
        }
        self
    }

    /// Resolves any [`AnsiColor`] to a linear sRGB [`Color`].
    #[inline]
    pub fn resolve(&self, color: AnsiColor) -> Color {
        match color {
            AnsiColor::Indexed(idx) => self.resolve_index(idx),
            AnsiColor::Rgb(r, g, b) => srgb_u8_to_color(r, g, b),
        }
    }

    /// Resolves an xterm 0..=255 palette index to a linear sRGB [`Color`].
    #[inline]
    pub fn resolve_index(&self, index: u8) -> Color {
        if let Some(&c) = self.colors.get(usize::from(index)) {
            return c;
        }
        let (r, g, b) = xterm_rgb_extended(index);
        srgb_u8_to_color(r, g, b)
    }

    /// Returns the sRGB `(r, g, b)` triplet for an extended xterm index (`16..=255`), or `None` for
    /// theme-defined indices `0..=15`.
    #[inline]
    pub const fn xterm_rgb(index: u8) -> Option<(u8, u8, u8)> {
        if index < 16 { None } else { Some(xterm_rgb_extended(index)) }
    }

    /// Appends the resolved [`Span`] and decoration entries for `run` (shifted by `byte_offset`)
    /// into `out`, capping total appended entries against `remaining` when `Some`.
    pub(super) fn push_run_bounded(
        &self,
        run: &AnsiRun,
        byte_offset: usize,
        bold_weight: f32,
        remaining: &mut Option<usize>,
        out: &mut AnsiResolved,
    ) {
        if *remaining == Some(0) || run.start >= run.end || run.style.is_default() {
            return;
        }
        let start = run.start.saturating_add(byte_offset);
        let end = run.end.saturating_add(byte_offset);
        let st = run.style;
        let bold_weight = clamp_bold_weight(bold_weight);

        let raw_fg = st.fg.map(|c| self.resolve(c));
        let raw_bg = st.bg.map(|c| self.resolve(c));
        let (mut eff_fg, eff_bg) = if st.inverse {
            (Some(raw_bg.unwrap_or(self.default_bg)), Some(raw_fg.unwrap_or(self.default_fg)))
        } else {
            (raw_fg, raw_bg)
        };

        if st.dim {
            let factor = if self.dim_alpha.is_finite() { self.dim_alpha.clamp(0.0, 1.0) } else { DEFAULT_DIM_ALPHA };
            let base = eff_fg.unwrap_or(self.default_fg);
            eff_fg = Some(base.alpha(base.a * factor));
        }
        if st.hidden {
            eff_fg = Some(Color::TRANSPARENT);
        }

        let mut span = Span::new(start, end);
        let mut has_span = false;
        if let Some(fg) = eff_fg {
            span = span.color(fg);
            has_span = true;
        }
        if let Some(bg) = eff_bg {
            span = span.bg(bg, 0.0);
            has_span = true;
        }
        if st.bold {
            span = span.weight(bold_weight);
            has_span = true;
        }
        if st.italic {
            span = span.italic();
            has_span = true;
        }

        let ul_color = st.underline_color.map(|c| self.resolve(c));
        if matches!(st.underline, AnsiUnderline::Single) {
            span = span.underline(ul_color.or(eff_fg).unwrap_or(self.default_fg));
            has_span = true;
        }

        let take_slot = |rem: &mut Option<usize>| match rem {
            None => true,
            Some(0) => false,
            Some(n) => {
                *n -= 1;
                true
            }
        };

        if has_span && take_slot(remaining) {
            out.spans.push(span);
        }
        if matches!(st.underline, AnsiUnderline::Double) && take_slot(remaining) {
            out.double_underlines.push((start, end, ul_color.or(eff_fg)));
        }
        if st.strikethrough && take_slot(remaining) {
            out.strikes.push((start, end, eff_fg));
        }
        if st.overline && take_slot(remaining) {
            out.overlines.push((start, end, eff_fg));
        }
    }
}

/// Converts an extended xterm palette index (`16..=255`) to its sRGB `(r, g, b)` byte triplet.
#[inline]
const fn xterm_rgb_extended(index: u8) -> (u8, u8, u8) {
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if index >= 232 {
        let v = 8 + (index - 232) * 10;
        (v, v, v)
    } else {
        let v = index - 16;
        let r = v / 36;
        let g = (v / 6) % 6;
        let b = v % 6;
        (CUBE[r as usize], CUBE[g as usize], CUBE[b as usize])
    }
}

/// Decodes 8-bit sRGB channels into Rune's linear sRGB [`Color`].
#[inline]
pub(super) fn srgb_u8_to_color(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_decode(f32::from(r) / 255.0),
        g: srgb_decode(f32::from(g) / 255.0),
        b: srgb_decode(f32::from(b) / 255.0),
        a: 1.0,
    }
}

/// Normalizes `-0.0` to `0.0` and all NaNs to canonical `f32::NAN` bits for hashing.
#[inline]
pub(super) fn f32_hash_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}