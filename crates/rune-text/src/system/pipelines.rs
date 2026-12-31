//! Thin forwarding methods on [`TextSystem`] for colour glyph lookups, font smoothing modes,
//! raster/outline pipeline controls, single-glyph placement, and cross-launch mask-cache I/O,
//! delegating to [`crate::raster::RasterState`] with `self.atlas` and `self.smoothing` kept authoritative on `TextSystem`.

use crate::atlas::place::Placed;
use crate::*;

impl TextSystem {
    /// The RGBA image of a colour glyph quad (`GlyphQuad::color`, nonzero). `0`, or an index
    /// this frame no longer holds, reads as an empty image.
    #[inline]
    pub fn color_glyph(&self, color: u32) -> &rune_image::pixels::Pixels {
        self.raster.color_glyph(color)
    }

    /// The RGBA image of a colour glyph quad, or `None` for `0` and an index past the list.
    #[doc(hidden)]
    #[inline]
    pub fn color_glyph_opt(&self, color: u32) -> Option<&rune_image::pixels::Pixels> {
        self.raster.color_glyph_opt(color)
    }

    #[inline]
    pub(crate) fn touch_color_glyph(&mut self, color: u32) {
        self.raster.touch_color_glyph(color);
    }

    /// The colours the next glyphs draw in (`spans` by `Ink`).
    #[inline]
    pub fn set_glyph_inks(&mut self, element: Color, spans: &[Span]) {
        self.raster.set_glyph_inks(element, spans);
    }

    /// Like [`Self::set_glyph_inks`], taking compact 24-byte [`ColorSpan`]s directly without
    /// materializing 92-byte [`Span`]s.
    #[inline]
    pub fn set_glyph_color_inks(&mut self, element: Color, spans: &[ColorSpan]) {
        self.raster.set_glyph_color_inks(element, spans);
    }

    /// Whether glyphs rasterise with DirectWrite: `FontSmoothing::DirectWrite` where it exists.
    #[doc(hidden)]
    #[inline]
    pub fn direct_write(&mut self) -> bool {
        self.raster.direct_write(self.smoothing)
    }

    /// How glyphs rasterise and place ([`FontSmoothing`]).
    #[inline]
    pub fn font_smoothing(&self) -> FontSmoothing {
        self.raster.font_smoothing()
    }

    /// Whether fixed-scale translation/scroll glides may switch Windfoil text to per-pixel
    /// outlines (`true` by default; `false` on low-fill-rate GPUs).
    #[doc(hidden)]
    #[inline]
    pub fn outline_gliding(&self) -> bool {
        self.raster.outline_gliding()
    }

    /// Controls whether fixed-scale translation/scroll glides may switch Windfoil text to
    /// per-pixel outlines. Returns `true` if the setting changed.
    #[doc(hidden)]
    #[inline]
    pub fn set_outline_gliding(&mut self, enabled: bool) -> bool {
        self.raster.set_outline_gliding(enabled)
    }

    /// Whether fixed-scale translation/scroll glides currently emit per-pixel Windfoil outlines.
    #[doc(hidden)]
    #[inline]
    pub fn draws_outline_glides(&self) -> bool {
        self.raster.draws_outline_glides(&self.atlas, self.smoothing)
    }

    /// Whether the next `begin_frame_pinned` will switch `smoothing` to match `requested` and `lcd_ok()`.
    #[doc(hidden)]
    #[inline]
    pub fn has_pending_smoothing_change(&mut self) -> bool {
        self.raster.has_pending_smoothing_change(&self.atlas, self.smoothing)
    }

    /// What the atlas quads of a still, unscaled text depend on besides its layout, origin and inks.
    #[doc(hidden)]
    #[inline]
    pub fn emit_key(&self) -> u64 {
        let k = self.raster.emit_key(&self.atlas, self.smoothing, self.shaped_epoch);
        if self.calibrate_baseline { k ^ 0x9e37_79b9_7f4a_7c15 } else { k }
    }

