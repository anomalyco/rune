//! Per-frame atlas/cache maintenance and point measurement on `TextSystem`.

use crate::*;

impl TextSystem {
    #[inline]
    pub(crate) fn sync_color_gauge(&mut self) {
        self.color_gauge.set(self.color_bytes);
    }

    /// Begins a new batch of glyph placements, reclaiming unused atlas storage.
    /// Previously emitted quads must no longer be sampled after this call. Runtime
    /// calls this automatically; direct text/renderer users call it before shaping.
    pub fn begin_frame(&mut self) {
        let _ = self.begin_frame_pinned(0);
    }

    /// Forgets every text's raster path and cached glyph runs, so the next paint places every
    /// glyph as a text seen for the first time would (`RUNE_RASTER_CHECK`).
    #[doc(hidden)]
    pub fn forget_raster_state(&mut self) {
        self.paths = Default::default();
        self.glyph_cache = Default::default();
    }

    /// Evicts cached RGBA colour glyphs that were not painted on the latest frame, compacting
    /// `color_pixels`, bumping `color_epoch`, and syncing `color_gauge`.
    ///
    /// When `keep_used_flags` is `true` (idle `rest()`), surviving glyphs stay marked used so
    /// repeated `rest()` calls before the next frame keep the currently visible working set.
    pub(crate) fn evict_unused_color_glyphs(&mut self, keep_used_flags: bool) {
        if self.color_glyphs.is_empty() {
            return;
        }
        let before = self.color_glyphs.len();
        let used = &self.color_used;
        self.color_glyphs.retain(|_, c| {
            c.used || (c.index as usize).checked_sub(1).and_then(|i| used.get(i).copied()).unwrap_or(false)
        });
        if self.color_glyphs.len() != before {
            // Only retire glyphs unused in the last frame. Clearing active emoji
            // would rerasterize the entire visible working set every frame once
            // that working set alone exceeds the soft budget.
            let old = std::mem::take(&mut self.color_pixels);
            self.color_bytes = 0;
            for c in self.color_glyphs.values_mut() {
                self.color_pixels.push(old[c.index as usize - 1].clone());
                c.index = self.color_pixels.len() as u32;
                c.used = keep_used_flags;
                let bytes = (c.w as usize).saturating_mul(c.h as usize).saturating_mul(4);
                self.color_bytes = self.color_bytes.saturating_add(bytes);
            }
            self.color_used.clear();
            self.color_used.resize(self.color_pixels.len(), keep_used_flags);
            self.color_epoch = self.color_epoch.wrapping_add(1);
            self.sync_color_gauge();
        }
    }

    /// Whether any glyph/icon mask, cached glyph run, colour glyph/icon raster, animated icon
    /// slot, or outline record is currently held by this text system.
    #[doc(hidden)]
    pub fn has_masks(&self) -> bool {
        self.atlas.has_masks()
            || !self.glyph_cache.is_empty()
            || !self.color_glyphs.is_empty()
            || !self.color_pixels.is_empty()
            || self.color_icons.has_images()
            || self.animated_icons.has_slots()
            || !self.outline_coords.is_empty()
    }

    /// Frees the glyph and icon mask pages, placement and icon maps, fill queues, outline records
    /// (keeping the renderer's support and row limit), glyph run cache, colour glyphs, colour icon
    /// images and animated icon slots, advancing the atlas page generation so no earlier placement
    /// or slot matches again. Compiled icon animations and classifications stay.
    #[doc(hidden)]
    pub fn release_masks(&mut self) {
        self.release_masks_inner(true);
    }

    /// Like [`Self::release_masks`], preserving GPU atlas and outline backing modes so live GPU
    /// windows purge stale-scale masks without reverting to flat CPU page shadows.
    #[doc(hidden)]
    pub fn release_masks_keeping_backing(&mut self) {
        self.release_masks_inner(false);
    }

    fn release_masks_inner(&mut self, reset_backing: bool) {
        if reset_backing {
            self.atlas.release_masks();
        } else {
            self.atlas.release_masks_keeping_backing();
        }
        self.glyph_cache.release();
        self.color_glyphs = GlyphMap::default();
        self.color_faces = Default::default();
        self.color_pixels = Vec::new();
        self.color_used = Vec::new();
        self.color_epoch = self.color_epoch.wrapping_add(1);
        self.color_bytes = 0;
        self.sync_color_gauge();
        self.color_icons.release_images();
        self.animated_icons.release_slots();
        self.outline_coords = Default::default();
    }

