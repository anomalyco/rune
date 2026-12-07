//! Derives a higher-contrast [`Kit`] for [`rune::Cx::system_increased_contrast`].

use super::kit::Kit;

/// Fraction muted and faint text/icons move toward their base ink.
const INK_MIX: f32 = 0.5;
/// Fraction borders move toward `text_base` (which also raises translucent border alpha).
const BORDER_MIX: f32 = 1.0 / 3.0;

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
    ///
    /// Apps opt in explicitly (for example,
    /// `if cx.system_increased_contrast() { kit.increased_contrast() } else { kit }`) so existing
    /// output does not shift automatically.
    ///
    /// ```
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
}

#[cfg(test)]
#[path = "contrast_tests.rs"]
mod tests;
