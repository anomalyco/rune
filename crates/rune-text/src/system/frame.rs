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
        self.paths = Default::default();
        self.glyph_cache = Default::default();
    }

    /// [`Self::begin_frame`] keeping the pages in `pinned_mask`. Returns when the window should
    /// wake for the glyph mask cache's first write (`mask_cache`).
    #[doc(hidden)]
    pub fn begin_frame_pinned(&mut self, pinned_mask: u32) -> Option<std::time::Duration> {
        // A subpixel mode draws grayscale until the renderer can blend by channel, and after it
        // says it can't.
        if self.requested.lcd() && self.requested.drawn(self.lcd_ok()) != self.smoothing {
            self.set_font_smoothing(self.requested);
        }
        self.atlas.begin_frame(pinned_mask);
        let wake = self.mask_cache_frame(true);
        self.paths.begin_frame();
        self.glyph_cache.begin_frame();
        self.ink_spans.clear();
        self.glyph_effect = None;
        if self.color_bytes > COLOR_GLYPH_BUDGET {
            let before = self.color_glyphs.len();
            self.color_glyphs.retain(|_, c| c.used);
            if self.color_glyphs.len() != before {
                // Only retire scales unused in the last frame. Clearing active emoji
                // would rerasterize the entire visible working set every frame once
                // that working set alone exceeds the soft budget.
                let old = std::mem::take(&mut self.color_pixels);
                self.color_bytes = 0;
                for c in self.color_glyphs.values_mut() {
                    self.color_pixels.push(old[c.index as usize - 1].clone());
                    c.index = self.color_pixels.len() as u32;
                    self.color_bytes += c.w as usize * c.h as usize * 4;
                }
            }
        }
        for c in self.color_glyphs.values_mut() { c.used = false; }
        self.color_icons.begin_frame();
        self.animated_icons.begin_frame();
        wake
    }

    /// Size in points, rounded up to whole device pixels so layout stays on the pixel grid.
    pub fn measure(&mut self, text: &str, style: TextStyle, scale: f32) -> (f32, f32) {
        let l = self.layout_rich(text, &[], style, scale, None);
        (crate::text_width(l.full_width()) / scale, layout_height(&l, style, scale) / scale)
    }

}
