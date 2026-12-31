//! Per-frame atlas/cache maintenance and point measurement on `TextSystem`.

use crate::*;

impl TextSystem {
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
        self.zoom_masks.clear();
        self.raster.paths = Default::default();
        self.atlas.bump_global_clock();
    }

    /// Evicts cached RGBA colour glyphs that were not painted on the latest frame, compacting
    /// `color_pixels`, bumping `color_epoch`, and syncing `color_gauge`.
    ///
    /// When `keep_used_flags` is `true` (idle `rest()`), surviving glyphs stay marked used so
    /// repeated `rest()` calls before the next frame keep the currently visible working set.
    pub(crate) fn evict_unused_color_glyphs(&mut self, keep_used_flags: bool) {
        self.raster.evict_unused_color_glyphs(keep_used_flags);
    }

    /// Whether any glyph/icon mask, cached glyph run, colour glyph/icon raster, animated icon
    /// slot, or outline record is currently held by this text system.
    #[doc(hidden)]
    pub fn has_masks(&self) -> bool {
        self.raster.has_masks(&self.atlas)
    }

    /// Frees the glyph and icon mask pages, placement and icon maps, fill queues, outline records
    /// (keeping the renderer's support and row limit), glyph run cache, colour glyphs, colour icon
    /// images and animated icon slots, advancing the atlas page generation so no earlier placement
    /// or slot matches again. Compiled icon animations and classifications stay.
    #[doc(hidden)]
    pub fn release_masks(&mut self) {
        self.zoom_masks.clear();
        self.raster
            .release_masks_inner(&mut self.atlas, &mut self.font_state.fonts, true);
    }

    /// Like [`Self::release_masks`], preserving GPU atlas and outline backing modes so live GPU
    /// windows purge stale-scale masks without reverting to flat CPU page shadows.
    #[doc(hidden)]
    pub fn release_masks_keeping_backing(&mut self) {
        self.zoom_masks.clear();
        self.raster
            .release_masks_inner(&mut self.atlas, &mut self.font_state.fonts, false);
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
        self.font_state.has_unresolved_fallback = false;
        self.font_state.measured_unresolved_fallback = false;
        self.font_state.invalidation_epoch = self.font_state.invalidation_epoch.wrapping_add(1);
        self.font_state.clear_pending_invalidation();
        let layout_tracker = layout::cache::LayoutTracker::shared();
        self.layouts = Cache::with_tracker(layout_tracker.clone());
        self.grid_layouts = layout::cache::GridLayoutCache::with_tracker(layout_tracker.clone());
        self.shape_index = Default::default();
        self.superseded = Default::default();
        self.elisions = Cache::with_tracker(layout_tracker.clone());
        self.runs = Cache::with_tracker(layout_tracker.clone());
        self.paragraphs = Cache::with_tracker(layout_tracker);
        self.last_paragraphs = None;
        self.last_diff = None;
        self.line_scan = None;
        self.ascii = Default::default();
        self.tabular.release();
        self.incremental_edit.clear();
        self.stream_append.clear();
        self.font_state.release_primary_caches();
        self.last_plain_hit = None;
        self.engine_scratch.reset();
        self.cluster_scratch = Vec::new();
        self.raster.ink_spans = Vec::new();
        self.coords_scratch = Vec::new();
        self.slru_scratch = Default::default();
        self.family_stacks.clear();
        self.feature_cache.clear();
        self.raster.paths = Default::default();
        crate::outline::trim_thread_scratch(true);
        crate::measure::ink::clear_cache();
        crate::atlas::baseline_cal::clear_cache();
        self.raster.apple.release();
        self.raster.windows.release();
        self.trim_masks(true);
        self.raster.color_icons.trim();
        self.raster.animated_icons.trim(false);
        self.raster.dynamic_icons.trim();
        if !self.font_state.isolated {
            crate::fonts::system_fonts::blobs::trim_idle();
            crate::fonts::system_fonts::rest_platform();
        }
        self.sync_fonts_gauge();
        crate::measure::rest();
        crate::engine::breaker::glyph_pool::clear();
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
        if self.raster.has_pending_smoothing_change(&self.atlas, self.smoothing) {
            let requested = self.raster.requested;
            self.set_font_smoothing(requested);
        }
        self.atlas
            .begin_frame_with_pins(pinned_pages, pin_outlines || !self.raster.paths.is_empty());
        let wake = self.mask_cache_frame(true);
        self.raster.paths.begin_frame();
        self.frame_counter = self.frame_counter.wrapping_add(1);
        self.raster.ink_spans.clear();
        self.raster.glyph_effect = None;
        self.calibrate_baseline = false;
        if self.raster.color_bytes > COLOR_GLYPH_BUDGET {
            self.evict_unused_color_glyphs(false);
        }
        for c in self.raster.color_glyphs.values_mut() {
            c.used = false;
        }
        self.raster.color_used.fill(false);
        self.raster.color_icons.begin_frame();
        self.raster.animated_icons.begin_frame();
        wake
    }

    /// Size in points, rounded up to whole device pixels so layout stays on the pixel grid.
    pub fn measure(&mut self, text: &str, style: TextStyle, scale: f32) -> (f32, f32) {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        if let Some(m) = self.try_measure_custom(
            text,
            style,
            TextWidth::MaxContent,
            PlainWrap::NoWrap,
            Alignment::Start,
            LineHeightMode::Relative,
            false,
            DEFAULT_MONO_TAB_COLUMNS,
            s,
        ) {
            return (
                crate::text_width(m.full_width() * s) / s,
                m.spec_height_px(style, s, false, LineHeightMode::Relative) / s,
            );
        }
        let l = self.layout_rich(text, &[], style, s, None);
        (crate::text_width(l.full_width()) / s, layout_height(&l, style, s) / s)
    }
}
