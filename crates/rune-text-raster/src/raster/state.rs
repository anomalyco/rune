//! Encapsulated rasterizer, smoothing, colour-glyph, icon-cache, outline-path, and cross-launch
//! mask-cache state for [`crate::TextSystem`].

use rune_core::HashMap as FxHashMap;
use rune_core::color::Color;
use rune_image::pixels::Pixels;

use super::apple_hvgl::Faces as HvglFaces;
use super::color_glyph::ColorFaces;
use super::coretext_match;
use super::macos;
use super::subpixel::SubpixelState;
use super::support;
use super::windfoil::FaceKind;
use super::windows;
use crate::atlas::place::{DIRECT_WRITE_KEY, SUBPIXEL_BGR_KEY, set_ink_spans};
use crate::atlas::{self, Atlas, ColorGlyph, GlyphMap, mask_cache};
use crate::fonts::collection::FontCollection;
use crate::icon::{DynamicIconCache, anim::AnimatedIcons, color::ColorIcons};
use crate::outline;
use crate::{ApplePipeline, ColorSpan, FontSmoothing, GlyphEffect, Span, SubpixelOrder};

/// Owned rasterization, smoothing, colour-glyph, icon, and mask-cache state.
///
/// Both [`Atlas`] and the effective `smoothing` mode stay directly on [`crate::TextSystem`] as the
/// single source of truth and are passed by split borrow so external callers keep zero churn.
#[doc(hidden)]
pub struct RasterState {
    pub color_glyphs: GlyphMap<ColorGlyph>,
    /// The faces the platform draws colour glyphs from (`raster::color_glyph`), a bounded few.
    pub color_faces: ColorFaces,
    /// The faces CoreText has opened for `hvgl`-only fonts (`raster::apple_hvgl`), a bounded few.
    pub hvgl_faces: HvglFaces,
    pub color_pixels: Vec<Pixels>,
    /// Per-slot drawn-this-frame flags parallel to `color_pixels`, touched in O(1) by inline mask
    /// replays without hashing `color_glyphs`.
    pub color_used: Vec<bool>,
    /// Monotonic counter bumped whenever `color_pixels` indices compact or clear, invalidating
    /// cached inline colour glyph slots on `BrokenParagraph`.
    pub color_epoch: u64,
    pub color_bytes: usize,
    pub color_gauge: procwatch::Lease,
    /// Colour glyphs placed so far, painted or from the mask cache: with the atlas's count, a
    /// change the cache's next write must carry.
    pub color_placed: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub color_lookups: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub color_replays: u64,
    pub color_icons: ColorIcons,
    pub animated_icons: AnimatedIcons,
    pub dynamic_icons: DynamicIconCache,
    /// Byte ranges `(start, end, ink)` of coloured spans set by `set_glyph_inks`.
    pub ink_spans: Vec<(u32, u32, u32)>,
    /// The mode the app asked for (`set_font_smoothing`).
    pub requested: FontSmoothing,
    /// Whether `FontSmoothing::On` honours the host macOS `AppleFontSmoothing` user setting
    /// (`true` for live windows; `false` for deterministic headless runs and explicit overrides).
    pub respect_user_smoothing: bool,
    /// Active horizontal LCD subpixel order (lazy host detection or explicit override).
    pub subpixel: SubpixelState,
    /// CoreGraphics' glyph pipeline for `smoothing`, and its per-ink state.
    pub apple: macos::smoothing::Smoothing,
    /// DirectWrite for `FontSmoothing::DirectWrite`, and its per-ink state.
    pub windows: windows::Rasterizer,
    /// Device px `[x, y]` the next glyphs glide from their resting pixel (`set_glide`).
    pub glide: [f32; 2],
    /// How the glyphs placed next draw (`begin_text`, `set_emit`).
    pub emit: outline::Emit,
    /// Whether fixed-scale translation/scroll glides may switch Windfoil text to per-pixel
    /// `Emit::Outline` (`true` by default; `false` on low-fill-rate GPUs).
    pub outline_gliding: bool,
    /// Optional outline stroke or drop-shadow mask mode for subsequent glyph placements.
    pub glyph_effect: Option<GlyphEffect>,
    /// Each painted text's raster path (`outline::RasterPath`), by node.
    pub paths: outline::Paths,
    /// What each face (font, index) is, for drawing it from outlines.
    pub face_kinds: FxHashMap<(u64, u32), FaceKind>,
    /// Variation coordinates (`(font_id, face_index, coords_key) -> coords`) recorded for outlined
    /// glyphs so rare CPU readers can re-extract a single glyph on demand after
    /// `OutlineBacking::Gpu` drops CPU texels without cross-face hash aliasing.
    pub outline_coords: FxHashMap<(u64, u32, u64), Box<[i16]>>,
    /// Masks kept across launches (`mask_cache`).
    pub masks: mask_cache::Masks,
}