    /// Like [`Self::emit_key`], excluding single-page atlas evictions and overflow-page additions.
    #[doc(hidden)]
    #[inline]
    pub fn emit_key_global(&self) -> u64 {
        let k = self.raster.emit_key_global(&self.atlas, self.smoothing, self.shaped_epoch);
        if self.calibrate_baseline { k ^ 0x9e37_79b9_7f4a_7c15 } else { k }
    }

    /// Like [`Self::emit_key_global`], omitting `color_epoch` for pure alpha-mask caches.
    #[doc(hidden)]
    #[inline]
    pub fn emit_key_alpha_atlas(&self) -> u64 {
        let k = self.raster.emit_key_alpha_atlas(&self.atlas, self.smoothing, self.shaped_epoch);
        if self.calibrate_baseline { k ^ 0x9e37_79b9_7f4a_7c15 } else { k }
    }

    #[inline]
    pub(crate) fn glyph_key_tag(&mut self, direct_write: bool) -> u8 {
        self.raster.glyph_key_tag(self.smoothing, direct_write)
    }

    /// Sets an optional per-glyph mask effect (outline stroke or drop-shadow mask) for
    /// subsequent glyph placements; pass `None` to restore normal fill rasterization.
    #[doc(hidden)]
    #[inline]
    pub fn set_glyph_effect(&mut self, effect: Option<GlyphEffect>) {
        self.raster.set_glyph_effect(effect);
    }

    /// Enables or disables paint-only per-`(face, script)` vertical baseline calibration for
    /// subsequent glyph and line-decoration emissions; callers reset it to `false` after a leaf.
    #[doc(hidden)]
    #[inline]
    pub fn set_calibrate_baseline(&mut self, on: bool) {
        self.calibrate_baseline = on;
    }

    /// Marks the atlas page `quad` samples as drawn this frame, as emitting it did, so a quad
    /// drawn again from a cache keeps its page from eviction.
    #[doc(hidden)]
    #[inline]
    pub fn touch_quad(&mut self, page: u16, texels: u32) {
        self.atlas.touch(page, texels);
    }

    /// How far each gliding glyph mask's ink sits below the top of its quad, in device px.
    #[doc(hidden)]
    pub fn glyph_shifts(&self) -> std::collections::HashMap<[u32; 3], f32> {
        self.atlas
            .map
            .iter()
            .filter(|(k, _)| {
                k.subpy() != 0
                    && k.apple() & (glyph_emit::DIRECT_WRITE_KEY | glyph_emit::WINDFOIL_KEY) != 0
            })
            .filter_map(|(k, a)| {
                a.mask().map(|a| {
                    (
                        [
                            f32::from(a.x).to_bits(),
                            f32::from(a.y).to_bits(),
                            f32::from(a.page).to_bits(),
                        ],
                        k.subpy() as f32 / glyph_emit::GLIDE_PHASES as f32,
                    )
                })
            })
            .collect()
    }

    /// The exponent a glyph's coverage is raised to when drawn in premultiplied `fill` on this
    /// platform.
    #[inline]
    pub fn coverage_exponent(&self, fill: [f32; 4]) -> f32 {
        self.raster.coverage_exponent(self.smoothing, fill)
    }

    /// Rasterise and place glyphs in `mode` from the next placement on.
    #[inline]
    pub fn set_font_smoothing(&mut self, mode: FontSmoothing) {
        self.raster.set_font_smoothing(&mut self.atlas, &mut self.smoothing, mode);
    }

    /// Active numeric text raster tuning overrides layered on top of [`Self::font_smoothing`].
    #[inline]
    pub fn text_tuning(&self) -> TextTuning {
        self.raster.text_tuning()
    }

    /// Updates numeric text raster tuning overrides (dilation weight, coverage gamma, and
    /// DirectWrite contrast). Returns `true` when any sanitized value changed.
    #[inline]
    pub fn set_text_tuning(&mut self, tuning: TextTuning) -> bool {
        self.raster.set_text_tuning(&mut self.atlas, tuning)
    }