    /// Drops CPU glyph/icon mask storage (`Self::release_masks`) and frees all rest-retained
    /// shaped layouts, paragraph/elision/run caches, per-face raster metrics, and scratch buffers
    /// when a hidden window releases its GPU (`release_gpu_when_closed`). Preserves registered
    /// fonts, family slots, smoothing mode, language, and script fallbacks so reopening rebuilds
    /// cleanly.
    #[doc(hidden)]
    pub fn release_hidden(&mut self) {
        self.release_masks();
        self.shaped_epoch = self.shaped_epoch.wrapping_add(1);
        self.fallback_chain = (self.shaped_epoch, self.shaped_epoch);
        self.has_unresolved_fallback = false;
        let layout_tracker = layout::cache::LayoutTracker::shared();
        self.layouts = Cache::with_tracker(layout_tracker.clone());
        self.grid_layouts = layout::cache::GridLayoutCache::with_tracker(layout_tracker.clone());
        self.shapes = Default::default();
        self.superseded = Default::default();
        self.elisions = Cache::with_tracker(layout_tracker.clone());
        self.runs = Cache::with_tracker(layout_tracker.clone());
        self.paragraphs = Cache::with_tracker(layout_tracker);
        self.last_paragraphs = None;
        self.last_diff = None;
        self.line_scan = None;
        self.ascii = Default::default();
        self.tabular.release();
        self.primary_traks = Default::default();
        self.primary_axes = Default::default();
        self.primary_family_features = Default::default();
        self.family_feature_blobs = Default::default();
        self.layout_ids = Default::default();
        self.layout_cx.reset();
        parley_engine::trim_thread_caches();
        self.layout_cx_scratch.step(crate::layout::cache::LayoutCxScratchEvent::Cleared);
        self.cluster_scratch = Vec::new();
        self.ink_spans = Vec::new();
        self.coords_scratch = Vec::new();
        self.family_stacks.clear();
        self.feature_cache.clear();
        self.paths = Default::default();
        crate::outline::trim_thread_scratch(true);
        self.apple.release();
        self.windows.release();
        self.trim_masks(true);
        self.color_icons.trim();
        self.animated_icons.trim(false);
        self.dynamic_icons.trim();
        if !self.isolated {
            crate::fonts::system_fonts::blobs::trim_idle();
            crate::fonts::system_fonts::rest_platform();
        }
        self.sync_fonts_gauge();
        crate::measure::rest();
    }

    /// [`Self::begin_frame`] keeping the pages in `pinned_mask` (and pinning outlines whenever
    /// `pinned_mask != 0`). Returns when the window should wake for the glyph mask cache's first
    /// write (`mask_cache`).
    #[doc(hidden)]
    pub fn begin_frame_pinned(&mut self, pinned_mask: u32) -> Option<std::time::Duration> {
        self.begin_frame_with_pins(pinned_mask, pinned_mask != 0)
    }

    /// [`Self::begin_frame`] keeping atlas pages in `pinned_pages` alive and pinning
    /// `OutlineStore` only when `pin_outlines` is true or a text node is actively drawing straight
    /// from outlines (`Paths`), so retained glyph layers do not block settled outline compaction.
    #[doc(hidden)]
    pub fn begin_frame_with_pins(
        &mut self,
        pinned_pages: u32,
        pin_outlines: bool,
    ) -> Option<std::time::Duration> {
        // A subpixel mode draws grayscale until the renderer can blend by channel, and after it
        // says it can't.
        if self.requested.lcd() && self.requested.drawn(self.lcd_ok()) != self.smoothing {
            self.set_font_smoothing(self.requested);
        }
        self.atlas.begin_frame_with_pins(pinned_pages, pin_outlines || !self.paths.is_empty());
        let wake = self.mask_cache_frame(true);
        self.paths.begin_frame();
        self.glyph_cache.begin_frame();
        self.ink_spans.clear();
        self.glyph_effect = None;
        if self.color_bytes > COLOR_GLYPH_BUDGET {
            self.evict_unused_color_glyphs(false);
        }
        for c in self.color_glyphs.values_mut() { c.used = false; }
        self.color_used.fill(false);
        self.color_icons.begin_frame();
        self.animated_icons.begin_frame();
        wake
    }

    /// Size in points, rounded up to whole device pixels so layout stays on the pixel grid.
    pub fn measure(&mut self, text: &str, style: TextStyle, scale: f32) -> (f32, f32) {
        if let Some(m) = self.try_measure_custom(
            text,
            style,
            TextWidth::MaxContent,
            PlainWrap::NoWrap,
            Alignment::Start,
            LineHeightMode::Relative,
            false,
            DEFAULT_MONO_TAB_COLUMNS,
            scale,
        ) {
            let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            return (
                crate::text_width(m.full_width() * s) / s,
                m.spec_height_px(style, s, false, LineHeightMode::Relative) / s,
            );
        }
        let l = self.layout_rich(text, &[], style, scale, None);
        (crate::text_width(l.full_width()) / scale, layout_height(&l, style, scale) / scale)
    }

}