impl RasterState {
    /// Builds an unallocated placeholder [`RasterState`] matching `TextSystem::empty()`.
    pub fn empty() -> Self {
        Self {
            color_glyphs: GlyphMap::default(),
            color_faces: Default::default(),
            hvgl_faces: Default::default(),
            color_pixels: Vec::new(),
            color_used: Vec::new(),
            color_epoch: 0,
            color_bytes: 0,
            color_gauge: procwatch::Lease::empty(&atlas::ATLAS_GAUGE),
            color_placed: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            color_lookups: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            color_replays: 0,
            color_icons: ColorIcons::default(),
            animated_icons: AnimatedIcons::default(),
            dynamic_icons: DynamicIconCache::default(),
            ink_spans: Vec::new(),
            requested: FontSmoothing::default(),
            respect_user_smoothing: true,
            subpixel: SubpixelState::Auto,
            apple: Default::default(),
            windows: Default::default(),
            glide: [0.0; 2],
            emit: outline::Emit::Atlas,
            outline_gliding: true,
            glyph_effect: None,
            paths: Default::default(),
            face_kinds: Default::default(),
            outline_coords: Default::default(),
            masks: Default::default(),
        }
    }

    #[inline]
    pub fn sync_color_gauge(&mut self) {
        self.color_gauge.set(self.color_bytes);
    }

    pub fn evict_unused_color_glyphs(&mut self, keep_used_flags: bool) {
        if self.color_glyphs.is_empty() {
            return;
        }
        let before = self.color_glyphs.len();
        let used = &self.color_used;
        self.color_glyphs.retain(|_, c| {
            c.used
                || (c.index as usize)
                    .checked_sub(1)
                    .and_then(|i| used.get(i).copied())
                    .unwrap_or(false)
        });
        if self.color_glyphs.len() != before {
            let old = std::mem::take(&mut self.color_pixels);
            self.color_bytes = 0;
            for c in self.color_glyphs.values_mut() {
                self.color_pixels.push(old[c.index as usize - 1].clone());
                c.index = self.color_pixels.len() as u32;
                c.used = keep_used_flags;
                let bytes = (c.w as usize)
                    .saturating_mul(c.h as usize)
                    .saturating_mul(4);
                self.color_bytes = self.color_bytes.saturating_add(bytes);
            }
            self.color_used.clear();
            self.color_used
                .resize(self.color_pixels.len(), keep_used_flags);
            self.color_epoch = self.color_epoch.wrapping_add(1);
            self.sync_color_gauge();
        }
    }

    pub fn has_masks(&self, atlas: &Atlas) -> bool {
        atlas.has_masks()
            || !self.color_glyphs.is_empty()
            || !self.color_pixels.is_empty()
            || self.color_icons.has_images()
            || self.animated_icons.has_slots()
            || !self.outline_coords.is_empty()
    }

    pub fn release_masks_inner(
        &mut self,
        atlas: &mut Atlas,
        fonts: &mut FontCollection,
        reset_backing: bool,
    ) {
        if reset_backing {
            atlas.release_masks();
        } else {
            atlas.release_masks_keeping_backing();
        }
        self.color_glyphs = GlyphMap::default();
        self.color_faces = Default::default();
        self.hvgl_faces = Default::default();
        self.color_pixels = Vec::new();
        self.color_used = Vec::new();
        self.color_epoch = self.color_epoch.wrapping_add(1);
        self.color_bytes = 0;
        self.sync_color_gauge();
        self.color_icons.release_images();
        self.animated_icons.release_slots();
        self.outline_coords = Default::default();
        fonts.clear_retired_blobs();
    }

    pub fn color_glyph(&self, color: u32) -> &Pixels {
        static EMPTY: std::sync::OnceLock<Pixels> = std::sync::OnceLock::new();
        self.color_glyph_opt(color)
            .unwrap_or_else(|| EMPTY.get_or_init(Pixels::new))
    }

