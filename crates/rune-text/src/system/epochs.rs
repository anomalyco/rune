//! Shaped-layout epoch tracking, cache invalidation, and resolved family inspection.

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

    fn clear_non_paragraph_shaped_caches(&mut self) {
        self.has_unresolved_fallback = false;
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
        self.last_paragraphs = None;
        self.primary_traks.clear();
        self.primary_axes.clear();
        self.primary_family_features.clear();
        self.family_feature_blobs.clear();
    }

    /// Drops every layout, run and measurement shaped so far, for new families or a new
    /// language. Glyphs stay in the atlas under their own font's key until they age out.
    pub(crate) fn drop_shaped(&mut self) {
        self.shaped_epoch = self.shaped_epoch.wrapping_add(1);
        self.fallback_chain = (self.shaped_epoch, self.shaped_epoch);
        self.clear_non_paragraph_shaped_caches();
        self.paragraphs.clear();
    }

    /// Advances `shaped_epoch` and clears non-paragraph shaped caches after an additive system
    /// fallback font registration, retaining `self.paragraphs` and extending `fallback_chain` so
    /// unaffected paragraphs can be promoted or partially refreshed instead of rebuilt.
    pub(crate) fn invalidate_for_system_fallback(&mut self) {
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
        self.clear_non_paragraph_shaped_caches();
    }

    /// Whether `epoch` is strictly older than `self.shaped_epoch` and separated from it solely by
    /// consecutive additive system fallback registrations (`invalidate_for_system_fallback`).
    #[inline]
    pub(crate) fn is_system_fallback_epoch(&self, epoch: u64) -> bool {
        let (base, head) = self.fallback_chain;
        head == self.shaped_epoch && base < head && epoch >= base && epoch < head
    }

    /// Drops shaped caches after synchronous fallback registration only when an earlier layout in
    /// this epoch produced `.notdef` glyphs or deferred an async fallback lookup.
    pub(crate) fn drop_shaped_if_unresolved(&mut self) {
        if self.has_unresolved_fallback {
            self.invalidate_for_system_fallback();
        }
        self.sync_fonts_gauge();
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
