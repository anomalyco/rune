//! Shaped-layout epoch tracking, cache invalidation, and resolved family inspection.

use crate::fonts::fallback::TextEmojiFallback;
use crate::fonts::state::FontInvalidation;
use crate::{TextLayout, TextSystem};

impl TextSystem {
    /// Generation counter incremented whenever [`Self::drop_shaped`] clears shaped caches (font
    /// families, runtime faces, async fallbacks, script fallbacks, emoji family, or language
    /// changes). Retained text layouts from an older epoch must be re-shaped.
    #[doc(hidden)]
    #[inline]
    pub fn text_epoch(&self) -> u64 {
        self.shaped_epoch
    }

    /// Returns whether a lent `measure::with_text` call observed an unresolved fallback since the
    /// last take or reset, clearing the flag.
    #[doc(hidden)]
    #[inline]
    pub fn take_measured_unresolved_fallback(&mut self) -> bool {
        std::mem::take(&mut self.font_state.measured_unresolved_fallback)
    }

    fn clear_layout_shaped_caches(&mut self) {
        self.last_plain_hit = None;
        self.layouts.clear();
        self.grid_layouts.clear();
        self.shape_index.clear();
        self.superseded.clear();
        self.elisions.clear();
        self.runs.clear();
        self.ascii.clear();
        self.tabular.clear();
        self.incremental_edit.clear();
        self.stream_append.clear();
        self.last_paragraphs = None;
    }

    fn drop_shaped_caches(&mut self) {
        self.shaped_epoch = self.shaped_epoch.wrapping_add(1);
        self.fallback_chain = (self.shaped_epoch, self.shaped_epoch);
        self.clear_layout_shaped_caches();
        self.paragraphs.clear();
    }

    /// Drops cached shaped layouts when the process-wide [`crate::set_unicode_line_breaks`] switch
    /// changed since this text system last observed it.
    #[inline(always)]
    pub(crate) fn follow_unicode_line_breaks(&mut self) {
        let enabled = crate::engine::break_table::unicode_line_breaks();
        if enabled != self.last_unicode_line_breaks {
            self.follow_unicode_line_breaks_cold(enabled);
        }
    }

    #[cold]
    #[inline(never)]
    fn follow_unicode_line_breaks_cold(&mut self, enabled: bool) {
        self.last_unicode_line_breaks = enabled;
        self.drop_shaped_caches();
    }

    fn invalidate_for_system_fallback_caches(&mut self) {
        let prev = self.shaped_epoch;
        let next = prev.wrapping_add(1);
        self.shaped_epoch = next;
        if next > prev {
            if self.fallback_chain.1 == prev {
                self.fallback_chain.1 = next;
            } else {
                self.fallback_chain = (prev, next);
            }
        } else {
            self.fallback_chain = (next, next);
        }
        self.clear_layout_shaped_caches();
    }

    /// Applies any deferred invalidation, `rune.text.fonts` gauge sync, or mirrored slot-string
    /// updates recorded by [`crate::fonts::FontState`] mutators.
    #[inline]
    pub(crate) fn flush_font_effects(&mut self) {
        let effects = self.font_state.take_effects();
        if effects.is_empty() {
            return;
        }
        match effects.invalidation {
            FontInvalidation::None => {}
            FontInvalidation::SystemFallback => self.invalidate_for_system_fallback_caches(),
            FontInvalidation::DropAll => self.drop_shaped_caches(),
        }
        if effects.sync_gauge {
            self.sync_fonts_gauge();
        }
    }

    /// Returns whether `letter_spacing` is added once per shaped glyph rather than once per
    /// shaped cluster (see [`Self::set_per_glyph_letter_spacing`]).
    #[inline]
    pub fn per_glyph_letter_spacing(&self) -> bool {
        self.engine_scratch.per_glyph_letter_spacing()
    }

    /// Controls whether `letter_spacing` is added once per shaped glyph (matching Skia's
    /// `SkParagraph` on multi-glyph clusters such as Thai) instead of once per shaped cluster
    /// (the default, matching CSS Text 3, Blink, and CoreText). Returns `true` and drops cached
    /// shaped layouts when the setting changes.
    ///
    /// Joined/cursive scripts (`Arab`, `Rohg`, `Mand`, `Mong`, `Nkoo`, `Phag`, `Syrc`) suppress
    /// `letter_spacing` regardless of this setting. On the `web-browser` platform-face path,
    /// spacing remains per grapheme.
    pub fn set_per_glyph_letter_spacing(&mut self, enabled: bool) -> bool {
        if !self.engine_scratch.set_per_glyph_letter_spacing(enabled) {
            return false;
        }
        self.drop_shaped();
        true
    }

    /// Returns the fallback policy for text-presentation emoji missing from the active font
    /// family (see [`Self::set_text_emoji_fallback`]).
    #[inline]
    pub fn text_emoji_fallback(&self) -> TextEmojiFallback {
        self.font_state.text_emoji_fallback
    }

