//! Derives a higher-contrast [`Kit`] for [`rune::Cx::system_increased_contrast`] and holds text
//! tokens and [`TextRole`] colours to WCAG contrast floors across multiple surfaces at once.

use rune::Color;

use super::kit::{Kit, TextRole};
use super::legible::{legible_on_all, opaque_over, worst_contrast};
use super::palette::{contrast, tint};

/// Fraction muted and faint text/icons move toward their base ink.
const INK_MIX: f32 = 0.5;
/// Fraction borders move toward `text_base` (which also raises translucent border alpha).
const BORDER_MIX: f32 = 1.0 / 3.0;

/// Default WCAG AA contrast floors `(body, faint)`.
const DEFAULT_FLOORS: (f32, f32) = (4.5, 3.0);
/// Elevated contrast floors `(body, faint)` used on [`Kit::increased_contrast`] kits.
const INCREASED_FLOORS: (f32, f32) = (7.0, 4.5);
/// Multiplier applied to diff change-tint weights under [`Kit::increased_contrast`] so tinted
/// rows and word highlights read more distinctly while leaving room for `7.0:1` foreground text.
const INCREASED_TINT_SCALE: f32 = 1.6;
/// Safety headroom above [`Kit::text_floor`] when capping change tints so
/// [`legible`](crate::legible) (which targets `1.01 * floor`) always clears the floor.
const TINT_FLOOR_HEADROOM: f32 = 1.02;

/// A text colour on a [`Kit`] that reads under its contrast floor on one of the evaluated
/// surfaces, returned by [`Kit::text_short_of_floor`] and [`Kit::text_short_of_floor_on`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextShortfall {
    /// The token (`"text_strong"`, `"text_base"`, `"text_weak"`, `"text_muted"`, `"text_accent"`,
    /// `"text_faint"`) or [`TextRole::name`].
    pub name: &'static str,
    /// Its colour.
    pub color: Color,
    /// Its lowest WCAG contrast ratio across the evaluated surfaces.
    pub lowest: f32,
    /// The contrast floor it is held to (`4.5`/`3.0`, or `7.0`/`4.5` after
    /// [`Kit::increased_contrast`]).
    pub floor: f32,
}

impl Kit {
    /// Returns a kit adapted for systems requesting higher contrast (macOS and iOS Increase
    /// Contrast, Windows Contrast Themes, Linux portal `contrast`, web `prefers-contrast: more`;
    /// see [`rune::Cx::system_increased_contrast`]).
    ///
    /// - `text_muted`, `text_faint`, and any explicit `roles.meta` override move halfway toward
    ///   `text_base` (an unset `roles.meta` follows the lifted `text_muted`).
    /// - `icon_muted` and `icon_faint` move halfway toward `icon_base`.
    /// - `border_muted`, `border_weak`, `border_base`, and `border_strong` move a third of the
    ///   way toward `text_base`, which also makes translucent borders more opaque.
    /// - `text_base`, `icon_base`, backgrounds, accents, and other `roles` overrides stay
    ///   unchanged.
    /// - Marks the returned kit as increased-contrast so [`Kit::legible_text`],
    ///   [`Kit::text_short_of_floor`], and [`crate::syntax::SyntaxTheme::from_kit`] hold text to
    ///   `7.0:1` (`4.5:1` for `text_faint`) instead of `4.5:1` (`3.0:1`).
    ///
    /// Apps opt in explicitly (for example,
    /// `if cx.system_increased_contrast() { kit.increased_contrast() } else { kit }`) so existing
    /// output does not shift automatically.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Kit;
    ///
    /// let base = Kit::neutral(true);
    /// let high = base.increased_contrast();
    /// assert_eq!(high.c.text_base, base.c.text_base);
    /// assert_eq!(high.c.bg_base, base.c.bg_base);
    /// assert_ne!(high.c.text_muted, base.c.text_muted);
    /// ```
    pub fn increased_contrast(&self) -> Kit {
        let mut k = self.clone();
        k.metrics.increased_contrast = true;
        let c = &mut k.c;
        c.text_muted = c.text_muted.mix(c.text_base, INK_MIX);
        c.text_faint = c.text_faint.mix(c.text_base, INK_MIX);
        c.icon_muted = c.icon_muted.mix(c.icon_base, INK_MIX);
        c.icon_faint = c.icon_faint.mix(c.icon_base, INK_MIX);
        c.border_muted = c.border_muted.mix(c.text_base, BORDER_MIX);
        c.border_weak = c.border_weak.mix(c.text_base, BORDER_MIX);
        c.border_base = c.border_base.mix(c.text_base, BORDER_MIX);
        c.border_strong = c.border_strong.mix(c.text_base, BORDER_MIX);
        if let Some(meta) = k.roles.meta {
            k.roles.meta = Some(meta.mix(k.c.text_base, INK_MIX));
        }
        k
    }