    pub fn color_glyph_opt(&self, color: u32) -> Option<&Pixels> {
        self.color_pixels.get((color as usize).checked_sub(1)?)
    }

    #[inline]
    pub fn touch_color_glyph(&mut self, color: u32) {
        if let Some(i) = (color as usize).checked_sub(1) {
            if let Some(u) = self.color_used.get_mut(i) {
                *u = true;
            } else if i < self.color_pixels.len() {
                self.color_used.resize(self.color_pixels.len(), false);
                self.color_used[i] = true;
            }
        }
    }

    pub fn set_glyph_inks(&mut self, element: Color, spans: &[Span]) {
        self.apple.set_inks(element, spans);
        self.windows.set_inks(element, spans);
        set_ink_spans(&mut self.ink_spans, spans);
    }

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
            rune_text_types::span::map::flatten_into(&input, &mut self.ink_spans);
        }
    }

    pub fn direct_write(&mut self, smoothing: FontSmoothing) -> bool {
        matches!(
            smoothing,
            FontSmoothing::DirectWrite | FontSmoothing::ClearType
        ) && self.windows.available()
    }

    #[inline]
    pub fn font_smoothing(&self) -> FontSmoothing {
        self.requested
    }

    #[inline]
    pub fn outline_gliding(&self) -> bool {
        self.outline_gliding
    }

    /// Whether `node` is on its one-frame `RasterPath::Landing` transition this frame.
    #[inline]
    pub fn is_landing_text(&self, node: u64) -> bool {
        self.paths.is_landing(node)
    }

    #[inline]
    pub fn set_outline_gliding(&mut self, enabled: bool) -> bool {
        if self.outline_gliding == enabled {
            return false;
        }
        self.outline_gliding = enabled;
        true
    }

    #[inline]
    pub fn draws_outline_glides(&self, atlas: &Atlas, smoothing: FontSmoothing) -> bool {
        self.outline_gliding && self.draws_outlines(atlas, smoothing)
    }

    #[inline]
    pub fn has_pending_smoothing_change(
        &mut self,
        atlas: &Atlas,
        smoothing: FontSmoothing,
    ) -> bool {
        self.requested.lcd() && self.requested.drawn(self.lcd_ok(atlas)) != smoothing
    }

    pub fn emit_key(
        &self,
        atlas: &Atlas,
        smoothing: FontSmoothing,
        shaped_epoch: u64,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rune_motion::Fx::default();
        (
            atlas.clock,
            self.color_epoch,
            shaped_epoch,
            smoothing,
            self.apple.pipeline(),
            atlas.lcd,
            self.subpixel_order(),
            self.outline_gliding,
        )
            .hash(&mut h);
        self.glide.map(f32::to_bits).hash(&mut h);
        self.glyph_effect.map(GlyphEffect::key_bits).hash(&mut h);
        h.finish()
    }

    #[inline]
    pub fn glyph_key_tag(&mut self, smoothing: FontSmoothing, direct_write: bool) -> u8 {
        let bgr = if smoothing.lcd() && self.subpixel_order().is_bgr() {
            SUBPIXEL_BGR_KEY
        } else {
            0
        };
        if direct_write {
            DIRECT_WRITE_KEY | (smoothing == FontSmoothing::ClearType) as u8 | bgr
        } else {
            smoothing
                .outline_key()
                .map_or_else(|| self.apple.key(), |k| k | bgr)
        }
    }

    pub fn set_glyph_effect(&mut self, effect: Option<GlyphEffect>) {
        self.glyph_effect = effect;
    }

    pub fn coverage_exponent(&self, smoothing: FontSmoothing, fill: [f32; 4]) -> f32 {
        let apple = coretext_match::apple_coverage();
        coretext_match::coverage_exponent(smoothing, fill, apple, coretext_match::windows_gamma())
    }

    pub fn set_font_smoothing(
        &mut self,
        atlas: &mut Atlas,
        smoothing: &mut FontSmoothing,
        mode: FontSmoothing,
    ) {
        self.requested = mode;
        *smoothing = if mode.lcd() {
            mode.drawn(self.lcd_ok(atlas))
        } else {
            mode
        };
        self.apple
            .set_state(macos::smoothing::PipelineState::from_mode(
                *smoothing,
                self.respect_user_smoothing,
            ));
        atlas.lcd = smoothing.lcd();
        atlas.lcd_wanted = mode.lcd();
    }

    pub fn subpixel_order(&self) -> SubpixelOrder {
        self.subpixel.current(self.respect_user_smoothing)
    }

    #[inline]
    pub fn needs_subpixel_detection(&self, atlas: &Atlas) -> bool {
        atlas.lcd_wanted
            && self.respect_user_smoothing
            && matches!(self.subpixel, SubpixelState::Auto)
    }

    pub fn set_subpixel_order(
        &mut self,
        atlas: &mut Atlas,
        smoothing: &mut FontSmoothing,
        order: SubpixelOrder,
    ) -> bool {
        let prev_order = self.subpixel_order();
        let prev_smoothing = *smoothing;
        self.subpixel = SubpixelState::Explicit(order);
        self.sync_lcd_smoothing(atlas, smoothing);
        self.subpixel_order() != prev_order || *smoothing != prev_smoothing
    }

    pub fn set_detected_subpixel_order(
        &mut self,
        atlas: &mut Atlas,
        smoothing: &mut FontSmoothing,
        order: SubpixelOrder,
    ) -> bool {
        if matches!(self.subpixel, SubpixelState::Explicit(_)) {
            return false;
        }
        let prev_order = self.subpixel_order();
        let prev_smoothing = *smoothing;
        self.subpixel = SubpixelState::Detected(order);
        self.sync_lcd_smoothing(atlas, smoothing);
        self.subpixel_order() != prev_order || *smoothing != prev_smoothing
    }

    fn sync_lcd_smoothing(&mut self, atlas: &mut Atlas, smoothing: &mut FontSmoothing) {
        if self.requested.lcd() {
            let ok = support::lcd_ok(atlas.outlines.support())
                && self.subpixel_order().allows_lcd()
                && (self.requested != FontSmoothing::ClearType || self.windows.available());
            *smoothing = self.requested.drawn(ok);
            atlas.lcd = smoothing.lcd();
        }
    }

    pub fn set_respect_user_font_smoothing(
        &mut self,
        atlas: &mut Atlas,
        smoothing: &mut FontSmoothing,
        respect: bool,
    ) -> bool {
        if self.respect_user_smoothing == respect {
            return false;
        }
        let prev_order = self.subpixel_order();
        let prev_smoothing = *smoothing;
        self.respect_user_smoothing = respect;
        self.sync_lcd_smoothing(atlas, smoothing);
        let lcd_changed = self.subpixel_order() != prev_order || *smoothing != prev_smoothing;
        let prev = self.apple.state();
        let next = macos::smoothing::PipelineState::from_mode(*smoothing, respect);
        self.apple.set_state(next);
        let apple_changed = match (prev, next) {
            (
                macos::smoothing::PipelineState::Resolved(a),
                macos::smoothing::PipelineState::Resolved(b),
            ) => a != b,
            (
                macos::smoothing::PipelineState::Deferred,
                macos::smoothing::PipelineState::Resolved(b),
            ) => coretext_match::cached_smoothing_allowed_by_user().is_some_and(|allowed| {
                FontSmoothing::On.pipeline_with_user_smoothing(allowed) != b
            }),
            (
                macos::smoothing::PipelineState::Resolved(a),
                macos::smoothing::PipelineState::Deferred,
            ) => coretext_match::cached_smoothing_allowed_by_user()
                .is_none_or(|allowed| a != FontSmoothing::On.pipeline_with_user_smoothing(allowed)),
            (
                macos::smoothing::PipelineState::Deferred,
                macos::smoothing::PipelineState::Deferred,
            ) => false,
        };
        apple_changed || lcd_changed
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn apple_pipeline_deferred(&self) -> bool {
        matches!(
            self.apple.state(),
            macos::smoothing::PipelineState::Deferred
        )
    }

    #[inline]
    pub fn respect_user_font_smoothing(&self) -> bool {
        self.respect_user_smoothing
    }

    pub fn lcd_ok(&mut self, atlas: &Atlas) -> bool {
        support::lcd_ok(atlas.outlines.support())
            && self
                .subpixel
                .resolve(self.respect_user_smoothing)
                .allows_lcd()
            && (self.requested != FontSmoothing::ClearType || self.windows.available())
    }

    #[inline]
    pub fn apple_pipeline(&self) -> ApplePipeline {
        self.apple.pipeline()
    }

    #[inline]
    pub fn set_apple_pipeline(&mut self, pipeline: ApplePipeline) {
        self.apple.set_pipeline(pipeline);
    }
}
