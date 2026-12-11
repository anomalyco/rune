//! Colour glyph lookups, font smoothing modes, and raster pipeline state.

use crate::*;

impl TextSystem {
    /// The RGBA image of a colour glyph quad (`GlyphQuad::color`, nonzero). `0`, or an index
    /// this frame no longer holds, reads as an empty image.
    pub fn color_glyph(&self, color: u32) -> &rune_image::pixels::Pixels {
        static EMPTY: std::sync::OnceLock<rune_image::pixels::Pixels> = std::sync::OnceLock::new();
        self.color_glyph_opt(color).unwrap_or_else(|| EMPTY.get_or_init(rune_image::pixels::Pixels::new))
    }

    /// The RGBA image of a colour glyph quad, or `None` for `0` and an index past the list.
    #[doc(hidden)]
    pub fn color_glyph_opt(&self, color: u32) -> Option<&rune_image::pixels::Pixels> {
        self.color_pixels.get((color as usize).checked_sub(1)?)
    }

    /// Marks the colour glyph slot at 1-based `color` as drawn this frame in O(1) so
    /// frame-boundary eviction retains actively replayed emoji without hashing `color_glyphs`.
    #[inline]
    pub(crate) fn touch_color_glyph(&mut self, color: u32) {
        if let Some(i) = (color as usize).checked_sub(1) {
            if let Some(u) = self.color_used.get_mut(i) {
                *u = true;
            } else if i < self.color_pixels.len() {
                self.color_used.resize(self.color_pixels.len(), false);
                self.color_used[i] = true;
            }
        }
    }

    /// The colours the next glyphs draw in (`spans` by `Ink`). On macOS they choose each
    /// glyph's dilation and on Windows its gamma table, so glyphs in light and dark inks
    /// rasterize separately.
    pub fn set_glyph_inks(&mut self, element: Color, spans: &[Span]) {
        self.apple.set_inks(element, spans);
        self.windows.set_inks(element, spans);
        glyph_emit::set_ink_spans(&mut self.ink_spans, spans);
    }

    /// Like [`Self::set_glyph_inks`], taking compact 24-byte [`ColorSpan`]s directly without
    /// materializing 92-byte [`Span`]s.
    pub fn set_glyph_color_inks(&mut self, element: Color, spans: &[ColorSpan]) {
        self.apple.set_color_inks(element, spans);
        self.windows.set_color_inks(element, spans);
        self.ink_spans.clear();
        let mut disjoint = true;
        let mut last_end = 0u32;
        for (i, s) in spans.iter().enumerate() {
            if s.start < s.end {
                let Some(ink) = i.checked_add(1).and_then(|n| u32::try_from(n).ok()) else {
                    break;
                };
                if s.start < last_end {
                    disjoint = false;
                }
                last_end = last_end.max(s.end);
                self.ink_spans.push((s.start, s.end, ink));
            }
        }
        if !disjoint && self.ink_spans.len() > 1 {
            let input = std::mem::take(&mut self.ink_spans);
            crate::layout::span_map::flatten_into(&input, &mut self.ink_spans);
        }
    }

    /// Whether glyphs rasterise with DirectWrite: `FontSmoothing::DirectWrite` where it exists.
    #[doc(hidden)]
    pub fn direct_write(&mut self) -> bool {
        matches!(self.smoothing, FontSmoothing::DirectWrite | FontSmoothing::ClearType) && self.windows.available()
    }

    /// How glyphs rasterise and place ([`FontSmoothing`]).
    pub fn font_smoothing(&self) -> FontSmoothing { self.requested }

    /// Whether fixed-scale translation/scroll glides may switch Windfoil text to per-pixel
    /// outlines (`true` by default; `false` on low-fill-rate GPUs).
    #[doc(hidden)]
    #[inline]
    pub fn outline_gliding(&self) -> bool { self.outline_gliding }

    /// Controls whether fixed-scale translation/scroll glides may switch Windfoil text to
    /// per-pixel outlines. Returns `true` if the setting changed.
    #[doc(hidden)]
    #[inline]
    pub fn set_outline_gliding(&mut self, enabled: bool) -> bool {
        if self.outline_gliding == enabled {
            return false;
        }
        self.outline_gliding = enabled;
        true
    }

    /// Whether fixed-scale translation/scroll glides currently emit per-pixel Windfoil outlines.
    #[doc(hidden)]
    #[inline]
    pub fn draws_outline_glides(&self) -> bool {
        self.outline_gliding && self.draws_outlines()
    }

    /// Whether the next `begin_frame_pinned` will switch `smoothing` to match `requested` and `lcd_ok()`.
    #[doc(hidden)]
    #[inline]
    pub fn has_pending_smoothing_change(&mut self) -> bool {
        self.requested.lcd() && self.requested.drawn(self.lcd_ok()) != self.smoothing
    }