    /// The primary surfaces body and secondary text sit on: `[bg_base, bg_deep, layer_01]`.
    pub fn text_surfaces(&self) -> [Color; 3] {
        [self.c.bg_base, self.c.bg_deep, self.c.layer_01]
    }

    /// Returns a copy of `self` whose text colours are held to the kit's WCAG contrast floor on
    /// [`Self::text_surfaces`] (`bg_base`, `bg_deep`, and `layer_01`) at once: `text_strong`,
    /// `text_base`, `text_weak`, `text_muted`, `text_accent`, and every [`TextRole`] at `4.5:1`,
    /// and `text_faint` at `3.0:1` (`7.0:1` and `4.5:1` on a kit returned by
    /// [`Self::increased_contrast`]).
    ///
    /// A colour that already reads at its floor on every surface is left untouched. One that falls
    /// short becomes opaque and moves in OKLab along its hue toward black or white
    /// ([`legible_on_all`](crate::legible_on_all)). When surfaces mix light and dark too far apart
    /// for any colour to reach the floor everywhere, the colour gets the highest worst-case
    /// contrast reachable and [`Self::text_short_of_floor`] names it. Unset `meta`, `link`, and
    /// `code` role overrides stay `None` so they continue inheriting from `text_muted`,
    /// `text_accent`, and `text_base` (and inline code inherits surrounding text); unset `added`,
    /// `removed`, and `error` overrides are populated only when their fallback status token falls
    /// short. Icons, borders, fills, and ink drawn on dedicated fills (`text_inverse`,
    /// `text_contrast`) are left alone.
    ///
    /// Call it after overriding colours, and after [`Self::increased_contrast`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::color::hex;
    /// use rune_kit::Kit;
    ///
    /// let mut kit = Kit::neutral(false);
    /// kit.c.text_base = hex("#9a9a9a").unwrap();
    /// kit.roles.link = Some(hex("#7aa7ff").unwrap());
    /// let held = kit.legible_text();
    /// assert_ne!(held.c.text_base, hex("#9a9a9a").unwrap());
    /// assert!(held.text_short_of_floor().is_empty());
    /// ```
    pub fn legible_text(&self) -> Kit {
        self.legible_text_on(&self.text_surfaces())
    }

    /// [`Self::legible_text`] evaluated against an explicit slice of surfaces (for example,
    /// including elevated `layer_02`–`layer_04` fills or a custom sidebar surface). Translucent
    /// surfaces after `fills[0]` are composited over `fills[0]`. An empty slice returns a clone
    /// unchanged.
    pub fn legible_text_on(&self, fills: &[Color]) -> Kit {
        let mut k = self.clone();
        if fills.is_empty() {
            return k;
        }
        let (body, faint) = k.text_floors();
        let c = &mut k.c;
        for token in [
            &mut c.text_strong,
            &mut c.text_base,
            &mut c.text_weak,
            &mut c.text_muted,
            &mut c.text_accent,
        ] {
            *token = legible_on_all(*token, fills, body);
        }
        c.text_faint = legible_on_all(c.text_faint, fills, faint);
        for role in TextRole::ALL {
            match k.roles.get(role) {
                Some(color) => {
                    k.roles = k.roles.with(role, legible_on_all(color, fills, body));
                }
                None if matches!(role, TextRole::Added | TextRole::Removed | TextRole::Error) => {
                    let resolved = k.role_color(role);
                    let held = legible_on_all(resolved, fills, body);
                    if held != resolved {
                        k.roles = k.roles.with(role, held);
                    }
                }
                None => {}
            }
        }
        k
    }

    /// Lists the text colours held by [`Self::legible_text`] that currently read under their floor
    /// on `bg_base`, `bg_deep`, or `layer_01`, in deterministic token-then-role order. After
    /// `legible_text()`, an entry remains only when no single colour can reach the floor on all
    /// surfaces simultaneously.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::color::hex;
    /// use rune_kit::Kit;
    ///
    /// let mut kit = Kit::neutral(true);
    /// kit.c.bg_base = hex("#1e1e1e").unwrap();
    /// kit.c.layer_01 = hex("#f0f0f0").unwrap();
    /// let short = kit.legible_text().text_short_of_floor();
    /// assert!(short.iter().any(|s| s.name == "text_base" && s.lowest < s.floor));
    /// ```
    pub fn text_short_of_floor(&self) -> Vec<TextShortfall> {
        self.text_short_of_floor_on(&self.text_surfaces())
    }

    /// [`Self::text_short_of_floor`] evaluated against an explicit slice of surfaces. Translucent
    /// surfaces after `fills[0]` are composited over `fills[0]`. An empty slice yields an empty
    /// list.
    pub fn text_short_of_floor_on(&self, fills: &[Color]) -> Vec<TextShortfall> {
        if fills.is_empty() {
            return Vec::new();
        }
        let (body, faint) = self.text_floors();
        let c = &self.c;
        let tokens = [
            ("text_strong", c.text_strong, body),
            ("text_base", c.text_base, body),
            ("text_weak", c.text_weak, body),
            ("text_muted", c.text_muted, body),
            ("text_accent", c.text_accent, body),
            ("text_faint", c.text_faint, faint),
        ];
        let roles = TextRole::ALL.map(|role| (role.name(), self.role_color(role), body));
        tokens
            .into_iter()
            .chain(roles)
            .filter_map(|(name, color, floor)| {
                let lowest = worst_contrast(color, fills);
                (lowest < floor).then_some(TextShortfall { name, color, lowest, floor })
            })
            .collect()
    }