    /// Re-resolves [`FontSmoothing::System`] when the host font-smoothing generation changed.
    /// Returns `(gen_changed, mode_changed)`.
    #[doc(hidden)]
    #[inline]
    pub fn sync_system_font_smoothing_if_changed(&mut self) -> (bool, bool) {
        self.raster
            .sync_system_font_smoothing_if_changed(&mut self.atlas, &mut self.smoothing)
    }

    /// Effective horizontal LCD subpixel order (without triggering a lazy OS probe).
    #[inline]
    pub fn subpixel_order(&self) -> SubpixelOrder {
        self.raster.subpixel_order()
    }

    /// Whether a live window should resolve per-monitor/display subpixel order before painting.
    #[doc(hidden)]
    #[inline]
    pub fn needs_subpixel_detection(&self) -> bool {
        self.raster.needs_subpixel_detection(&self.atlas)
    }

    /// Explicitly sets the horizontal LCD subpixel order, overriding host/monitor detection.
    #[inline]
    pub fn set_subpixel_order(&mut self, order: SubpixelOrder) -> bool {
        self.raster.set_subpixel_order(&mut self.atlas, &mut self.smoothing, order)
    }

    /// Updates the host- or monitor-detected horizontal LCD subpixel order without overriding an
    /// explicit [`Self::set_subpixel_order`] choice.
    #[doc(hidden)]
    #[inline]
    pub fn set_detected_subpixel_order(&mut self, order: SubpixelOrder) -> bool {
        self.raster
            .set_detected_subpixel_order(&mut self.atlas, &mut self.smoothing, order)
    }

    /// Controls whether [`FontSmoothing::On`] honours the host macOS `AppleFontSmoothing` user
    /// setting and whether LCD modes honour host subpixel geometry.
    #[doc(hidden)]
    #[inline]
    pub fn set_respect_user_font_smoothing(&mut self, respect: bool) -> bool {
        self.raster
            .set_respect_user_font_smoothing(&mut self.atlas, &mut self.smoothing, respect)
    }

    /// Whether the Apple pipeline is still waiting to resolve `AppleFontSmoothing` on first use.
    #[cfg(test)]
    #[inline]
    pub(crate) fn apple_pipeline_deferred(&self) -> bool {
        self.raster.apple_pipeline_deferred()
    }

    /// Whether [`FontSmoothing::On`] honours the host macOS `AppleFontSmoothing` preference.
    #[doc(hidden)]
    #[inline]
    pub fn respect_user_font_smoothing(&self) -> bool {
        self.raster.respect_user_font_smoothing()
    }

    /// The CoreGraphics stages glyphs rasterize with.
    #[inline]
    pub fn apple_pipeline(&self) -> ApplePipeline {
        self.raster.apple_pipeline()
    }

    /// Overrides the stages [`Self::set_font_smoothing`] chose, until the next call to it.
    #[inline]
    pub fn set_apple_pipeline(&mut self, pipeline: ApplePipeline) {
        self.raster.set_apple_pipeline(pipeline);
    }

