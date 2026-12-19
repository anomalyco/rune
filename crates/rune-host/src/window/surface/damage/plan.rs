//! Plan draw and present damage against the previous frame.

use super::*;
use crate::render::upload::prefix::UploadCleanSpans;
use crate::runtime::paint::damage_emit::FrameDamageHints;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod continuity;
mod spatial;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use continuity::ScrollContinuity;

/// Resolves [`images::collect_image_damage`] at most once per `plan_inline_inner` call.
#[inline]
fn cached_image_damage<'a>(
    cache: &'a mut Option<images::ImageDamage>,
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
) -> &'a images::ImageDamage {
    cache.get_or_insert_with(|| {
        if dirty_images.is_empty() {
            images::ImageDamage::None
        } else {
            images::collect_image_damage(instances, dirty_images, size, clip_stack)
        }
    })
}

impl Damage {
    /// Whether a loop-only frame (`Renderer::arm_loop` / `Renderer::arm_cycle`) may patch only
    /// `patched` instead of going through `plan`: the swap chain, size and clear colour still
    /// match, and the glyph atlas has had no eviction, new rasterization, pending GPU fill or
    /// dirty CPU rows since the last frame (dirty rows fall through to `plan`, where
    /// coverage-aware damage handles in-place atlas overwrites safely).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn can_patch_loop(
        &self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        patched: &[u32],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
    ) -> Result<(), &'static str> {
        self.can_patch_loop_with(
            prev,
            instances,
            patched,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            whole_frames(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn can_patch_loop_with(
        &self,
        prev: Option<&[Instance]>,
        _instances: &[Instance],
        _patched: &[u32],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        whole_frames: bool,
    ) -> Result<(), &'static str> {
        if whole_frames {
            return Err("whole frames");
        }
        if !self.current(size, clear, swap) {
            return Err("a new swap chain");
        }
        if !self
            .shape
            .is_some_and(|s| s.fade_stops == fade_stops_bits(fade_stops))
        {
            return Err("fade stops");
        }
        if self.last_spatial_frame_id.is_some() {
            return Err("spatial");
        }
        if prev.is_none() {
            return Err("no previous frame");
        }
        if !self.shape.is_some_and(|s| s.atlas_resets == atlas.resets)
            || self.atlas_rasterized != atlas.rasterized
            || atlas.pending_fills
            || atlas.dirty_rows
        {
            return Err("glyph atlas");
        }
        Ok(())
    }

    /// The frame about to draw `instances` into a `size` target cleared to `clear`, on swap chain
    /// `swap`, with glyph atlas state `atlas` and global scroll-fade curve `fade_stops`;
    /// `in_place` when nothing but its instances draws there. `prev` is the previously uploaded
    /// UI frame (`Renderer::last_instances`).
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn plan(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
    ) -> Plan {
        self.plan_with(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            whole_frames(),
        )
    }

    /// Like [`Self::plan`], skipping prefix comparisons across a renderer-certified `[0..skip_prefix)`.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_prefix(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
        skip_prefix: usize,
        allow_scroll: bool,
    ) -> Plan {
        self.plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            whole_frames(),
            &[],
            &[],
            skip_prefix,
            allow_scroll,
        )
        .plan
        .into_plan()
    }

    /// Zero-allocation variant of [`Self::plan_with_images`] returning inline [`InlinePlan`] rects.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_inline(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
        dirty_images: &[DirtyAtlasRect],
        skip_prefix: usize,
        allow_scroll: bool,
    ) -> InlineImagePlan {
        self.plan_with_images_and_surfaces_inline(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            dirty_images,
            &[],
            skip_prefix,
            allow_scroll,
        )
    }

    /// Like [`Self::plan_with_images_inline`], also merging localized native-surface dirty
    /// rectangles (`[x0, y0, x1, y1]` in device pixels) when a non-punched `NativeSurface`
    /// advances, moves, or closes while keeping stationary `NativeSurface`s at zero damage.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn plan_with_images_and_surfaces_inline(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
        dirty_images: &[DirtyAtlasRect],
        surface_rects: &[[u32; 4]],
        skip_prefix: usize,
        allow_scroll: bool,
    ) -> InlineImagePlan {
        self.plan_with_images_surfaces_and_scroll_hint_inline(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            dirty_images,
            surface_rects,
            skip_prefix,
            allow_scroll,
            false,
        )
    }

    /// Resolves and caches the adapter-aware partial-damage integer percentage cap
    /// ([`LOW_UMA_MOST_PCT`] on `LowFillRateUma`, else [`MOST_PCT`]), keyed by `gpu.device_key()`
    /// so per-frame checks avoid `wgpu::Adapter::get_info()` heap allocations.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn most_pct_for_gpu(&mut self, gpu: &crate::render::Gpu) -> u32 {
        let key = gpu.device_key();
        if let Some((cached_key, pct)) = self.most_pct_cache
            && cached_key == key
        {
            return pct;
        }
        let pct = most_pct_for_policy(
            rune_render_core::damaged::RetainedDamagePolicy::for_adapter(Some(&gpu.adapter)),
        );
        self.most_pct_cache = Some((key, pct));
        pct
    }

    /// Like [`Self::plan_with_images_and_surfaces_inline`], also accepting a runtime
    /// `scrolling_hint` so active scroll frames can probe and validate [`scroll::plan_scroll_hinted`]
    /// before running the full multiset diff.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn plan_with_images_surfaces_and_scroll_hint_inline(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
        dirty_images: &[DirtyAtlasRect],
        surface_rects: &[[u32; 4]],
        skip_prefix: usize,
        allow_scroll: bool,
        scrolling_hint: bool,
    ) -> InlineImagePlan {
        self.plan_with_images_surfaces_scroll_hint_and_most_inline(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            dirty_images,
            surface_rects,
            skip_prefix,
            allow_scroll,
            scrolling_hint,
            MOST_PCT,
        )
    }

    /// Like [`Self::plan_with_images_surfaces_and_scroll_hint_inline`], using an explicit
    /// adapter-aware partial-damage integer percentage cap `most_pct` ([`LOW_UMA_MOST_PCT`] on
    /// `LowFillRateUma` adapters, [`MOST_PCT`] everywhere else).
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn plan_with_images_surfaces_scroll_hint_and_most_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        dirty_images: &[DirtyAtlasRect], surface_rects: &[[u32; 4]], skip_prefix: usize,
        allow_scroll: bool, scrolling_hint: bool, most_pct: u32,
    ) -> InlineImagePlan {
        let spans = UploadCleanSpans::from_edges_and_spans(skip_prefix, &[], 0, skip_prefix, false);
        self.plan_inline_inner(
            prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames(),
            dirty_images, surface_rects, spans, allow_scroll, scrolling_hint, most_pct, None,
        )
    }

    /// Like [`Self::plan_with_images_surfaces_scroll_hint_and_most_inline`], accepting normalized
    /// certified `clean_spans` (from `Renderer::damage_skip_ranges`) to seed prefix/suffix edge
    /// trimming and skip verified interior spans on equal-length frames.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_surfaces_scroll_hint_most_and_spans_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        dirty_images: &[DirtyAtlasRect], surface_rects: &[[u32; 4]],
        clean_spans: UploadCleanSpans, allow_scroll: bool, scrolling_hint: bool, most_pct: u32,
    ) -> InlineImagePlan {
        self.plan_with_images_surfaces_scroll_hint_most_spans_and_hints_inline(
            prev, instances, size, clear, swap, atlas, fade_stops, in_place,
            dirty_images, surface_rects, clean_spans, allow_scroll, scrolling_hint, most_pct, None,
        )
    }

    /// Like [`Self::plan_with_images_surfaces_scroll_hint_most_and_spans_inline`], consuming
    /// optional spatial [`FrameDamageHints`] to bypass `O(N)` diff and scroll-vote scans.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_surfaces_scroll_hint_most_spans_and_hints_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        dirty_images: &[DirtyAtlasRect], surface_rects: &[[u32; 4]],
        clean_spans: UploadCleanSpans, allow_scroll: bool, scrolling_hint: bool, most_pct: u32,
        hints: Option<&FrameDamageHints>,
    ) -> InlineImagePlan {
        self.plan_inline_inner(
            prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames(),
            dirty_images, surface_rects, clean_spans, allow_scroll, scrolling_hint, most_pct, hints,
        )
    }

    /// Plans damage with explicit `whole_frames`, `allow_scroll`, `most_pct`, and optional spatial hints.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_hints(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, allow_scroll: bool, most_pct: u32, hints: Option<&FrameDamageHints>,
    ) -> Plan {
        self.plan_inline_inner(
            prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames,
            &[], &[], UploadCleanSpans::EMPTY, allow_scroll, false, most_pct, hints,
        ).plan.into_plan()
    }

    /// Like [`Self::plan`], also incorporating in-place `DirtyAtlasRect` updates so same-slot
    /// `Pixels` updates damage only the affected `KIND_IMAGE` rects (or sub-rects) instead of
    /// redrawing the whole window, and skipping a renderer-certified `[0..skip_prefix)`.
    #[allow(clippy::too_many_arguments, dead_code)]
    #[doc(hidden)] pub fn plan_with_images(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
        dirty_images: &[DirtyAtlasRect],
        skip_prefix: usize,
    ) -> ImagePlan {
        self.plan_with_images_and_whole_prefix(
            prev,
            instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            in_place,
            whole_frames(),
            dirty_images,
            skip_prefix,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool,
    ) -> Plan {
        self.plan_with_images_and_whole(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, &[]).plan
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_and_whole(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect],
    ) -> ImagePlan {
        self.plan_with_images_and_whole_prefix(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, 0)
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_and_whole_prefix(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], skip_prefix: usize,
    ) -> ImagePlan {
        let inline = self.plan_with_images_and_whole_prefix_inline(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, skip_prefix);
        ImagePlan { plan: inline.plan.into_plan(), first_dirty_image: inline.first_dirty_image }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_and_whole_prefix_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], skip_prefix: usize,
    ) -> InlineImagePlan {
        self.plan_with_images_and_whole_prefix_scroll_inline(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, skip_prefix, true)
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn plan_with_images_and_whole_prefix_scroll_inline(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], skip_prefix: usize, allow_scroll: bool,
    ) -> InlineImagePlan {
        self.plan_with_images_surfaces_and_whole_prefix_scroll_inline(prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames, dirty_images, &[], skip_prefix, allow_scroll)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn plan_with_images_surfaces_and_whole_prefix_scroll_inline(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
        in_place: bool,
        whole_frames: bool,
        dirty_images: &[DirtyAtlasRect],
        surface_rects: &[[u32; 4]],
        skip_prefix: usize,
        allow_scroll: bool,
    ) -> InlineImagePlan {
        let spans = UploadCleanSpans::from_edges_and_spans(skip_prefix, &[], 0, skip_prefix, false);
        self.plan_inline_inner(
            prev, instances, size, clear, swap, atlas, fade_stops, in_place, whole_frames,
            dirty_images, surface_rects, spans, allow_scroll, false, MOST_PCT, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_inline_inner(
        &mut self, prev: Option<&[Instance]>, instances: &[Instance], size: (u32, u32),
        clear: [f32; 4], swap: u64, atlas: GlyphAtlas, fade_stops: [f32; 2], in_place: bool,
        whole_frames: bool, dirty_images: &[DirtyAtlasRect], surface_rects: &[[u32; 4]],
        clean_spans: UploadCleanSpans, allow_scroll: bool, scrolling_hint: bool, most_pct: u32,
        hints: Option<&FrameDamageHints>,
    ) -> InlineImagePlan {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.synthetic_present = false;
        }
        if size.0 == 0 || size.1 == 0 {
            #[cfg(not(target_arch = "wasm32"))]
            self.scroll_continuity.clear();
            self.shape = None;
            self.last_spatial_frame_id = None;
            return InlineImagePlan {
                plan: InlinePlan::All("empty"),
                first_dirty_image: None,
            };
        }
        let fade_bits = fade_stops_bits(fade_stops);
        let shape = Shape {
            size,
            clear,
            swap,
            atlas_resets: atlas.resets,
            fade_stops: fade_bits,
        };
        let prev_shape = self.shape;
        let prev_rasterized = self.atlas_rasterized;
        // Pending GPU fills with no new rasterizations mean existing glyph slots were queued for
        // refill (e.g. `rows_uploaded` or `refill_gpu_masks`) while their instance bytes stay put.
        let glyph_refill = atlas.pending_fills && atlas.rasterized == prev_rasterized;
        let mut first_dirty_image = None;
        #[cfg(not(target_arch = "wasm32"))]
        let mut scroll_plan = None;
        #[cfg(target_arch = "wasm32")]
        let _ = (allow_scroll, scrolling_hint);
        let same_surface = prev_shape.is_some_and(|s| s.size == size && s.clear == clear && s.swap == swap);
        #[cfg(not(target_arch = "wasm32"))]
        if (prev.is_none() && hints.is_none()) || !same_surface {
            self.scroll_continuity.clear();
        }
        let prev_was_spatial = self.last_spatial_frame_id.is_some();
        let (now, why) = match (
            in_place && !whole_frames,
            crate::render::supports_clear(clear),
            prev.is_some() || hints.is_some(),
            same_surface,
            prev_shape.is_some_and(|s| s.fade_stops == fade_bits),
            prev_shape.is_some_and(|s| s.atlas_resets == atlas.resets),
            !glyph_refill,
        ) {
            (false, _, _, _, _, _, _) => (InlineArea::All, if whole_frames { "whole frames" } else { "not in place" }),
            (_, false, _, _, _, _, _) => (InlineArea::All, "translucent clear"),
            (_, _, false, _, _, _, _) => (InlineArea::All, "no previous frame"),
            (_, _, _, false, _, _, _) => (InlineArea::All, "new size, colour or swap chain"),
            (_, _, _, _, false, _, _) => (InlineArea::All, "fade stops"),
            (_, _, _, _, _, false, _) => (InlineArea::All, "glyph atlas reset"),
            (_, _, _, _, _, _, false) => (InlineArea::All, "glyph atlas fill"),
            (_, _, true, _, _, _, _) if hints.is_some() => {
                return spatial::plan_from_spatial_hints(
                    self, hints.expect("checked"), size, swap, shape, atlas, prev_rasterized,
                    dirty_images, surface_rects, allow_scroll, most_pct,
                );
            }
            (_, _, true, _, _, _, _) if prev_was_spatial => { self.seen = None; (InlineArea::All, "spatial") }
            (_, _, true, _, _, _, _) => {
                let last = prev.expect("checked");
                let (skip_prefix, skip_suffix) =
                    trim::edge_skips(&clean_spans, last.len(), instances.len());
                let edges =
                    trim::trim_common_edges_with_suffix(last, instances, skip_prefix, skip_suffix);
                let mut image_damage_cache: Option<images::ImageDamage> = None;
                #[cfg(not(target_arch = "wasm32"))]
                let preplan_state = match continuity::preplan_scroll_for_frame(
                    self,
                    last,
                    instances,
                    dirty_images,
                    surface_rects,
                    size,
                    swap,
                    shape,
                    atlas,
                    prev_rasterized,
                    edges,
                    allow_scroll,
                    scrolling_hint,
                    &mut image_damage_cache,
                ) {
                    Ok(fast_plan) => return fast_plan,
                    Err(state) => state,
                };
                self.scratch.clean_spans = if last.len() == instances.len() {
                    clean_spans
                } else {
                    UploadCleanSpans::EMPTY
                };
                let (now, why, mut seen) = classify_changed_with_edges_inline(
                    last,
                    instances,
                    size,
                    atlas,
                    prev_rasterized,
                    &mut self.scratch,
                    edges,
                    most_pct,
                );
                let (now, why) = match now {
                    InlineArea::Rects(existing) if !dirty_images.is_empty() => {
                        match cached_image_damage(
                            &mut image_damage_cache,
                            instances,
                            dirty_images,
                            size,
                            &mut self.scratch.clip_stack,
                        ) {
                            images::ImageDamage::Whole => {
                                seen = None;
                                (InlineArea::All, "image")
                            }
                            images::ImageDamage::None => (InlineArea::Rects(existing), why),
                            images::ImageDamage::Rects { rects, first_idx } => {
                                first_dirty_image = Some(*first_idx);
                                let (merged, merged_why) = images::merge_image_rects(
                                    existing.to_vec(),
                                    rects.clone(),
                                    size,
                                    &mut seen,
                                    most_pct,
                                );
                                (InlineArea::from_area(merged), merged_why)
                            }
                        }
                    }
                    other => (other, why),
                };
                let (now, why) = match now {
                    InlineArea::Rects(existing) if !surface_rects.is_empty() => {
                        let (merged, merged_why) = images::merge_image_rects(
                            existing.to_vec(),
                            surface_rects.to_vec(),
                            size,
                            &mut seen,
                            most_pct,
                        );
                        let reason = if merged_why == "most of it changed" {
                            "most of it changed"
                        } else {
                            "surface rects"
                        };
                        (InlineArea::from_area(merged), reason)
                    }
                    other => (other, why),
                };
                #[cfg(not(target_arch = "wasm32"))]
                continuity::postplan_scroll_for_frame(
                    self,
                    preplan_state,
                    &now,
                    why,
                    last,
                    instances,
                    dirty_images,
                    surface_rects,
                    size,
                    atlas,
                    prev_rasterized,
                    edges,
                    allow_scroll,
                    &mut image_damage_cache,
                    &mut first_dirty_image,
                    &mut seen,
                    &mut scroll_plan,
                );
                self.seen = seen;
                (now, why)
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if scroll_plan.is_none() {
            self.scroll.note_unused();
            match now {
                // Whole-frame redraws (tab/content switch, whole-image invalidation, full reset)
                // invalidate prior scroll continuity immediately.
                InlineArea::All | InlineArea::Many => match why {
                    "most of it changed" | "many changed" | "reordered" => {
                        self.scroll_continuity.clear_hint();
                    }
                    _ => self.scroll_continuity.clear(),
                },
                // Settled stationary frame with no active scroll hint clears continuity immediately.
                InlineArea::Rects(r) if r.is_empty() && !scrolling_hint => {
                    self.scroll_continuity.clear();
                }
                InlineArea::Rects(_) if scrolling_hint => {
                    self.scroll_continuity.note_scroll(swap, size, (0, 0));
                }
                InlineArea::Rects(_) => {
                    self.scroll_continuity.note_non_scroll(swap, size);
                }
            }
        }
        self.shape = Some(shape);
        self.atlas_rasterized = atlas.rasterized;
        self.last_spatial_frame_id = hints.filter(|_| !whole_frames).and_then(|h| (h.generation != 0).then_some(h.generation));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(sp) = scroll_plan {
            self.scroll_continuity.note_scroll(swap, size, sp.blit.delta());
            return InlineImagePlan {
                plan: InlinePlan::ScrollBlit {
                    blit: sp.blit,
                    draw: sp.draw,
                    present: sp.present,
                },
                first_dirty_image,
            };
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.synthetic_present = matches!(now, InlineArea::Rects(r) if r.is_empty());
        }
        let plan = match now {
            InlineArea::All | InlineArea::Many => InlinePlan::All(why),
            // Nothing changed: one pixel keeps the present, which DWM/Wayland composes again as is.
            InlineArea::Rects(r) if r.is_empty() => InlinePlan::Part {
                draw: RectList::single([0, 0, 1, 1]),
                present: RectList::single([0, 0, 1, 1]),
            },
            InlineArea::Rects(r) => InlinePlan::Part {
                draw: r.map(|r| [r[0], r[1], r[2] - r[0], r[3] - r[1]]),
                present: r.map(|r| r.map(|v| v as i32)),
            },
        };
        InlineImagePlan {
            plan,
            first_dirty_image,
        }
    }

    /// Records a whole-frame baseline in O(1) without diffing instances (used when unfocused
    /// retained-damage suppression short-circuits planning before arming).
    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn note_whole(
        &mut self,
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        fade_stops: [f32; 2],
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.scroll_continuity.clear();
            self.synthetic_present = false;
            self.scroll.note_unused();
        }
        self.seen = None;
        self.last_spatial_frame_id = None;
        self.atlas_rasterized = atlas.rasterized;
        self.shape = (size.0 > 0 && size.1 > 0).then_some(Shape {
            size,
            clear,
            swap,
            atlas_resets: atlas.resets,
            fade_stops: fade_stops_bits(fade_stops),
        });
    }

    /// A new swap chain: the next frame draws whole.
    #[doc(hidden)] pub fn reset(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.scroll_continuity.clear();
            self.synthetic_present = false;
        }
        self.shape = None;
        self.last_spatial_frame_id = None;
    }

    /// The last frame drew into swap chain `swap` at this size and clear colour: a frame may draw
    /// and present only part of it. False after `reset` or a configure (a new swap chain), so its
    /// first frame, loop-only or not, goes through `plan` and draws whole.
    #[doc(hidden)] pub fn current(&self, size: (u32, u32), clear: [f32; 4], swap: u64) -> bool {
        self.shape
            .is_some_and(|s| s.size == size && s.clear == clear && s.swap == swap)
    }
}