    pub(crate) fn text_floors(&self) -> (f32, f32) {
        if self.metrics.increased_contrast { INCREASED_FLOORS } else { DEFAULT_FLOORS }
    }

    pub(crate) fn text_floor(&self) -> f32 {
        self.text_floors().0
    }

    /// Placeholder / hint colour for form fields ([`crate::TextInput`], [`crate::TextArea`],
    /// [`crate::NumberField`], [`crate::Select`], [`crate::TimeField`], [`crate::DateField`],
    /// [`crate::DateTimeField`], [`crate::ShortcutRecorder`], and [`crate::CodeEditor`]).
    ///
    /// At normal contrast (`!self.is_increased_contrast()`), returns the authored `c.text_faint`
    /// verbatim without mutating theme tokens. Callers that want opt-in contrast auditing or
    /// adjustment at normal contrast can use [`Self::text_short_of_floor`],
    /// [`Self::legible_text`], or [`legible_on_all`] directly.
    ///
    /// Under OS Increased Contrast ([`Self::increased_contrast`], where
    /// [`Self::is_increased_contrast`] is `true`), keeps `c.text_faint` when it already meets
    /// the kit's `7.0:1` body-text contrast floor against both `c.bg_base` (boxed fields) and
    /// `c.page` (plain fields) in both linear-light and sRGB blending; otherwise lifts
    /// `c.text_faint` in OKLab along its hue via [`legible_on_all`] to clear that floor.
    pub fn field_placeholder_color(&self) -> Color {
        let fg = self.c.text_faint;
        if !self.is_increased_contrast() {
            return fg;
        }
        let fg_clean = Color {
            a: if fg.a.is_finite() { fg.a.clamp(0.0, 1.0) } else { 0.0 },
            ..fg
        };
        let base = Color { a: 1.0, ..self.c.bg_base };
        let surfaces = [base, opaque_over(self.c.page, base)];
        let floor = self.text_floor();
        let passes_srgb = surfaces.iter().all(|&bg| {
            let blended = rune::theme::with_blend(true, || crate::over(fg_clean, bg));
            contrast(blended, bg) >= floor
        });
        if passes_srgb && worst_contrast(fg_clean, &surfaces) >= floor {
            return fg;
        }
        let seed = if passes_srgb {
            fg_clean
        } else {
            rune::theme::with_blend(true, || crate::over(fg_clean, base))
        };
        legible_on_all(seed, &surfaces, floor)
    }

    /// Tints `base` `amount` of the way toward `hue` in OKLab as an opaque fill (compositing
    /// translucent inputs over `bg_base` so tinted rows never depend on the window's blend mode).
    ///
    /// Under [`Self::increased_contrast`], draws the tint further toward `hue` (`1.6×`, clamped
    /// to `[0, 1]`). Whenever pulling toward `hue` would leave black/white text unable to reach
    /// [`Self::text_floor`] (`4.5:1` normal, `7.0:1` under Increase Contrast), caps the mix
    /// weight at the highest value where foreground text still clears the floor cleanly.
    pub(crate) fn change_tint(&self, base: Color, hue: Color, amount: f32) -> Color {
        let base_bg = Color { a: 1.0, ..self.c.bg_base };
        let base = opaque_over(base, base_bg);
        let hue = opaque_over(hue, base);
        let amount = if amount.is_finite() { amount.clamp(0.0, 1.0) } else { 0.0 };
        let target = if self.is_increased_contrast() {
            (amount * INCREASED_TINT_SCALE).clamp(0.0, 1.0)
        } else {
            amount
        };
        let needed = self.text_floor() * TINT_FLOOR_HEADROOM;
        let pole = if contrast(Color::WHITE, base) >= contrast(Color::BLACK, base) {
            Color::WHITE
        } else {
            Color::BLACK
        };
        let full = tint(base, hue, target);
        if contrast(pole, full) >= needed {
            return full;
        }
        let base_c = contrast(pole, base);
        if base_c < needed {
            return if contrast(pole, full) >= base_c { full } else { base };
        }
        let (mut lo, mut hi) = (0.0_f32, target);
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if contrast(pole, tint(base, hue, mid)) >= needed {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        tint(base, hue, lo)
    }

    /// Whether this kit was derived with [`Kit::increased_contrast`].
    #[inline]
    pub fn is_increased_contrast(&self) -> bool {
        self.metrics.increased_contrast
    }
}

#[cfg(test)]
#[path = "contrast_tests.rs"]
mod tests;