    /// Sets the fallback policy for text-presentation emoji (such as `♥`, `☺`, `♠`, `©`) when
    /// the active font family does not cover them. Defaults to [`TextEmojiFallback::Text`].
    /// Returns `true` and drops cached shaped layouts when the setting changes.
    pub fn set_text_emoji_fallback(&mut self, mode: TextEmojiFallback) -> bool {
        if self.font_state.text_emoji_fallback == mode {
            return false;
        }
        self.font_state.text_emoji_fallback = mode;
        self.drop_shaped();
        true
    }

    /// Records the host window's backing scale (device pixels per CSS pixel) and active UI zoom
    /// (`Cx::zoom`) so the browser `platform_face` backend divides device-pixel font sizes by the
    /// window scale only, keeping `style.size * zoom` in Canvas 2D `ctx.font`.
    ///
    /// On `wasm32` (`web-browser`), changing `zoom` drops cached shaped layouts because optical
    /// sizing and tracking depend on the zoomed CSS font size (including when
    /// `window_scale * zoom` stays constant or when lent measurement runs at scale `1.0`).
    #[doc(hidden)]
    pub fn set_platform_scale(&mut self, window_scale: f32, zoom: f32) {
        let ws = if window_scale.is_finite() && window_scale > 0.0 { window_scale } else { 0.0 };
        let z = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        self.platform_window_scale = ws;
        if self.platform_zoom.to_bits() != z.to_bits() {
            self.platform_zoom = z;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
            self.drop_shaped();
        }
    }

    /// Effective Canvas 2D backing scale for a layout shaped at `layout_scale`
    /// (`window_scale * zoom`).
    ///
    /// Returns `window_scale` directly when `layout_scale == window_scale * zoom` (avoiding `f32`
    /// round-trip drift), `layout_scale / zoom` for other scales (such as lent `scale = 1.0`
    /// measurement calls or oversampled ink probes), and `layout_scale` unchanged when `zoom == 1.0`.
    #[doc(hidden)]
    #[inline]
    pub fn platform_scale_for(&self, layout_scale: f32) -> f32 {
        let zoom = self.platform_zoom;
        if zoom == 1.0 {
            return layout_scale;
        }
        let ws = self.platform_window_scale;
        if ws > 0.0 && layout_scale == ws * zoom {
            ws
        } else {
            layout_scale / zoom
        }
    }

    /// Drops every layout, run and measurement shaped so far, for new families or a new
    /// language. Glyphs stay in the atlas under their own font's key until they age out.
    pub(crate) fn drop_shaped(&mut self) {
        self.font_state.has_unresolved_fallback = false;
        self.font_state.fallbacks.clear_unresolved_chars();
        self.font_state.clear_primary_caches();
        self.font_state.invalidation_epoch = self.font_state.invalidation_epoch.wrapping_add(1);
        self.font_state.clear_pending_invalidation();
        self.drop_shaped_caches();
    }

    /// Advances `shaped_epoch` and clears non-paragraph shaped caches after an additive system
    /// fallback font registration, retaining `self.paragraphs` and extending `fallback_chain` so
    /// unaffected paragraphs can be promoted or partially refreshed instead of rebuilt.
    #[cfg(test)]
    pub(crate) fn invalidate_for_system_fallback(&mut self) {
        self.font_state.has_unresolved_fallback = false;
        self.font_state.clear_primary_caches();
        self.font_state.invalidation_epoch = self.font_state.invalidation_epoch.wrapping_add(1);
        self.font_state.clear_pending_invalidation();
        self.invalidate_for_system_fallback_caches();
    }

    /// Whether `epoch` is strictly older than `self.shaped_epoch` and separated from it solely by
    /// consecutive additive system fallback registrations (`invalidate_for_system_fallback`).
    #[inline]
    pub(crate) fn is_system_fallback_epoch(&self, epoch: u64) -> bool {
        let (base, head) = self.fallback_chain;
        head == self.shaped_epoch && base < head && epoch >= base && epoch < head
    }
}

/// The OpenType family name of the first visible shaped run in `layout` (`TypographicFamily`,
/// falling back to `Family`), or `None` when `layout` has no visible glyph runs.
pub fn resolved_family_of(layout: &TextLayout) -> Option<String> {
    match layout {
        TextLayout::Single(l) => crate::fonts::families::layout_resolved_family(l),
        TextLayout::Columns(c) => crate::fonts::families::layout_resolved_family(&c.layout),
        TextLayout::Custom(_) => None,
        TextLayout::Paragraphs(p) => p
            .paragraphs
            .iter()
            .filter(|para| para.is_shaped())
            .find_map(|para| crate::fonts::families::layout_resolved_family(&para.layout)),
    }
}