    /// Moves the glyphs placed from here on by `glide` device px.
    #[doc(hidden)]
    #[inline]
    pub fn set_glide(&mut self, glide: [f32; 2]) {
        self.raster.set_glide(glide);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn push_glyph(
        &mut self,
        face: &Face,
        coords: &[i16],
        glyph: u32,
        at: [f32; 2],
        k: f32,
        ink: u32,
        byte: u32,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        self.raster
            .push_glyph(&mut self.atlas, self.smoothing, face, coords, glyph, at, k, ink, byte, out)
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    #[inline]
    pub(crate) fn prewarm_platform_glyphs(&mut self, face: &Face, k: f32, reqs: &[(u32, f32)]) {
        self.raster
            .prewarm_platform_glyphs(&mut self.atlas, face, k, reqs);
    }

    /// Whether moving text draws from its outlines.
    #[doc(hidden)]
    #[inline]
    pub fn draws_outlines(&self) -> bool {
        self.raster.draws_outlines(&self.atlas, self.smoothing)
    }

    /// Keeps `node` in `RasterPath::Moving` for this frame when `PaintKeep` reuses its
    /// outline-glyph instances without re-running [`Self::begin_text`].
    #[doc(hidden)]
    #[inline]
    pub fn keep_outline_moving(&mut self, node: u64) {
        self.raster.keep_outline_moving(&self.atlas, self.smoothing, node);
    }

    #[inline]
    pub(crate) fn quarter_pens(&mut self) -> bool {
        self.raster.quarter_pens(self.smoothing)
    }

    /// Steps text `node`'s raster path for this frame and draws the glyphs placed next its way.
    #[doc(hidden)]
    #[inline]
    pub fn begin_text(
        &mut self,
        node: u64,
        moving: bool,
    ) -> rune_core::machine::Effects<outline::PathEffect> {
        self.raster.begin_text(&self.atlas, self.smoothing, node, moving)
    }

    /// Whether text `node` is on its one-frame `RasterPath::Landing` transition this frame.
    #[doc(hidden)]
    #[inline]
    pub fn is_landing_text(&self, node: u64) -> bool {
        self.raster.is_landing_text(node)
    }

    /// Draws the glyphs placed from here on `emit`'s way, until the next text.
    #[doc(hidden)]
    #[inline]
    pub fn set_emit(&mut self, emit: outline::Emit) {
        self.raster.set_emit(emit);
    }

    #[doc(hidden)]
    #[inline]
    pub fn emit(&self) -> outline::Emit {
        self.raster.emit()
    }

    /// How glyphs that move outside a text's own path draw (a text flight's).
    #[doc(hidden)]
    #[inline]
    pub fn moving_emit(&self) -> outline::Emit {
        self.raster.moving_emit(&self.atlas, self.smoothing)
    }

    /// Copies `quad`'s grayscale coverage mask (`w × h` bytes, `0..=255`, row-major) into `out`.
    #[doc(hidden)]
    #[inline]
    pub fn copy_glyph_mask(&self, quad: &GlyphQuad, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        self.raster
            .copy_glyph_mask(&self.atlas, &self.font_state.fonts, quad, out)
    }

    /// Every mask the GPU filled, reconstructing CPU reference bytes when needed.
    #[doc(hidden)]
    #[inline]
    pub fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        self.raster
            .gpu_fills_reconstructed(&self.atlas, &self.font_state.fonts)
    }

    /// Materializes CPU-readable glyph masks on demand for `Kind::Glyph` entries referenced by
    /// `instances` (such as a layered tooltip slice), leaving unrelated GPU-only glyphs untouched.
    ///
    /// Any direct-outline quads whose CPU outline records were dropped are populated into
    /// `scratch_outlines` without mutating `self.atlas` or `self.atlas.outlines`. Returns `false`
    /// without mutating `self.atlas` or `instances` if any referenced glyph cannot be materialized.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn materialize_cpu_glyphs(
        &mut self,
        instances: &mut [rune_paint::Instance],
        scratch_outlines: &mut outline::OutlineStore,
    ) -> bool {
        self.raster.materialize_cpu_glyphs(
            &mut self.atlas,
            &self.font_state.fonts,
            instances,
            scratch_outlines,
        )
    }

    /// Each frame (and each timer poll, `frame` false): takes the masks offered, and starts a
    /// write when it's due.
    #[doc(hidden)]
    #[inline]
    pub fn mask_cache_frame(&mut self, frame: bool) -> Option<std::time::Duration> {
        self.raster
            .mask_cache_frame(&self.atlas, &self.font_state.fonts, frame)
    }

    #[inline]
    pub(crate) fn trim_masks(&mut self, idle_rest: bool) {
        self.raster
            .trim_masks(&mut self.atlas, &mut self.font_state.fonts, idle_rest);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn mask_font_blob(&self, font_id: u64) -> Option<crate::fonts::blob::FontBlob> {
        self.raster.mask_font_blob(&self.font_state.fonts, font_id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn reconstruct_gpu_mask(&self, key: &GlyphKey, g: AtlasGlyph) -> Option<Vec<u8>> {
        self.raster
            .reconstruct_gpu_mask(&self.atlas, &self.font_state.fonts, key, g)
    }
}