    /// What the atlas quads of a still, unscaled text depend on besides its layout, origin and
    /// inks: the atlas's clock (a page evicted or added moves masks), the shaped epoch (fonts,
    /// fallbacks, or language changed), and how glyphs rasterise. Quads emitted under one key can
    /// be drawn again while it holds (`El::grid` rows, `PaintKeep`).
    #[doc(hidden)]
    pub fn emit_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rune_motion::Fx::default();
        (self.atlas.clock, self.color_epoch, self.shaped_epoch, self.smoothing, self.apple.pipeline(), self.atlas.lcd, self.subpixel_order(), self.outline_gliding).hash(&mut h);
        self.glide.map(f32::to_bits).hash(&mut h);
        self.glyph_effect.map(GlyphEffect::key_bits).hash(&mut h);
        h.finish()
    }

    /// Cache key tag stored in `GlyphKey::apple` and `GlyphCache`'s entry key for the active
    /// smoothing pipeline and LCD subpixel order so RGB and BGR masks never collide.
    #[inline]
    pub(crate) fn glyph_key_tag(&mut self, direct_write: bool) -> u8 {
        let bgr = if self.smoothing.lcd() && self.subpixel_order().is_bgr() {
            glyph_emit::SUBPIXEL_BGR_KEY
        } else {
            0
        };
        if direct_write {
            glyph_emit::DIRECT_WRITE_KEY | (self.smoothing == FontSmoothing::ClearType) as u8 | bgr
        } else {
            self.smoothing.outline_key().map_or_else(|| self.apple.key(), |k| k | bgr)
        }
    }

    /// Sets an optional per-glyph mask effect (outline stroke or drop-shadow mask) for
    /// subsequent glyph placements; pass `None` to restore normal fill rasterization.
    #[doc(hidden)]
    pub fn set_glyph_effect(&mut self, effect: Option<GlyphEffect>) {
        self.glyph_effect = effect;
    }

    /// Marks the atlas page `quad` samples as drawn this frame, as emitting it did, so a quad
    /// drawn again from a cache keeps its page from eviction.
    #[doc(hidden)]
    pub fn touch_quad(&mut self, page: u16, texels: u32) {
        self.atlas.touch(page, texels);
    }

    /// How far each gliding glyph mask's ink sits below the top of its quad, in device px, keyed
    /// as `blend::apron_key` keys its instance: a DirectWrite or Windfoil mask keeps one box across its y
    /// phases and moves its ink down that box by its phase, so the box moves a whole pixel only
    /// where the phase wraps. The motion gate's raster, which spreads a glyph over its quad,
    /// moves its coverage by this so a glide reads as the quarter-pixel steps it draws.
    #[doc(hidden)]
    pub fn glyph_shifts(&self) -> std::collections::HashMap<[u32; 3], f32> {
        self.atlas.map.iter()
            .filter(|(k, _)| k.subpy() != 0 && k.apple() & (glyph_emit::DIRECT_WRITE_KEY | glyph_emit::WINDFOIL_KEY) != 0)
            .filter_map(|(k, a)| a.mask().map(|a| ([f32::from(a.x).to_bits(), f32::from(a.y).to_bits(), f32::from(a.page).to_bits()], k.subpy() as f32 / glyph_emit::GLIDE_PHASES as f32)))
            .collect()
    }

    /// The exponent a glyph's coverage is raised to when drawn in premultiplied `fill` on this
    /// platform: 1 (coverage as is) on macOS and iOS, and a browser's text gamma for `Off`
    /// elsewhere.
    pub fn coverage_exponent(&self, fill: [f32; 4]) -> f32 {
        let apple = coretext_match::apple_coverage();
        coretext_match::coverage_exponent(self.smoothing, fill, apple, coretext_match::windows_gamma())
    }

    /// Rasterise and place glyphs in `mode` from the next placement on, with its CoreGraphics
    /// stages ([`FontSmoothing::pipeline`]). Glyphs already rasterised in another mode stay
    /// cached under their own keys.
    pub fn set_font_smoothing(&mut self, mode: FontSmoothing) {
        self.requested = mode;
        self.smoothing = if mode.lcd() { mode.drawn(self.lcd_ok()) } else { mode };
        self.apple.set_state(macos::smoothing::PipelineState::from_mode(self.smoothing, self.respect_user_smoothing));
        self.atlas.lcd = self.smoothing.lcd();
        self.atlas.lcd_wanted = mode.lcd();
    }

    /// Effective horizontal LCD subpixel order (without triggering a lazy OS probe).
    pub fn subpixel_order(&self) -> SubpixelOrder {
        self.subpixel.current(self.respect_user_smoothing)
    }

    /// Whether a live window should resolve per-monitor/display subpixel order before painting
    /// (an LCD mode is requested, host preferences are respected, and no order is cached yet).
    #[doc(hidden)]
    #[inline]
    pub fn needs_subpixel_detection(&self) -> bool {
        self.atlas.lcd_wanted
            && self.respect_user_smoothing
            && matches!(self.subpixel, raster::subpixel::SubpixelState::Auto)
    }

    /// Explicitly sets the horizontal LCD subpixel order, overriding host/monitor detection.
    /// Returns `true` if the effective order or drawn smoothing mode changed. Glyphs already
    /// rasterised under another order stay cached under distinct keys.
    pub fn set_subpixel_order(&mut self, order: SubpixelOrder) -> bool {
        let prev_order = self.subpixel_order();
        let prev_smoothing = self.smoothing;
        self.subpixel = raster::subpixel::SubpixelState::Explicit(order);
        self.sync_lcd_smoothing();
        self.subpixel_order() != prev_order || self.smoothing != prev_smoothing
    }

    /// Updates the host- or monitor-detected horizontal LCD subpixel order without overriding an
    /// explicit [`Self::set_subpixel_order`] choice. Returns `true` if the effective order or
    /// drawn smoothing mode changed.
    #[doc(hidden)]
    pub fn set_detected_subpixel_order(&mut self, order: SubpixelOrder) -> bool {
        if matches!(self.subpixel, raster::subpixel::SubpixelState::Explicit(_)) {
            return false;
        }
        let prev_order = self.subpixel_order();
        let prev_smoothing = self.smoothing;
        self.subpixel = raster::subpixel::SubpixelState::Detected(order);
        self.sync_lcd_smoothing();
        self.subpixel_order() != prev_order || self.smoothing != prev_smoothing
    }

    /// Recomputes `smoothing` and `atlas.lcd` after a subpixel order change when an LCD mode is
    /// requested, without triggering an OS probe when `respect_user_smoothing` is false.
    fn sync_lcd_smoothing(&mut self) {
        if self.requested.lcd() {
            let ok = support::lcd_ok(self.atlas.outlines.support())
                && self.subpixel_order().allows_lcd()
                && (self.requested != FontSmoothing::ClearType || self.windows.available());
            self.smoothing = self.requested.drawn(ok);
            self.atlas.lcd = self.smoothing.lcd();
        }
    }

    /// Controls whether [`FontSmoothing::On`] honours the host macOS `AppleFontSmoothing` user
    /// setting and whether LCD modes honour host subpixel geometry (`true` by default, matching
    /// live windows; `false` for deterministic headless snapshots and explicit `--font-smoothing`
    /// overrides). Re-applies the active mode's pipeline immediately and returns whether it
    /// changed without triggering any OS probe when switching to `false`.
    #[doc(hidden)]
    pub fn set_respect_user_font_smoothing(&mut self, respect: bool) -> bool {
        if self.respect_user_smoothing == respect {
            return false;
        }
        let prev_order = self.subpixel_order();
        let prev_smoothing = self.smoothing;
        self.respect_user_smoothing = respect;
        self.sync_lcd_smoothing();
        let lcd_changed = self.subpixel_order() != prev_order || self.smoothing != prev_smoothing;
        let prev = self.apple.state();
        let next = macos::smoothing::PipelineState::from_mode(self.smoothing, respect);
        self.apple.set_state(next);
        let apple_changed = match (prev, next) {
            (macos::smoothing::PipelineState::Resolved(a), macos::smoothing::PipelineState::Resolved(b)) => a != b,
            (macos::smoothing::PipelineState::Deferred, macos::smoothing::PipelineState::Resolved(b)) => {
                coretext_match::cached_smoothing_allowed_by_user()
                    .is_some_and(|allowed| FontSmoothing::On.pipeline_with_user_smoothing(allowed) != b)
            }
            (macos::smoothing::PipelineState::Resolved(a), macos::smoothing::PipelineState::Deferred) => {
                coretext_match::cached_smoothing_allowed_by_user()
                    .is_none_or(|allowed| a != FontSmoothing::On.pipeline_with_user_smoothing(allowed))
            }
            (macos::smoothing::PipelineState::Deferred, macos::smoothing::PipelineState::Deferred) => false,
        };
        apple_changed || lcd_changed
    }

    /// Whether the Apple pipeline is still waiting to resolve `AppleFontSmoothing` on first use.
    #[cfg(test)]
    pub(crate) fn apple_pipeline_deferred(&self) -> bool {
        matches!(self.apple.state(), macos::smoothing::PipelineState::Deferred)
    }

    /// Whether [`FontSmoothing::On`] honours the host macOS `AppleFontSmoothing` preference.
    #[doc(hidden)]
    pub fn respect_user_font_smoothing(&self) -> bool {
        self.respect_user_smoothing
    }

    /// Whether subpixel text draws here now: the renderer draws outlines and blends by channel,
    /// the target panel has a horizontal RGB/BGR stripe, and for ClearType, DirectWrite is there.
    pub(super) fn lcd_ok(&mut self) -> bool {
        support::lcd_ok(self.atlas.outlines.support())
            && self.subpixel.resolve(self.respect_user_smoothing).allows_lcd()
            && (self.requested != FontSmoothing::ClearType || self.windows.available())
    }

    /// The CoreGraphics stages glyphs rasterize with.
    pub fn apple_pipeline(&self) -> ApplePipeline { self.apple.pipeline() }
    /// Overrides the stages [`Self::set_font_smoothing`] chose, until the next call to it; for
    /// measuring the stages one at a time.
    pub fn set_apple_pipeline(&mut self, pipeline: ApplePipeline) { self.apple.set_pipeline(pipeline); }

}
